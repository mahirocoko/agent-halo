use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use block2::RcBlock;
use halo_platform::{
    Display, DisplayPreference, OverlayPanel, PanelKey, displays, resolve_display,
};
use halo_ui::{
    AMBIENT_WINGS_WIDTH, Action, Ambient, Board, Layout, PetPurpose, PetView, Pointer, ShellView,
    Surface,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{
    NSAccessibility, NSControl, NSEvent, NSEventMask, NSEventType, NSResponder, NSTextField, NSView,
};
use objc2_foundation::{
    NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSTimer, ns_string,
};

const HOVER_ENTER_SECONDS: f64 = 0.075;
const HOVER_EXIT_SECONDS: f64 = 0.22;

#[derive(Clone, Copy)]
enum TransitionKind {
    Expand,
    Collapse,
    Morph,
}

type PetAction = Rc<dyn Fn(Action)>;

pub(crate) struct PrototypePet {
    pub panel: Retained<OverlayPanel>,
    pub view: PetView,
    pub purpose: Cell<Option<PetPurpose>>,
}

pub(crate) struct Shell {
    mtm: MainThreadMarker,
    pub(crate) notch: Retained<OverlayPanel>,
    pub(crate) view: ShellView,
    pub(crate) prototype: Option<PrototypePet>,
    pub(crate) surface: Cell<Surface>,
    pub(crate) expanded: Cell<bool>,
    pub(crate) display: RefCell<Option<Display>>,
    pub(crate) forced_pointer: Option<Cell<Option<NSPoint>>>,
    weak: Weak<Self>,
    preference: RefCell<Option<DisplayPreference>>,
    fallback: Cell<bool>,
    boards: RefCell<[Board; 6]>,
    ambient: RefCell<Option<Ambient>>,
    pet_action: OnceCell<PetAction>,
    keyboard_requested: Cell<bool>,
    hover_suppressed: Cell<bool>,
    hover_opened: Cell<bool>,
    hover_timer: RefCell<Option<Retained<NSTimer>>>,
    transition_timer: RefCell<Option<Retained<NSTimer>>>,
    morphing: Cell<bool>,
    hover_grace_frame: Cell<Option<NSRect>>,
    outside_monitor: RefCell<Option<Retained<AnyObject>>>,
    reveal: Cell<f64>,
    from_surface: Cell<Option<Surface>>,
    setup_origin: Cell<Surface>,
    power_appearance_refreshes: Cell<u64>,
}

impl Drop for Shell {
    fn drop(&mut self) {
        clear_monitor(&self.outside_monitor);
    }
}

impl Shell {
    pub(crate) fn new(mtm: MainThreadMarker, smoke: bool, prototype: bool) -> Rc<Self> {
        Rc::new_cyclic(|weak: &Weak<Self>| {
            let notch = OverlayPanel::new(mtm, NSRect::ZERO);
            notch.setTitle(ns_string!("Agent Halo"));
            notch.setAccessibilityLabel(Some(ns_string!("Agent Halo notch")));

            let weak_keys = weak.clone();
            notch.on_key(move |key| weak_keys.upgrade().is_some_and(|shell| shell.key(key)));
            let weak_click = weak.clone();
            notch.on_pointer_click(move |point| {
                if let Some(shell) = weak_click.upgrade() {
                    shell.focus_clicked_input(point);
                }
            });
            let action = {
                let weak = weak.clone();
                Rc::new(move |action| {
                    if let Some(shell) = weak.upgrade() {
                        shell.handle(action);
                    }
                })
            };
            let pointer = {
                let weak = weak.clone();
                Rc::new(move |pointer| {
                    if let Some(shell) = weak.upgrade() {
                        // The smoke source drives the same hover handler with its own point.
                        if shell.forced_pointer.is_none() {
                            shell.pointer(pointer);
                        }
                    }
                })
            };
            let view = ShellView::new(mtm, action.clone(), pointer);
            notch.setContentView(Some(view.view()));

            let prototype = prototype.then(|| {
                let panel = OverlayPanel::new(mtm, NSRect::ZERO);
                panel.setTitle(ns_string!("Agent Halo Pet"));
                panel.setAccessibilityLabel(Some(ns_string!("Agent Halo Pet")));
                let view = PetView::new(mtm, action);
                panel.setContentView(Some(view.view()));
                PrototypePet {
                    panel,
                    view,
                    purpose: Cell::new(None),
                }
            });

            Self {
                mtm,
                notch,
                view,
                prototype,
                surface: Cell::new(Surface::Usage),
                expanded: Cell::new(false),
                display: RefCell::default(),
                forced_pointer: smoke.then(Cell::default),
                weak: weak.clone(),
                preference: RefCell::default(),
                fallback: Cell::new(false),
                boards: RefCell::new(Surface::ALL.map(disconnected_board)),
                ambient: RefCell::default(),
                pet_action: OnceCell::new(),
                keyboard_requested: Cell::new(false),
                hover_suppressed: Cell::new(false),
                hover_opened: Cell::new(false),
                hover_timer: RefCell::default(),
                transition_timer: RefCell::default(),
                morphing: Cell::new(false),
                hover_grace_frame: Cell::new(None),
                outside_monitor: RefCell::default(),
                reveal: Cell::new(0.0),
                from_surface: Cell::new(None),
                setup_origin: Cell::new(Surface::Usage),
                power_appearance_refreshes: Cell::new(0),
            }
        })
    }

    pub(crate) fn get_display(&self) -> Option<(Display, bool)> {
        self.display
            .borrow()
            .clone()
            .map(|display| (display, self.fallback.get()))
    }

    pub(crate) fn set_display(&self, preference: Option<DisplayPreference>) {
        self.preference.replace(preference);
        self.refresh_displays();
    }

    pub(crate) fn refresh_displays(&self) {
        let screens = displays(self.mtm);
        let preference = self.preference.borrow();
        let selected = resolve_display(&screens, preference.as_ref());
        self.fallback
            .set(selected.is_some_and(|(_, fallback)| fallback));
        let selected = selected.map(|(screen, _)| screen.clone());
        if *self.display.borrow() != selected {
            self.clear_hover_grace();
            self.display.replace(selected);
            self.transition(false, TransitionKind::Morph);
            self.place_pet();
        }
        if self.display.borrow().is_some() {
            if !self.notch.isVisible() {
                self.notch.orderFrontRegardless();
            }
        } else {
            self.clear_hover_grace();
            self.view.unmount();
            self.notch.orderOut(None);
            if let Some(prototype) = &self.prototype {
                prototype.panel.orderOut(None);
            }
        }
    }

    pub(crate) fn space_changed(&self) {
        clear_timer(&self.hover_timer);
        self.morphing.set(false);
        self.clear_hover_grace();
        self.hover_suppressed.set(false);
        if self.expanded.get() && !self.notch.isKeyWindow() {
            self.set_expanded(false, false);
        }
        self.refresh_displays();
    }

    pub(crate) fn set_board(&self, surface: Surface, board: Board) {
        self.boards.borrow_mut()[route_index(surface)] = board;
        if self.surface.get() == surface {
            self.sync_board();
        }
    }

    pub(crate) fn set_ambient(&self, ambient: Option<Ambient>) {
        let width_changed = self.ambient.borrow().is_some() != ambient.is_some();
        self.ambient.replace(ambient.clone());
        self.view.apply_ambient(ambient);
        if width_changed && !self.expanded.get() {
            self.transition(true, TransitionKind::Morph);
        }
    }

    pub(crate) fn set_finish(&self, finish: halo_ui::ShellFinish) {
        self.view.set_finish(finish);
    }

    pub(crate) fn refresh_power_appearance(&self) {
        debug_assert!(MainThreadMarker::new().is_some());
        self.power_appearance_refreshes
            .set(self.power_appearance_refreshes.get() + 1);
        self.view.refresh_power_appearance();
    }

    pub(crate) fn power_appearance_refreshes(&self) -> u64 {
        self.power_appearance_refreshes.get()
    }

    pub(crate) fn set_file_tray_enabled(&self, enabled: bool) {
        self.view.set_file_tray_enabled(enabled);
        if !enabled && self.surface.get() == Surface::Tray {
            self.handle(Action::Select(Surface::Usage));
        }
    }

    fn sync_board(&self) {
        let surface = self.surface.get();
        let board = self.boards.borrow()[route_index(surface)].clone();
        self.view.apply_board(surface, board);
    }

    pub(crate) fn handle(&self, action: Action) {
        match action {
            Action::Open => self.set_expanded(true, true),
            Action::Select(surface) => {
                let previous = self.surface.replace(surface);
                if previous != surface {
                    if surface == Surface::Setup {
                        self.setup_origin.set(previous);
                        self.view.set_back_destination(previous);
                    }
                    self.view.unmount();
                    self.sync_board();
                    if self.expanded.get() {
                        clear_timer(&self.hover_timer);
                        self.clear_hover_grace();
                        if !self.notch.isKeyWindow()
                            && !self.keyboard_requested.get()
                            && self.pointer_inside()
                        {
                            let old_frame = self.notch.frame();
                            if old_frame.size.width > 0.0 && old_frame.size.height > 0.0 {
                                self.hover_grace_frame.set(Some(grace_rect_from(old_frame)));
                            }
                        }
                        self.from_surface.set(Some(previous));
                        self.transition(true, TransitionKind::Morph);
                    } else {
                        self.from_surface.set(None);
                        self.set_expanded(true, false);
                    }
                } else if !self.expanded.get() {
                    self.set_expanded(true, false);
                }
            }
            Action::Back if self.surface.get() == Surface::Setup => {
                self.handle(Action::Select(self.setup_origin.get()));
                if self.notch.isKeyWindow() {
                    self.focus_selected_tab();
                }
            }
            Action::Back | Action::Close => {
                self.hover_suppressed.set(self.pointer_inside());
                self.set_expanded(false, false);
            }
            Action::ShowPet(_) | Action::HidePet | Action::TogglePet => {
                if let Some(handler) = self.pet_action.get() {
                    handler(action);
                } else if let Some(prototype) = &self.prototype {
                    let purpose = match action {
                        Action::ShowPet(purpose) => Some(purpose),
                        Action::TogglePet if prototype.purpose.get().is_none() => {
                            Some(PetPurpose::Companion)
                        }
                        _ => None,
                    };
                    prototype.purpose.set(purpose);
                    self.place_pet();
                }
            }
        }
    }

    pub(crate) fn on_pet(&self, handler: PetAction) {
        self.pet_action.set(handler).ok();
    }

    fn place_pet(&self) {
        if let Some(prototype) = &self.prototype {
            if let (Some(display), Some(purpose)) =
                (self.display.borrow().as_ref(), prototype.purpose.get())
            {
                let frame = display.pet_frame(PetView::SIZE.width, PetView::SIZE.height);
                prototype.panel.setFrame_display(frame, true);
                prototype.view.apply(frame.size, purpose);
                prototype.panel.orderFrontRegardless();
            } else {
                prototype.panel.orderOut(None);
            }
        }
    }

    pub(crate) fn cleanup(&self) {
        clear_timer(&self.hover_timer);
        clear_timer(&self.transition_timer);
        self.morphing.set(false);
        self.clear_hover_grace();
        self.view.unmount();
        self.notch.orderOut(None);
        if let Some(prototype) = &self.prototype {
            prototype.panel.orderOut(None);
        }
    }

    fn clear_hover_grace(&self) {
        self.hover_grace_frame.set(None);
        clear_monitor(&self.outside_monitor);
    }

    fn arm_outside_monitor(&self) {
        if self.forced_pointer.is_some() || self.outside_monitor.borrow().is_some() {
            return;
        }
        let weak = self.weak.clone();
        let handler = RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| {
            let Some(shell) = weak.upgrade() else {
                return;
            };
            if !shell.expanded.get() || shell.notch.isKeyWindow() {
                shell.clear_hover_grace();
                return;
            }
            // SAFETY: AppKit supplies a live NSEvent for the duration of the monitor callback.
            let kind = unsafe { event.as_ref() }.r#type();
            match kind {
                NSEventType::LeftMouseDown | NSEventType::RightMouseDown => {
                    if !shell.pointer_inside() {
                        shell.clear_hover_grace();
                        shell.set_expanded(false, false);
                    }
                }
                NSEventType::MouseMoved => {
                    if shell.pointer_inside() {
                        shell.clear_hover_grace();
                    } else if !shell.pointer_in_grace_zone() {
                        shell.clear_hover_grace();
                        shell.pointer(Pointer::Exited);
                    }
                }
                _ => {}
            }
        });
        let mask =
            NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::MouseMoved;
        let monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &handler);
        self.outside_monitor.replace(monitor);
    }

    pub(crate) fn pointer(&self, event: Pointer) {
        clear_timer(&self.hover_timer);
        if event == Pointer::Entered && self.expanded.get() {
            self.clear_hover_grace();
        }
        if event == Pointer::Exited && !self.pointer_inside() {
            self.hover_suppressed.set(false);
        }
        if self.notch.isKeyWindow() || self.keyboard_requested.get() {
            return;
        }
        if event == Pointer::Exited {
            if self.morphing.get() {
                return;
            }
            if self.expanded.get() && self.pointer_in_grace_zone() {
                self.arm_outside_monitor();
                return;
            }
        }
        let opening = event == Pointer::Entered;
        if opening == self.expanded.get() || (opening && self.hover_suppressed.get()) {
            return;
        }
        let weak = self.weak.clone();
        let delay = if opening {
            HOVER_ENTER_SECONDS
        } else {
            HOVER_EXIT_SECONDS
        };
        self.hover_timer.replace(Some(timer(delay, false, move |_| {
            if let Some(shell) = weak.upgrade() {
                let inside = shell.pointer_inside();
                if opening == inside
                    && !shell.notch.isKeyWindow()
                    && !shell.keyboard_requested.get()
                {
                    shell.hover_opened.set(opening);
                    shell.set_expanded(opening, false);
                }
            }
        })));
    }

    fn pointer_location(&self) -> Option<NSPoint> {
        match &self.forced_pointer {
            Some(pointer) => pointer.get(),
            None => Some(NSEvent::mouseLocation()),
        }
    }

    fn pointer_inside(&self) -> bool {
        self.notch.isVisible()
            && self
                .pointer_location()
                .is_some_and(|point| rect_contains(self.notch.frame(), point))
    }

    fn pointer_in_grace_zone(&self) -> bool {
        self.hover_grace_frame
            .get()
            .zip(self.pointer_location())
            .is_some_and(|(frame, point)| rect_contains(frame, point))
    }

    fn set_expanded(&self, expanded: bool, keyboard: bool) {
        clear_timer(&self.hover_timer);
        if !expanded {
            self.morphing.set(false);
            self.clear_hover_grace();
            self.view.unmount();
            self.hover_opened.set(false);
            self.keyboard_requested.set(false);
            self.notch.end_keyboard_navigation();
        } else if keyboard {
            self.clear_hover_grace();
            self.hover_opened.set(false);
            self.keyboard_requested.set(true);
        }
        if self.expanded.replace(expanded) != expanded {
            self.transition(
                true,
                if expanded {
                    TransitionKind::Expand
                } else {
                    TransitionKind::Collapse
                },
            );
        } else if keyboard && self.reveal.get() >= 1.0 {
            self.finish_keyboard_entry();
        }
    }

    fn target_size(&self, display: &Display) -> NSSize {
        if self.expanded.get() {
            let surface = self.surface.get();
            let camera_clearance = if display.has_hardware_notch && surface != Surface::Usage {
                (display.notch_height + 6.0 - 12.0).max(0.0)
            } else {
                0.0
            };
            NSSize::new(
                Surface::WIDTH.min((display.frame.size.width - 24.0).max(display.notch_width)),
                (surface.height() + camera_clearance)
                    .min(display.frame.size.height)
                    .min(display.visible_frame.size.height + display.notch_height),
            )
        } else {
            let wings = if self.ambient.borrow().is_some() {
                AMBIENT_WINGS_WIDTH
            } else {
                0.0
            };
            NSSize::new(
                (display.notch_width + wings).min(display.frame.size.width),
                display.notch_height.min(display.frame.size.height),
            )
        }
    }

    fn finish_transition_hover(&self, kind: TransitionKind) {
        if !self.expanded.get() && !self.pointer_inside() {
            self.hover_suppressed.set(false);
        }
        match kind {
            TransitionKind::Expand => {
                if self.hover_opened.get()
                    && self.expanded.get()
                    && !self.pointer_inside()
                    && !self.notch.isKeyWindow()
                {
                    // A pointer may leave the newly sized tracking area before AppKit delivers exit.
                    self.pointer(Pointer::Exited);
                }
            }
            TransitionKind::Morph => {
                if self.expanded.get() {
                    if self.pointer_inside() || self.notch.isKeyWindow() {
                        self.clear_hover_grace();
                    } else if self.pointer_in_grace_zone() {
                        self.arm_outside_monitor();
                    } else if self.hover_grace_frame.get().is_some() {
                        self.clear_hover_grace();
                        self.pointer(Pointer::Exited);
                    }
                }
            }
            TransitionKind::Collapse => {
                self.clear_hover_grace();
            }
        }
    }

    fn transition(&self, animate: bool, kind: TransitionKind) {
        clear_timer(&self.transition_timer);
        self.morphing.set(false);
        let Some(display) = self.display.borrow().clone() else {
            return;
        };
        let target = self.target_size(&display);
        let target_reveal = f64::from(self.expanded.get());
        let from = self.notch.frame().size;
        let from_reveal = self.reveal.get();
        let reduce_motion = halo_ui::motion::should_reduce_motion();
        let from_surface = if matches!(kind, TransitionKind::Morph) {
            self.from_surface.get()
        } else {
            self.from_surface.set(None);
            None
        };
        let tab_sliding = from_surface.is_some_and(|prev| prev != self.surface.get());
        if !animate || reduce_motion || (from == target && !tab_sliding) {
            self.from_surface.set(None);
            self.apply_frame(&display, target, target_reveal, true, None, 1.0, false);
            self.finish_keyboard_entry();
            self.finish_transition_hover(kind);
            return;
        }

        let duration_ms = match kind {
            TransitionKind::Expand => halo_ui::motion::DURATION_EXPAND_MS,
            TransitionKind::Collapse => halo_ui::motion::DURATION_COLLAPSE_MS,
            TransitionKind::Morph => halo_ui::motion::DURATION_MORPH_MS,
        };
        let duration = Duration::from_millis(duration_ms);
        let min_w = display.notch_width.min(from.width).min(target.width);
        let min_h = display.notch_height.min(from.height).min(target.height);
        self.morphing.set(matches!(kind, TransitionKind::Morph));
        let weak = self.weak.clone();
        let start = Instant::now();
        self.transition_timer
            .replace(Some(timer(1.0 / 60.0, true, move |timer| {
                let Some(shell) = weak.upgrade() else {
                    timer.invalidate();
                    return;
                };
                let time = (start.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.0);
                let progress = match kind {
                    TransitionKind::Expand => halo_ui::motion::spring_expand(time),
                    TransitionKind::Collapse => halo_ui::motion::ease_collapse(time),
                    TransitionKind::Morph => halo_ui::motion::ease_morph(time),
                };
                let width = halo_ui::motion::lerp(from.width, target.width, progress)
                    .clamp(min_w, display.frame.size.width);
                let height = halo_ui::motion::lerp(from.height, target.height, progress)
                    .clamp(min_h, display.frame.size.height);
                let reveal =
                    halo_ui::motion::lerp(from_reveal, target_reveal, progress).clamp(0.0, 1.0);
                let tab_progress = halo_ui::motion::ease_morph(time);
                if time == 1.0 {
                    timer.invalidate();
                    shell.morphing.set(false);
                    shell.from_surface.set(None);
                    shell.apply_frame(
                        &display,
                        target,
                        target_reveal,
                        true,
                        None,
                        1.0,
                        !reduce_motion,
                    );
                    shell.finish_keyboard_entry();
                    shell.finish_transition_hover(kind);
                } else {
                    shell.apply_frame(
                        &display,
                        NSSize::new(width, height),
                        reveal,
                        false,
                        from_surface,
                        tab_progress,
                        false,
                    );
                }
            })));
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_frame(
        &self,
        display: &Display,
        size: NSSize,
        reveal: f64,
        settled: bool,
        from_surface: Option<Surface>,
        tab_progress: f64,
        animate_mount: bool,
    ) {
        let frame = display.notch_frame(size.width, size.height);
        self.reveal.set(reveal);
        self.notch.setFrame_display(frame, false);
        self.view.apply_layout(Layout {
            size: frame.size,
            camera: NSSize::new(display.notch_width, display.notch_height),
            expanded: self.expanded.get(),
            settled,
            reveal,
            hardware_notch: display.has_hardware_notch,
            from_surface,
            tab_progress,
            animate_mount,
        });
        self.notch.displayIfNeeded();
    }

    fn finish_keyboard_entry(&self) {
        if self.keyboard_requested.replace(false) && self.expanded.get() {
            self.clear_hover_grace();
            self.notch.begin_keyboard_navigation();
            self.focus_selected_tab();
        }
    }

    pub(crate) fn key(&self, key: PanelKey) -> bool {
        let first = self.notch.firstResponder();
        let current = |view: &NSView| {
            let responder: &NSResponder = view;
            first.as_deref().is_some_and(|first| {
                std::ptr::eq(first, responder)
                    || view
                        .downcast_ref::<NSControl>()
                        .and_then(NSControl::currentEditor)
                        .is_some_and(|editor| {
                            let responder: &NSResponder = &editor;
                            std::ptr::eq(first, responder)
                        })
            })
        };
        match key {
            PanelKey::Escape => {
                if self.view.route_escape() {
                    return true;
                }
                self.handle(Action::Back);
                true
            }
            PanelKey::Tab { backward } => {
                let shell = self.view.keyboard_controls().map(|button| {
                    let view: &NSView = button;
                    view.retain()
                });
                let mut controls: Vec<_> = shell.collect();
                controls.extend(
                    self.view
                        .route_keyboard_controls()
                        .into_iter()
                        .filter(|view| {
                            view.window().is_some() && !view.isHiddenOrHasHiddenAncestor()
                        }),
                );
                if controls.is_empty() {
                    return false;
                }
                let count = controls.len();
                let index = controls.iter().position(|view| current(view));
                if self.view.route_tab(halo_ui::RouteTab::Inside, backward) {
                    if self.view.route_tab(halo_ui::RouteTab::Advance, backward) {
                        return true;
                    }
                } else if index.is_some_and(|index| {
                    if backward {
                        index == 0
                    } else {
                        index == count - 1
                    }
                }) && self.view.route_tab(halo_ui::RouteTab::Enter, backward)
                {
                    return true;
                }
                let next = match (index, backward) {
                    (Some(index), false) => (index + 1) % count,
                    (Some(index), true) => (index + count - 1) % count,
                    (None, false) => 0,
                    (None, true) => count - 1,
                };
                let view = &controls[next];
                let focused = self.notch.makeFirstResponder(Some(view));
                if focused {
                    self.view.reveal_focused_control(view);
                }
                focused
            }
            PanelKey::Activate => self
                .view
                .keyboard_controls()
                .find(|button| current(button))
                .is_some_and(|button| {
                    button.activate();
                    true
                }),
            PanelKey::PreviousTab | PanelKey::NextTab | PanelKey::FirstTab | PanelKey::LastTab => {
                let tabs = Surface::TABS;
                let index = tabs
                    .iter()
                    .position(|&surface| current(self.view.button_for(surface)));
                let Some(index) = index else { return false };
                let next = match key {
                    PanelKey::PreviousTab => (index + tabs.len() - 1) % tabs.len(),
                    PanelKey::NextTab => (index + 1) % tabs.len(),
                    PanelKey::FirstTab => 0,
                    PanelKey::LastTab => tabs.len() - 1,
                    _ => unreachable!(),
                };
                self.handle(Action::Select(tabs[next]));
                self.focus_selected_tab();
                true
            }
        }
    }

    fn focus_clicked_input(&self, point: NSPoint) {
        for view in self.view.route_keyboard_controls() {
            let Some(field) = view.downcast_ref::<NSTextField>() else {
                continue;
            };
            let local = field.convertPoint_fromView(point, None);
            let bounds = field.bounds();
            if field.isEditable()
                && field.isEnabled()
                && field.window().is_some()
                && !field.isHiddenOrHasHiddenAncestor()
                && local.x >= bounds.origin.x
                && local.x < bounds.origin.x + bounds.size.width
                && local.y >= bounds.origin.y
                && local.y < bounds.origin.y + bounds.size.height
            {
                self.notch.begin_keyboard_navigation();
                self.notch.makeFirstResponder(Some(field));
                break;
            }
        }
    }

    fn focus_selected_tab(&self) {
        let surface = self.surface.get();
        let target = if surface == Surface::Setup {
            self.view.back_button()
        } else {
            self.view.button_for(surface)
        };
        self.notch.makeFirstResponder(Some(target));
    }

    pub(crate) fn prepare(&self) {
        self.sync_board();
        self.refresh_displays();
    }
}

fn route_index(surface: Surface) -> usize {
    Surface::ALL
        .iter()
        .position(|&route| route == surface)
        .unwrap()
}

fn disconnected_board(surface: Surface) -> Board {
    let summary = match surface {
        Surface::Focus => "Focus tools are disconnected.",
        Surface::Usage => "Provider usage is disconnected.",
        Surface::Runtime => "Process metrics are disconnected.",
        Surface::Services => "Service discovery is disconnected.",
        Surface::Setup => "Local settings are disconnected.",
        Surface::Tray => "File tray is opt-in under Setup → Display.",
    };
    Board {
        summary: summary.to_owned(),
        sections: Vec::new(),
    }
}

pub(crate) fn timer(
    interval: f64,
    repeats: bool,
    callback: impl Fn(&NSTimer) + 'static,
) -> Retained<NSTimer> {
    let callback = RcBlock::new(move |timer: std::ptr::NonNull<NSTimer>| {
        // SAFETY: AppKit supplies the live firing timer for the duration of the callback.
        callback(unsafe { timer.as_ref() });
    });
    // SAFETY: This is scheduled exclusively on AppKit's main thread in common modes.
    unsafe {
        let timer = NSTimer::timerWithTimeInterval_repeats_block(interval, repeats, &callback);
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
        timer
    }
}

fn clear_timer(timer: &RefCell<Option<Retained<NSTimer>>>) {
    if let Some(timer) = timer.take() {
        timer.invalidate();
    }
}

fn clear_monitor(slot: &RefCell<Option<Retained<AnyObject>>>) {
    let monitor = slot.borrow_mut().take();
    if let Some(monitor) = monitor {
        // SAFETY: `monitor` was returned by `NSEvent::addGlobalMonitorForEventsMatchingMask_handler`
        // and removed at most once after taking ownership out of the `RefCell`.
        unsafe { NSEvent::removeMonitor(&monitor) };
    }
}

fn rect_contains(frame: NSRect, point: NSPoint) -> bool {
    point.x >= frame.origin.x
        && point.x < frame.origin.x + frame.size.width
        && point.y >= frame.origin.y
        && point.y < frame.origin.y + frame.size.height
}

/// Extend a Cocoa bottom-left screen rect by 12pt left, right, and bottom (leaving top anchored).
fn grace_rect_from(frame: NSRect) -> NSRect {
    NSRect::new(
        NSPoint::new(frame.origin.x - 12.0, frame.origin.y - 12.0),
        NSSize::new(frame.size.width + 24.0, frame.size.height + 12.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_contains_uses_half_open_cocoa_bounds() {
        let frame = NSRect::new(NSPoint::new(100.0, 200.0), NSSize::new(780.0, 292.0));
        assert!(rect_contains(frame, NSPoint::new(100.0, 200.0)));
        assert!(rect_contains(frame, NSPoint::new(500.0, 491.9)));
        assert!(!rect_contains(frame, NSPoint::new(880.0, 300.0)));
        assert!(!rect_contains(frame, NSPoint::new(500.0, 492.0)));
        assert!(!rect_contains(frame, NSPoint::new(99.9, 300.0)));
        assert!(!rect_contains(frame, NSPoint::new(500.0, 199.9)));
    }

    #[test]
    fn grace_rect_keeps_old_bottom_dock_cursor_inside_after_tab_shrink() {
        // Cocoa screen coordinates: screen top is y=1000, Setup (456pt) spans y=544..1000,
        // Usage (292pt) shrinks upward to span y=708..1000.
        let setup_frame = NSRect::new(NSPoint::new(300.0, 544.0), NSSize::new(780.0, 456.0));
        let usage_frame = NSRect::new(NSPoint::new(300.0, 708.0), NSSize::new(780.0, 292.0));
        let grace = grace_rect_from(setup_frame);

        // Cursor that clicked the old bottom dock (y=560) is outside Usage but inside grace.
        let old_dock_cursor = NSPoint::new(690.0, 560.0);
        assert!(!rect_contains(usage_frame, old_dock_cursor));
        assert!(rect_contains(grace, old_dock_cursor));

        // 12pt cushion on left, right, and bottom; top stays flush at y=1000.
        assert!(rect_contains(grace, NSPoint::new(289.0, 533.0)));
        assert!(rect_contains(grace, NSPoint::new(1091.0, 533.0)));
        assert!(!rect_contains(grace, NSPoint::new(690.0, 531.5)));
        assert!(!rect_contains(grace, NSPoint::new(690.0, 1000.0)));

        // Negative-origin external display coordinates (screen left of & below primary).
        let ext_setup = NSRect::new(NSPoint::new(-1920.0, -400.0), NSSize::new(780.0, 456.0));
        let ext_usage = NSRect::new(NSPoint::new(-1920.0, -236.0), NSSize::new(780.0, 292.0));
        let ext_grace = grace_rect_from(ext_setup);
        let ext_cursor = NSPoint::new(-1530.0, -384.0);
        assert!(!rect_contains(ext_usage, ext_cursor));
        assert!(rect_contains(ext_grace, ext_cursor));
        assert!(!rect_contains(ext_grace, NSPoint::new(-1530.0, -412.5)));
    }
}
