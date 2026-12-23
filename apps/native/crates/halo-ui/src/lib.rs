mod model;
mod pet;
mod views;

pub use model::{Action, Ambient, Board, PetPurpose, Pointer, Row, Section, Surface, Tone};
pub use pet::PetView;
pub use views::ActionButton;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
    NSImage, NSImageScaling, NSImageView, NSLineBreakMode, NSScrollView, NSTextAlignment,
    NSTextField, NSView,
};
use objc2_foundation::{NSData, NSPoint, NSRect, NSSize, NSString, ns_string};
use views::{Canvas, attach, clear, color, label, rect, round_rect};

const APP_ICON_PNG: &[u8] = include_bytes!("../../../resources/app-icon.png");

const BOARD_INSET: f64 = 12.0;
const NAV_HEIGHT: f64 = 32.0;
const NAV_GAP: f64 = 8.0;
const BOARD_SCROLL_INSET: f64 = 15.0;
/// Combined width for the two collapsed activity labels beside the camera area.
pub const AMBIENT_WINGS_WIDTH: f64 = 216.0;

#[derive(Clone, Copy)]
pub struct Layout {
    pub size: NSSize,
    pub camera: NSSize,
    pub expanded: bool,
    /// True at the final frame, so expensive child layout runs once per resize.
    pub settled: bool,
    /// Amount of board chrome that should be visible while the panel frame is animating.
    pub reveal: f64,
    pub hardware_notch: bool,
}

/// Stable main-thread view and its optional host-managed resize and activation callbacks.
#[derive(Clone, Copy)]
pub enum RouteTab {
    Inside,
    Enter,
    Advance,
}

#[derive(Clone)]
pub struct RouteView {
    view: Retained<NSView>,
    layout: Rc<dyn Fn(NSRect)>,
    active: Rc<dyn Fn(bool)>,
    keyboard: Rc<dyn Fn() -> Vec<Retained<NSView>>>,
    escape: Rc<dyn Fn() -> bool>,
    focus_reveal: Rc<dyn Fn(&NSView)>,
    tab: Rc<dyn Fn(RouteTab, bool) -> bool>,
}

impl RouteView {
    pub fn new(view: &NSView) -> Self {
        let view = view.retain();
        let child = view.clone();
        Self {
            view,
            layout: Rc::new(move |frame| child.setFrame(frame)),
            active: Rc::new(|_| {}),
            keyboard: Rc::new(Vec::new),
            escape: Rc::new(|| false),
            tab: Rc::new(|_, _| false),
            focus_reveal: Rc::new(|view| {
                view.scrollRectToVisible(view.bounds());
            }),
        }
    }

    pub fn on_resize(mut self, layout: impl Fn(NSRect) + 'static) -> Self {
        self.layout = Rc::new(layout);
        self
    }

    pub fn on_active(mut self, active: impl Fn(bool) + 'static) -> Self {
        self.active = Rc::new(active);
        self
    }
    pub fn on_keyboard(mut self, controls: impl Fn() -> Vec<Retained<NSView>> + 'static) -> Self {
        self.keyboard = Rc::new(controls);
        self
    }

    pub fn on_escape(mut self, escape: impl Fn() -> bool + 'static) -> Self {
        self.escape = Rc::new(escape);
        self
    }
    pub fn on_focus_reveal(mut self, reveal: impl Fn(&NSView) + 'static) -> Self {
        self.focus_reveal = Rc::new(reveal);
        self
    }
    pub fn on_tab(mut self, tab: impl Fn(RouteTab, bool) -> bool + 'static) -> Self {
        self.tab = Rc::new(tab);
        self
    }
}

pub struct ShellView {
    root: Retained<Canvas>,
    notch_button: Retained<ActionButton>,
    ambient_left: Retained<NSTextField>,
    ambient_right: Retained<NSTextField>,
    nav: Vec<Retained<ActionButton>>,
    back: Retained<ActionButton>,
    close: Retained<ActionButton>,
    brand_icon: Retained<NSImageView>,
    brand: Retained<NSTextField>,
    scroll: Retained<NSScrollView>,
    show_pet: Retained<ActionButton>,
    route_host: Retained<Canvas>,
    routes: RefCell<[Option<RouteView>; 5]>,
    mounted: Cell<Option<Surface>>,
    mounted_size: Cell<NSSize>,
    surface: Rc<Cell<Surface>>,
    board: RefCell<Board>,
    ambient: RefCell<Option<Ambient>>,
    layout: Cell<Layout>,
    rendered_board_width: Cell<f64>,
}

impl ShellView {
    pub fn new(
        mtm: MainThreadMarker,
        action: Rc<dyn Fn(Action)>,
        pointer: Rc<dyn Fn(Pointer)>,
    ) -> Self {
        // SAFETY: AppKit's font weights are process-lifetime constants.
        let (medium, regular) = unsafe { (NSFontWeightMedium, NSFontWeightRegular) };
        let root = Canvas::new(mtm, NSRect::ZERO, Some(pointer));
        let notch_action = action.clone();
        let notch_button = ActionButton::new(mtm, "Open Agent Halo", None, move || {
            notch_action(Action::Open);
        });
        notch_button.setTitle(ns_string!(""));
        notch_button.setBordered(false);
        let ambient_left = label(
            &root,
            "",
            NSRect::ZERO,
            11.0,
            medium,
            0xffffff,
            NSTextAlignment::Right,
        );
        let ambient_right = label(
            &root,
            "",
            NSRect::ZERO,
            11.0,
            medium,
            0xffffff,
            NSTextAlignment::Left,
        );
        ambient_left.setAccessibilityElement(false);
        ambient_right.setAccessibilityElement(false);
        for field in [&ambient_left, &ambient_right] {
            field.setMaximumNumberOfLines(1);
            field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        }
        attach(&root, &notch_button);

        let brand_icon = NSImageView::initWithFrame(NSImageView::alloc(mtm), NSRect::ZERO);
        let icon_data = NSData::with_bytes(APP_ICON_PNG);
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &icon_data) {
            image.setSize(NSSize::new(18.0, 18.0));
            brand_icon.setImage(Some(&image));
        }
        brand_icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        brand_icon.setAccessibilityElement(false);
        attach(&root, &brand_icon);

        let brand = label(
            &root,
            "Agent Halo",
            NSRect::ZERO,
            13.0,
            medium,
            0xf2f3f5,
            NSTextAlignment::Left,
        );
        let nav: Vec<_> = Surface::ALL
            .into_iter()
            .map(|surface| {
                let action = action.clone();
                let button =
                    ActionButton::new(mtm, surface.title(), Some(surface.symbol()), move || {
                        action(Action::Select(surface));
                    });
                button.setAccessibilityIdentifier(Some(&NSString::from_str(surface.title())));
                attach(&root, &button);
                button
            })
            .collect();
        let back_action = action.clone();
        let back = ActionButton::new(mtm, "Back", Some("chevron.left"), move || {
            back_action(Action::Back);
        });
        back.tint(Some(&color(0xf2f3f5, 1.0)));
        back.setHidden(true);
        attach(&root, &back);
        let close_action = action.clone();
        let close = ActionButton::new(mtm, "Close panel", Some("xmark"), move || {
            close_action(Action::Close);
        });
        close.tint(Some(&color(0xcfd0d4, 1.0)));
        attach(&root, &close);

        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), NSRect::ZERO);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setLineScroll(32.0);
        attach(&root, &scroll);
        let route_host = Canvas::new(mtm, NSRect::ZERO, None);
        route_host.setClipsToBounds(true);
        route_host.setHidden(true);
        attach(&root, &route_host);
        // This button belongs to the document during the two views that expose the Pet.
        let surface = Rc::new(Cell::new(Surface::Focus));
        let show_pet = ActionButton::new(mtm, "Show Pet", None, {
            let surface = surface.clone();
            move || {
                let purpose = if surface.get() == Surface::Focus {
                    PetPurpose::Companion
                } else {
                    PetPurpose::Preview
                };
                action(Action::ShowPet(purpose));
            }
        });
        show_pet.setBordered(false);
        show_pet.setFont(Some(&objc2_app_kit::NSFont::systemFontOfSize_weight(
            12.0, regular,
        )));

        // SAFETY: All key views are retained siblings along the same native window key loop.
        for pair in nav.windows(2) {
            unsafe { pair[0].setNextKeyView(Some(&pair[1])) };
        }
        unsafe {
            nav.last().unwrap().setNextKeyView(Some(&close));
            close.setNextKeyView(Some(&nav[0]));
        }
        Self {
            root,
            notch_button,
            ambient_left,
            ambient_right,
            nav,
            back,
            close,
            brand_icon,
            brand,
            scroll,
            show_pet,
            route_host,
            routes: RefCell::new(std::array::from_fn(|_| None)),
            mounted: Cell::new(None),
            mounted_size: Cell::new(NSSize::ZERO),
            surface,
            board: RefCell::default(),
            ambient: RefCell::default(),
            layout: Cell::new(Layout {
                size: NSSize::ZERO,
                camera: NSSize::ZERO,
                expanded: false,
                settled: true,
                reveal: 0.0,
                hardware_notch: false,
            }),
            rendered_board_width: Cell::new(0.0),
        }
    }

    pub fn view(&self) -> &NSView {
        &self.root
    }

    pub fn button_for(&self, surface: Surface) -> &ActionButton {
        &self.nav[surface.index()]
    }

    pub fn keyboard_controls(&self) -> impl Iterator<Item = &ActionButton> {
        self.nav
            .iter()
            .map(|button| &**button)
            .chain([&*self.back, &*self.close, &*self.show_pet])
            .filter(|button| button.window().is_some() && !button.isHiddenOrHasHiddenAncestor())
    }

    pub fn back_button(&self) -> &ActionButton {
        &self.back
    }

    pub fn set_back_destination(&self, surface: Surface) {
        let title = NSString::from_str(&format!("Back to {}", surface.title()));
        self.back.setAccessibilityLabel(Some(&title));
        self.back.setToolTip(Some(&title));
    }

    pub fn route_keyboard_controls(&self) -> Vec<Retained<NSView>> {
        let Some(surface) = self.mounted.get() else {
            return Vec::new();
        };
        let controls = self.routes.borrow()[surface.index()]
            .as_ref()
            .map(|route| route.keyboard.clone());
        controls.map_or_else(Vec::new, |controls| controls())
    }

    pub fn reveal_focused_control(&self, view: &NSView) {
        let Some(surface) = self.mounted.get() else {
            return;
        };
        let callback = self.routes.borrow()[surface.index()]
            .as_ref()
            .map(|route| route.focus_reveal.clone());
        if let Some(callback) = callback {
            callback(view);
        }
    }

    pub fn route_tab(&self, position: RouteTab, reverse: bool) -> bool {
        let Some(surface) = self.mounted.get() else {
            return false;
        };
        let callback = self.routes.borrow()[surface.index()]
            .as_ref()
            .map(|route| route.tab.clone());
        callback.is_some_and(|callback| callback(position, reverse))
    }

    pub fn route_escape(&self) -> bool {
        let Some(surface) = self.mounted.get() else {
            return false;
        };
        let escape = self.routes.borrow()[surface.index()]
            .as_ref()
            .map(|route| route.escape.clone());
        escape.is_some_and(|escape| escape())
    }

    pub fn pet_button(&self) -> &ActionButton {
        &self.show_pet
    }

    /// A route view must be dedicated to one route and initially detached.
    pub fn set_route(&self, surface: Surface, view: Option<RouteView>) {
        if self.mounted.get() == Some(surface) {
            self.unmount();
        }
        self.routes.borrow_mut()[surface.index()] = view;
        self.apply_layout(self.layout.get());
    }

    pub fn mounted_surface(&self) -> Option<Surface> {
        self.mounted.get()
    }

    pub fn mounted_view(&self) -> Option<Retained<NSView>> {
        let surface = self.mounted.get()?;
        self.routes.borrow()[surface.index()]
            .as_ref()
            .map(|route| route.view.clone())
    }

    pub fn unmount(&self) {
        let Some(surface) = self.mounted.take() else {
            return;
        };
        let route = self.routes.borrow()[surface.index()].clone();
        self.mounted_size.set(NSSize::ZERO);
        self.route_host.setHidden(true);
        if let Some(route) = route {
            route.view.removeFromSuperview();
            (route.active)(false);
        }
    }

    fn mount(&self, surface: Surface, route: RouteView, frame: NSRect) {
        if self.mounted.get() != Some(surface) {
            self.unmount();
            self.route_host.setFrame(frame);
            let child_frame = rect(0.0, 0.0, frame.size.width, frame.size.height);
            attach(&self.route_host, &route.view);
            self.mounted.set(Some(surface));
            self.mounted_size.set(frame.size);
            (route.layout)(child_frame);
            self.route_host.setHidden(false);
            (route.active)(true);
        } else {
            self.route_host.setFrame(frame);
            if self.mounted_size.replace(frame.size) != frame.size {
                (route.layout)(rect(0.0, 0.0, frame.size.width, frame.size.height));
            }
        }
    }

    pub fn apply_board(&self, surface: Surface, board: Board) {
        if self.surface.get() != surface {
            let mut layout = self.layout.get();
            layout.settled = false;
            self.layout.set(layout);
            self.unmount();
        }
        if self.surface.get() == surface && *self.board.borrow() == board {
            return;
        }
        self.surface.set(surface);
        self.board.replace(board);
        self.rendered_board_width.set(0.0);
        self.apply_layout(self.layout.get());
    }

    pub fn apply_ambient(&self, ambient: Option<Ambient>) {
        if *self.ambient.borrow() == ambient {
            return;
        }
        self.ambient.replace(ambient);
        self.apply_layout(self.layout.get());
    }

    pub fn apply_layout(&self, layout: Layout) {
        self.layout.set(layout);
        let size = layout.size;
        let surface = self.surface.get();
        let (background, _, signal) = surface.palette();
        let route = self.routes.borrow()[surface.index()].clone();
        let custom = route.is_some();
        let setup = surface == Surface::Setup;
        let width = size.width;
        let height = size.height;
        let nav_y = layout.camera.height + 2.0;
        let board_y = nav_y + NAV_HEIGHT + NAV_GAP;
        let action_size = 28.0_f64.min(width / 7.0);
        let first_x = (width - BOARD_INSET - action_size * 6.0).max(10.0);
        let underline = first_x + action_size * (surface.index() as f64 + 0.5);
        let tool_buttons = [first_x + action_size * 4.5, first_x + action_size * 5.5];

        self.root.setFrameSize(size);
        let drawing_expanded = layout.expanded || layout.reveal > 0.0;
        let chrome_visible = drawing_expanded && layout.reveal > 0.45 && height > board_y;
        let chrome_alpha = ((layout.reveal - 0.45) / 0.55).clamp(0.0, 1.0);
        let (shoulder, corner) = notch_curves(size);
        let ambient = self.ambient.borrow();
        let tone = ambient.as_ref().map(|ambient| ambient.tone.light_signal());
        self.root.paint(Box::new(move |bounds| {
            clear(bounds);
            draw_notch(bounds, layout.camera, layout.reveal);
            if !chrome_visible {
                if let Some(tone) = tone {
                    let dot_x = width / 2.0 - layout.camera.width / 2.0 - 8.0;
                    if dot_x > 4.0 {
                        round_rect(rect(dot_x, height / 2.0 - 2.5, 5.0, 5.0), 2.5, tone, 1.0);
                    }
                }
                return;
            }
            if setup || !custom {
                round_rect(
                    rect(
                        BOARD_INSET,
                        board_y,
                        width - 2.0 * BOARD_INSET,
                        height - board_y - BOARD_INSET,
                    ),
                    16.0,
                    background,
                    chrome_alpha,
                );
            }
            for x in tool_buttons.into_iter().skip(usize::from(setup)) {
                round_rect(
                    rect(x - 12.0, nav_y + 4.0, 24.0, 24.0),
                    12.0,
                    0xffffff,
                    0.11,
                );
            }
            if surface != Surface::Setup {
                round_rect(
                    rect(underline - 6.0, nav_y + 28.0, 12.0, 2.0),
                    1.0,
                    signal,
                    1.0,
                );
            }
        }));

        self.notch_button.setHidden(drawing_expanded);
        self.notch_button.setFrame(rect(0.0, 0.0, width, height));
        let full_label = ambient.as_ref().map_or_else(
            || "Open Agent Halo".to_owned(),
            |ambient| format!("Open Agent Halo. {} {}", ambient.primary, ambient.secondary),
        );
        self.notch_button
            .setAccessibilityLabel(Some(&NSString::from_str(&full_label)));
        self.notch_button
            .setToolTip(Some(&NSString::from_str(&full_label)));
        let wing = ((width - layout.camera.width) / 2.0).max(0.0);
        let left = ambient.as_ref().map_or("", |ambient| &ambient.primary);
        let right = ambient.as_ref().map_or(
            if layout.hardware_notch {
                ""
            } else {
                "Agent Halo"
            },
            |ambient| &ambient.secondary,
        );
        // The bottom curve reaches its full inset below the text baseline.
        // Contain the whole line within the narrowest part of the silhouette.
        let edge = shoulder + corner;
        let label_y = height / 2.0 - 7.0;
        self.ambient_left.setStringValue(&NSString::from_str(left));
        self.ambient_right
            .setStringValue(&NSString::from_str(right));
        self.ambient_left
            .setFrame(rect(edge, label_y, wing - edge - 15.0, 15.0));
        self.ambient_right
            .setFrame(if ambient.is_none() && !layout.hardware_notch {
                self.ambient_right.setAlignment(NSTextAlignment::Center);
                rect(edge, label_y, width - 2.0 * edge, 15.0)
            } else {
                self.ambient_right.setAlignment(NSTextAlignment::Left);
                rect(width - wing + 7.0, label_y, wing - edge - 7.0, 15.0)
            });
        self.ambient_left.setHidden(drawing_expanded);
        self.ambient_right.setHidden(drawing_expanded);

        self.back.setHidden(!chrome_visible || !setup);
        self.back.setAlphaValue(chrome_alpha);
        self.back
            .setFrame(rect(BOARD_INSET + 2.0, nav_y, 28.0, NAV_HEIGHT));
        let show_brand = chrome_visible && (setup || first_x >= 132.0);
        self.brand_icon.setHidden(!show_brand || setup);
        self.brand_icon.setAlphaValue(chrome_alpha);
        self.brand_icon
            .setFrame(rect(BOARD_INSET + 2.0, nav_y + 7.0, 18.0, 18.0));
        self.brand.setStringValue(if setup {
            ns_string!("Setup")
        } else {
            ns_string!("Agent Halo")
        });
        self.brand.setHidden(!show_brand);
        self.brand.setAlphaValue(chrome_alpha);
        self.brand.setFrame(rect(
            BOARD_INSET + if setup { 35.0 } else { 25.0 },
            nav_y + 8.0,
            105.0,
            18.0,
        ));
        for (index, button) in self.nav.iter().enumerate() {
            button.setFrame(rect(
                first_x + index as f64 * action_size,
                nav_y,
                action_size,
                31.0,
            ));
            button.setHidden(!chrome_visible || setup);
            button.setAlphaValue(chrome_alpha);
            let selected = Surface::ALL[index] == surface;
            button.setAccessibilitySelected(selected);
            button.tint(Some(&color(if selected { signal } else { 0xcfd0d4 }, 1.0)));
        }
        self.close
            .setFrame(rect(first_x + 5.0 * action_size, nav_y, action_size, 31.0));
        self.close.setHidden(!chrome_visible);
        self.close.setAlphaValue(chrome_alpha);
        if layout.expanded && chrome_visible && layout.settled {
            if let Some(route) = route {
                self.mount(
                    surface,
                    route,
                    rect(
                        BOARD_INSET,
                        board_y,
                        width - 2.0 * BOARD_INSET,
                        height - board_y - BOARD_INSET,
                    ),
                );
            } else {
                self.unmount();
            }
        } else if !layout.expanded || self.mounted.get() != Some(surface) {
            self.unmount();
        }

        self.scroll.setFrame(rect(
            BOARD_INSET + 5.0,
            board_y + 6.0,
            width - 2.0 * BOARD_INSET - 10.0,
            height - board_y - BOARD_INSET - 12.0,
        ));
        self.scroll.setHidden(!chrome_visible || custom);
        self.scroll.setAlphaValue(chrome_alpha);
        if !custom && chrome_visible && layout.reveal >= 1.0 && layout.settled {
            self.render_board();
        }
    }

    fn render_board(&self) {
        let width = self.scroll.contentSize().width;
        if self.rendered_board_width.get() == width {
            return;
        }
        self.rendered_board_width.set(width);
        let surface = self.surface.get();
        let (_, ink, _) = surface.palette();
        let outline = if matches!(surface, Surface::Runtime | Surface::Services) {
            0xffffff
        } else {
            0x000000
        };
        let board = self.board.borrow();
        let document = Canvas::new(self.root.mtm(), NSRect::ZERO, None);
        let inset = BOARD_SCROLL_INSET;
        let text_width = (width - inset * 2.0).max(0.0);
        // SAFETY: These are process-lifetime AppKit font weight constants.
        let (semibold, medium, regular) = unsafe {
            (
                NSFontWeightSemibold,
                NSFontWeightMedium,
                NSFontWeightRegular,
            )
        };
        label(
            &document,
            surface.title(),
            rect(inset, 7.0, text_width, 28.0),
            20.0,
            semibold,
            ink,
            NSTextAlignment::Left,
        );
        let mut y = 42.0;
        if !board.summary.is_empty() {
            label(
                &document,
                &board.summary,
                rect(inset, y, text_width, 20.0),
                12.0,
                regular,
                ink,
                NSTextAlignment::Left,
            );
            y += 27.0;
        }
        let mut cards = Vec::new();
        for section in &board.sections {
            if !section.title.is_empty() {
                label(
                    &document,
                    &section.title,
                    rect(inset, y, text_width, 18.0),
                    12.0,
                    semibold,
                    ink,
                    NSTextAlignment::Left,
                );
                y += 22.0;
            }
            for row in &section.rows {
                cards.push(rect(inset, y, text_width, 45.0));
                let status_width = if row.status.is_empty() {
                    0.0
                } else {
                    (text_width * 0.28).clamp(48.0, 130.0)
                };
                let row_text_width = text_width - status_width - 24.0;
                label(
                    &document,
                    &row.title,
                    rect(inset + 12.0, y + 6.0, row_text_width, 17.0),
                    12.0,
                    medium,
                    ink,
                    NSTextAlignment::Left,
                );
                label(
                    &document,
                    &row.detail,
                    rect(inset + 12.0, y + 24.0, row_text_width, 16.0),
                    11.0,
                    regular,
                    ink,
                    NSTextAlignment::Left,
                );
                if status_width > 0.0 {
                    label(
                        &document,
                        &row.status,
                        rect(
                            width - inset - status_width - 12.0,
                            y + 15.0,
                            status_width,
                            17.0,
                        ),
                        11.0,
                        medium,
                        ink,
                        NSTextAlignment::Right,
                    );
                }
                y += 50.0;
            }
            y += 8.0;
        }
        // Move the shared action to the current document before replacing the old document.
        self.show_pet.removeFromSuperview();
        if matches!(surface, Surface::Focus | Surface::Setup) {
            let title = if surface == Surface::Focus {
                ns_string!("Show companion")
            } else {
                ns_string!("Show Pet")
            };
            self.show_pet.setTitle(title);
            self.show_pet.tint(Some(&color(ink, 1.0)));
            self.show_pet.setAccessibilityLabel(Some(title));
            self.show_pet.setToolTip(Some(title));
            self.show_pet.setFrame(rect(inset, y, 134.0, 30.0));
            attach(&document, &self.show_pet);
            // SAFETY: All referenced controls are retained and share this window.
            unsafe {
                self.close.setNextKeyView(Some(&self.show_pet));
                self.show_pet.setNextKeyView(Some(&self.nav[0]));
            }
            y += 33.0;
        } else {
            // SAFETY: The close control and first tab are retained siblings.
            unsafe { self.close.setNextKeyView(Some(&self.nav[0])) };
        }
        document.setFrame(rect(0.0, 0.0, width, y + 8.0));
        document.paint(Box::new(move |_| {
            for frame in &cards {
                round_rect(*frame, 9.0, outline, 0.09);
            }
        }));
        self.scroll.setDocumentView(Some(&document));
    }
}

fn notch_curves(size: NSSize) -> (f64, f64) {
    (
        10.0_f64.min(size.height * 0.44).min(size.width / 4.0),
        20.0_f64.min(size.height * 0.53).min(size.width / 4.0),
    )
}

fn draw_notch(bounds: NSRect, camera: NSSize, reveal: f64) {
    let (w, h) = (bounds.size.width, bounds.size.height);
    let (shoulder, corner) = notch_curves(bounds.size);
    let path = NSBezierPath::bezierPath();
    let p = NSPoint::new;
    let inset = ((w - camera.width) / 2.0 * reveal).max(0.0);
    let ledge = camera.height * reveal;
    let neck = inset.min(shoulder);
    let curved_top = inset > shoulder * 3.0 && h > ledge + shoulder + corner;
    if curved_top {
        path.moveToPoint(p(inset, 0.0));
        path.lineToPoint(p(w - inset, 0.0));
        path.curveToPoint_controlPoint1_controlPoint2(
            p(w - inset + neck, ledge),
            p(w - inset, ledge),
            p(w - inset, ledge),
        );
        path.lineToPoint(p(w - shoulder * 2.0, ledge));
        path.curveToPoint_controlPoint1_controlPoint2(
            p(w - shoulder, ledge + shoulder),
            p(w - shoulder, ledge),
            p(w - shoulder, ledge + shoulder * 0.48),
        );
    } else {
        path.moveToPoint(p(0.0, 0.0));
        path.lineToPoint(p(w, 0.0));
        path.curveToPoint_controlPoint1_controlPoint2(
            p(w - shoulder, shoulder),
            p(w - shoulder, 0.0),
            p(w - shoulder, shoulder * 0.48),
        );
    }
    path.lineToPoint(p(w - shoulder, h - corner));
    path.curveToPoint_controlPoint1_controlPoint2(
        p(w - shoulder - corner, h),
        p(w - shoulder, h - corner * 0.42),
        p(w - shoulder - corner * 0.42, h),
    );
    path.lineToPoint(p(shoulder + corner, h));
    path.curveToPoint_controlPoint1_controlPoint2(
        p(shoulder, h - corner),
        p(shoulder + corner * 0.42, h),
        p(shoulder, h - corner * 0.42),
    );
    if curved_top {
        path.lineToPoint(p(shoulder, ledge + shoulder));
        path.curveToPoint_controlPoint1_controlPoint2(
            p(shoulder * 2.0, ledge),
            p(shoulder, ledge + shoulder * 0.48),
            p(shoulder, ledge),
        );
        path.lineToPoint(p(inset - neck, ledge));
        path.curveToPoint_controlPoint1_controlPoint2(
            p(inset, 0.0),
            p(inset, ledge),
            p(inset, ledge),
        );
    } else {
        path.lineToPoint(p(shoulder, shoulder));
        path.curveToPoint_controlPoint1_controlPoint2(
            p(0.0, 0.0),
            p(shoulder, shoulder * 0.48),
            p(shoulder, 0.0),
        );
    }
    path.closePath();
    color(0x000000, 1.0).setFill();
    path.fill();
}
