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
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{
    NSAccessibility, NSControl, NSEvent, NSResponder, NSTextField, NSView, NSWorkspace,
};
use objc2_foundation::{
    NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSTimer, ns_string,
};

const HOVER_ENTER_SECONDS: f64 = 0.075;
const HOVER_EXIT_SECONDS: f64 = 0.22;
const ANIMATION: Duration = Duration::from_millis(270);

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
    reveal: Cell<f64>,
    setup_origin: Cell<Surface>,
    session_rows: Cell<usize>,
    session_detail: Cell<bool>,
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
                surface: Cell::new(Surface::Sessions),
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
                reveal: Cell::new(0.0),
                setup_origin: Cell::new(Surface::Sessions),
                session_rows: Cell::new(0),
                session_detail: Cell::new(false),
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
            self.display.replace(selected);
            self.transition(false);
            self.place_pet();
        }
        if self.display.borrow().is_some() {
            if !self.notch.isVisible() {
                self.notch.orderFrontRegardless();
            }
        } else {
            self.view.unmount();
            self.notch.orderOut(None);
            if let Some(prototype) = &self.prototype {
                prototype.panel.orderOut(None);
            }
        }
    }

    pub(crate) fn space_changed(&self) {
        clear_timer(&self.hover_timer);
        self.hover_suppressed.set(false);
        if self.expanded.get() && !self.notch.isKeyWindow() {
            self.set_expanded(false, false);
        }
        self.refresh_displays();
    }

    pub(crate) fn set_board(&self, surface: Surface, board: Board) {
        if surface == Surface::Sessions && self.forced_pointer.is_some() {
            self.session_rows.set(
                board
                    .sections
                    .iter()
                    .map(|section| section.rows.len())
                    .sum(),
            );
        }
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
            self.transition(false);
        }
    }

    pub(crate) fn set_session_layout(&self, rows: usize, detail: bool) {
        let previous = Surface::Sessions.height(
            self.session_rows.replace(rows),
            self.session_detail.replace(detail),
        );
        if self.expanded.get()
            && self.surface.get() == Surface::Sessions
            && previous != Surface::Sessions.height(rows, detail)
        {
            // The native Sessions view has already swapped its content. Resize
            // in the same event turn so AppKit never paints it at the old height.
            self.transition(false);
        }
    }

    pub(crate) fn set_session_selection(&self, detail: bool) {
        self.set_session_layout(self.session_rows.get(), detail);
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
                        self.transition(true);
                    } else {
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
        self.view.unmount();
        self.notch.orderOut(None);
        if let Some(prototype) = &self.prototype {
            prototype.panel.orderOut(None);
        }
    }

    pub(crate) fn pointer(&self, event: Pointer) {
        clear_timer(&self.hover_timer);
        if event == Pointer::Exited && !self.pointer_inside() {
            self.hover_suppressed.set(false);
        }
        if self.notch.isKeyWindow() || self.keyboard_requested.get() {
            return;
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

    fn pointer_inside(&self) -> bool {
        let location = match &self.forced_pointer {
            Some(pointer) => pointer.get(),
            None => Some(NSEvent::mouseLocation()),
        };
        let frame = self.notch.frame();
        location.is_some_and(|point| {
            self.notch.isVisible()
                && point.x >= frame.origin.x
                && point.x < frame.origin.x + frame.size.width
                && point.y >= frame.origin.y
                && point.y < frame.origin.y + frame.size.height
        })
    }

    fn set_expanded(&self, expanded: bool, keyboard: bool) {
        clear_timer(&self.hover_timer);
        if !expanded {
            self.view.unmount();
            self.hover_opened.set(false);
            self.keyboard_requested.set(false);
            self.notch.end_keyboard_navigation();
        } else if keyboard {
            self.hover_opened.set(false);
            self.keyboard_requested.set(true);
        }
        if self.expanded.replace(expanded) != expanded {
            self.transition(true);
        } else if keyboard && self.reveal.get() >= 1.0 {
            self.finish_keyboard_entry();
        }
    }

    fn target_size(&self, display: &Display) -> NSSize {
        if self.expanded.get() {
            NSSize::new(
                Surface::WIDTH.min((display.frame.size.width - 24.0).max(display.notch_width)),
                self.surface
                    .get()
                    .height(self.session_rows.get(), self.session_detail.get())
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

    fn transition(&self, animate: bool) {
        clear_timer(&self.transition_timer);
        let Some(display) = self.display.borrow().clone() else {
            return;
        };
        let target = self.target_size(&display);
        let target_reveal = f64::from(self.expanded.get());
        let from = self.notch.frame().size;
        let from_reveal = self.reveal.get();
        let reduce_motion = objc2::available!(macos = 10.12)
            && NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        if !animate || reduce_motion || from == target {
            self.apply_frame(&display, target, target_reveal, true);
            self.finish_keyboard_entry();
            return;
        }

        let weak = self.weak.clone();
        let start = Instant::now();
        self.transition_timer
            .replace(Some(timer(1.0 / 60.0, true, move |timer| {
                let Some(shell) = weak.upgrade() else {
                    timer.invalidate();
                    return;
                };
                let time = (start.elapsed().as_secs_f64() / ANIMATION.as_secs_f64()).min(1.0);
                let easing = 1.0 - (1.0 - time).powi(3);
                let width = from.width + (target.width - from.width) * easing;
                let height = from.height + (target.height - from.height) * easing;
                let reveal = from_reveal + (target_reveal - from_reveal) * easing;
                shell.apply_frame(&display, NSSize::new(width, height), reveal, time == 1.0);
                if time == 1.0 {
                    timer.invalidate();
                    shell.finish_keyboard_entry();
                    if !shell.expanded.get() && !shell.pointer_inside() {
                        shell.hover_suppressed.set(false);
                    }
                    if shell.hover_opened.get()
                        && shell.expanded.get()
                        && !shell.pointer_inside()
                        && !shell.notch.isKeyWindow()
                    {
                        // A pointer may leave the newly sized tracking area before AppKit delivers exit.
                        shell.pointer(Pointer::Exited);
                    }
                }
            })));
    }

    fn apply_frame(&self, display: &Display, size: NSSize, reveal: f64, settled: bool) {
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
        });
        self.notch.displayIfNeeded();
    }

    fn finish_keyboard_entry(&self) {
        if self.keyboard_requested.replace(false) && self.expanded.get() {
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
        Surface::Sessions => "Session data is disconnected.",
        Surface::Focus => "Focus tools are disconnected.",
        Surface::Usage => "Provider usage is disconnected.",
        Surface::Runtime => "Process metrics are disconnected.",
        Surface::Services => "Service discovery is disconnected.",
        Surface::Setup => "Local settings are disconnected.",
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
