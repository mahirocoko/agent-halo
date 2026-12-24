mod model;
mod pet;
pub mod shelf;
mod views;

pub use halo_design::motion;
pub use model::{
    Action, Ambient, Board, PetPurpose, Pointer, Row, Section, ShellFinish, Surface, Tone,
};
pub use pet::PetView;
pub use shelf::{DragEvent, ShelfView};
pub use views::ActionButton;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use block2::RcBlock;
use halo_design::{paint as dp, tokens};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, Bool};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, Message, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua,
    NSBezierPath, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold, NSGradient,
    NSGradientDrawingOptions, NSGraphicsContext, NSImage, NSImageScaling, NSImageView,
    NSLineBreakMode, NSScrollView, NSTextAlignment, NSTextField, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
};
use objc2_foundation::{NSArray, NSData, NSPoint, NSRect, NSSize, NSString, ns_string};
use views::{Canvas, attach, clear, color, label, rect, round_rect};

const APP_ICON_PNG: &[u8] = include_bytes!("../../../resources/app-icon.png");

const BOARD_SCROLL_INSET: f64 = 15.0;
const DOCK_HEIGHT: f64 = 36.0;
const DOCK_GAP: f64 = 10.0;
const DOCK_BAND: f64 = DOCK_HEIGHT + DOCK_GAP;
const DOCK_RADIUS: f64 = 18.0;
/// Subtle top air-gap and 4-corner radius for the Droppy Floating Dynamic Island (Dynamic Glass / unnotched).
const ISLAND_TOP_INSET: f64 = 6.0;
const ISLAND_RADIUS: f64 = 28.0;
const DOCK_PAD_X: f64 = 6.0;
const DOCK_DIVIDER_GAP: f64 = 6.0;
const DOCK_DIVIDER_W: f64 = 1.0;
const DOCK_DIVIDER_H: f64 = 14.0;
const DOCK_TOOL_GAP: f64 = 5.0;
const SETUP_DOCK_WIDTH: f64 = 158.0;
/// Minimum shell width at which the text pill dock appears (compact icon dock below 480pt).
const WIDE_DOCK_THRESHOLD: f64 = 480.0;
/// Widths for the 4 text segments in dock order: Usage, Focus, Runtime, Services.
const TAB_WIDTHS: [f64; 4] = [68.0, 62.0, 76.0, 78.0];
const COMPACT_TAB_WIDTH: f64 = 28.0;
const TAB_HEIGHT: f64 = 28.0;
const TOOL_DIAMETER: f64 = 28.0;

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
    /// Previous surface during a tab-morph transition so the active dock pill slides smoothly.
    pub from_surface: Option<Surface>,
    /// Eased `0.0..=1.0` progress for the sliding dock pill (`1.0` when settled).
    pub tab_progress: f64,
    /// Trigger a GPU-composited fade/lift when a newly mounted route settles.
    pub animate_mount: bool,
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

#[derive(Clone, Copy, PartialEq, Eq)]
struct MaskKey {
    w: u64,
    h: u64,
    cw: u64,
    ch: u64,
    reveal: u64,
    dock: Option<[u64; 4]>,
    dock_alpha: u64,
    finish: u8,
    floating_island: bool,
}

impl MaskKey {
    fn from(
        size: NSSize,
        camera: NSSize,
        reveal: f64,
        dock_rect: Option<NSRect>,
        dock_alpha: f64,
        finish: ShellFinish,
        floating_island: bool,
    ) -> Self {
        Self {
            w: size.width.to_bits(),
            h: size.height.to_bits(),
            cw: camera.width.to_bits(),
            ch: camera.height.to_bits(),
            reveal: reveal.to_bits(),
            dock: dock_rect.map(|r| {
                [
                    r.origin.x.to_bits(),
                    r.origin.y.to_bits(),
                    r.size.width.to_bits(),
                    r.size.height.to_bits(),
                ]
            }),
            dock_alpha: dock_alpha.to_bits(),
            finish: match finish {
                ShellFinish::DynamicGlass => 0,
                ShellFinish::OledBlack => 1,
            },
            floating_island,
        }
    }
}

pub struct ShellView {
    root: Retained<Canvas>,
    backdrop: Retained<NSVisualEffectView>,
    body_glass: Option<Retained<NSView>>,
    dock_glass: Option<Retained<NSView>>,
    chrome: Retained<Canvas>,
    mask_key: Cell<Option<MaskKey>>,
    finish: Cell<ShellFinish>,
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
    routes: RefCell<[Option<RouteView>; 6]>,
    mounted: Cell<Option<Surface>>,
    mounted_size: Cell<NSSize>,
    surface: Rc<Cell<Surface>>,
    board: RefCell<Board>,
    ambient: RefCell<Option<Ambient>>,
    file_tray_enabled: Cell<bool>,
    layout: Cell<Layout>,
    rendered_board_width: Cell<f64>,
}

impl ShellView {
    pub fn new(
        mtm: MainThreadMarker,
        action: Rc<dyn Fn(Action)>,
        pointer: Rc<dyn Fn(Pointer)>,
    ) -> Self {
        // SAFETY: AppKit's font weights and appearance names are process-lifetime constants.
        let (semibold, medium, regular) = unsafe {
            (
                NSFontWeightSemibold,
                NSFontWeightMedium,
                NSFontWeightRegular,
            )
        };
        let root = Canvas::new(mtm, NSRect::ZERO, Some(pointer));
        unsafe {
            root.setAppearance(NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua).as_deref());
        }

        // Legacy macOS 14-15 fallback vibrancy layer (hidden when macOS 26+ NSGlassEffectView is active).
        let backdrop =
            NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), NSRect::ZERO);
        backdrop.setMaterial(NSVisualEffectMaterial::HUDWindow);
        backdrop.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        backdrop.setState(NSVisualEffectState::Active);
        unsafe {
            backdrop
                .setAppearance(NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua).as_deref());
        }
        backdrop.setHidden(true);
        attach(&root, &backdrop);

        // True macOS 26+ Apple Liquid Glass views (NSGlassEffectViewStyleClear = 1) for authentic
        // behind-window corner refraction & lensing on the floating island and bottom pill dock.
        let body_glass = new_native_glass_view(ISLAND_RADIUS);
        if let Some(glass) = &body_glass {
            glass.setHidden(true);
            attach(&root, glass);
        }
        let dock_glass = new_native_glass_view(DOCK_RADIUS);
        if let Some(glass) = &dock_glass {
            glass.setHidden(true);
            attach(&root, glass);
        }

        // Dynamic Glass black-to-clear melt gradient / OLED surface and dock highlights over glass.
        let chrome = Canvas::overlay(mtm, NSRect::ZERO);
        attach(&root, &chrome);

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
            image.setSize(NSSize::new(19.0, 19.0));
            brand_icon.setImage(Some(&image));
        }
        brand_icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        brand_icon.setAccessibilityElement(false);
        attach(&root, &brand_icon);

        let brand = label(
            &root,
            "Agent Halo",
            NSRect::ZERO,
            13.5,
            semibold,
            tokens::INK_PRIMARY,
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
                button.set_hover_pill(true);
                button.setAccessibilityIdentifier(Some(&NSString::from_str(surface.title())));
                attach(&root, &button);
                button
            })
            .collect();
        let back_action = action.clone();
        let back = ActionButton::new(mtm, "Back", Some("chevron.left"), move || {
            back_action(Action::Back);
        });
        back.set_hover_pill(true);
        back.tint(Some(&color(tokens::INK_PRIMARY, 1.0)));
        back.setHidden(true);
        attach(&root, &back);
        let close_action = action.clone();
        let close = ActionButton::new(mtm, "Close panel", Some("xmark"), move || {
            close_action(Action::Close);
        });
        close.set_hover_pill(true);
        close.tint(Some(&color(tokens::INK_PRIMARY, 0.88)));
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
        let surface = Rc::new(Cell::new(Surface::Usage));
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
            backdrop,
            body_glass,
            dock_glass,
            chrome,
            mask_key: Cell::new(None),
            finish: Cell::new(ShellFinish::default()),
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
            file_tray_enabled: Cell::new(false),
            layout: Cell::new(Layout {
                size: NSSize::ZERO,
                camera: NSSize::ZERO,
                expanded: false,
                settled: true,
                reveal: 0.0,
                hardware_notch: false,
                from_surface: None,
                tab_progress: 1.0,
                animate_mount: false,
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

    fn mount(&self, surface: Surface, route: RouteView, frame: NSRect, animate_mount: bool) {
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
            if animate_mount {
                halo_design::motion::animate_layer_reveal(
                    &self.route_host,
                    -5.0,
                    halo_design::motion::DURATION_FADE_SECS,
                );
            }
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

    pub fn set_finish(&self, finish: ShellFinish) {
        if self.finish.replace(finish) != finish {
            self.mask_key.set(None);
            self.apply_layout(self.layout.get());
        }
    }

    pub fn refresh_power_appearance(&self) {
        self.mask_key.set(None);
        self.apply_layout(self.layout.get());
    }

    pub fn set_file_tray_enabled(&self, enabled: bool) {
        if self.file_tray_enabled.replace(enabled) != enabled {
            shelf::register_file_drag_types(&self.root, enabled);
            self.apply_layout(self.layout.get());
        }
    }

    pub fn on_drag(&self, handler: Option<Rc<dyn Fn(DragEvent)>>) {
        self.root.on_drag(handler);
    }

    pub fn apply_layout(&self, layout: Layout) {
        self.layout.set(layout);
        let size = layout.size;
        let surface = self.surface.get();
        let (background, _, _) = surface.palette();
        let route = self.routes.borrow()[surface.index()].clone();
        let custom = route.is_some();
        let setup = surface == Surface::Setup;
        let finish = effective_finish(self.finish.get());
        let width = size.width;
        let height = size.height;
        let drawing_expanded = layout.expanded || layout.reveal > 0.0;
        let floating_island = finish == ShellFinish::DynamicGlass || !layout.hardware_notch;
        let top_inset = if floating_island && drawing_expanded {
            ISLAND_TOP_INSET * layout.reveal.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dock_band = if drawing_expanded {
            DOCK_BAND * layout.reveal.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let body_h = (height - dock_band - top_inset)
            .max(layout.camera.height)
            .min(height - top_inset);
        let body_rect = rect(0.0, top_inset, width, body_h);
        let shoulder = notch_shoulder(body_rect.size, layout.reveal);
        let corner = notch_corner(body_rect.size);

        let chrome_visible = drawing_expanded && layout.reveal > 0.45 && height > 80.0;
        let chrome_alpha = ((layout.reveal - 0.45) / 0.55).clamp(0.0, 1.0);
        let wide_dock = width >= WIDE_DOCK_THRESHOLD;

        // Floating bottom pill dock emerges gently downward from the island into resting position.
        let dock_lift = (1.0 - chrome_alpha) * 6.0;
        let dock_base_y = (height - DOCK_HEIGHT).min(top_inset + body_h + DOCK_GAP);
        let dock_y = (dock_base_y - dock_lift).max(0.0);
        let tool_y = dock_y + (DOCK_HEIGHT - TOOL_DIAMETER) / 2.0;
        let tab_y = dock_y + (DOCK_HEIGHT - TAB_HEIGHT) / 2.0;
        let tray_enabled = self.file_tray_enabled.get();
        let (dock_rect, tab_frames, divider_x, tray_frame, gear_frame, back_frame, close_frame) =
            if setup {
                let dock_w = SETUP_DOCK_WIDTH.min((width - 16.0).max(96.0));
                let dock_x = (width - dock_w) / 2.0;
                let dock = rect(dock_x, dock_y, dock_w, DOCK_HEIGHT);
                let back = rect(dock_x + 5.0, tool_y, TOOL_DIAMETER, TOOL_DIAMETER);
                let close = rect(
                    dock_x + dock_w - 5.0 - TOOL_DIAMETER,
                    tool_y,
                    TOOL_DIAMETER,
                    TOOL_DIAMETER,
                );
                (
                    dock,
                    [NSRect::ZERO; 4],
                    None,
                    NSRect::ZERO,
                    NSRect::ZERO,
                    back,
                    close,
                )
            } else {
                let tab_widths = if wide_dock {
                    TAB_WIDTHS
                } else {
                    [COMPACT_TAB_WIDTH; 4]
                };
                let tabs_w: f64 = tab_widths.iter().sum();
                let divider_section_w = DOCK_DIVIDER_GAP * 2.0 + DOCK_DIVIDER_W;
                let tools_w = if tray_enabled {
                    TOOL_DIAMETER * 3.0 + DOCK_TOOL_GAP * 2.0
                } else {
                    TOOL_DIAMETER * 2.0 + DOCK_TOOL_GAP
                };
                let dock_w = DOCK_PAD_X * 2.0 + tabs_w + divider_section_w + tools_w;
                let dock_x = (width - dock_w) / 2.0;
                let dock = rect(dock_x, dock_y, dock_w, DOCK_HEIGHT);
                let mut cursor = dock_x + DOCK_PAD_X;
                let frames = tab_widths.map(|tab_w| {
                    let frame = rect(cursor, tab_y, tab_w, TAB_HEIGHT);
                    cursor += tab_w;
                    frame
                });
                let div_x = cursor + DOCK_DIVIDER_GAP;
                cursor += divider_section_w;
                let tray = if tray_enabled {
                    let f = rect(cursor, tool_y, TOOL_DIAMETER, TOOL_DIAMETER);
                    cursor += TOOL_DIAMETER + DOCK_TOOL_GAP;
                    f
                } else {
                    NSRect::ZERO
                };
                let gear = rect(cursor, tool_y, TOOL_DIAMETER, TOOL_DIAMETER);
                let close = rect(
                    cursor + TOOL_DIAMETER + DOCK_TOOL_GAP,
                    tool_y,
                    TOOL_DIAMETER,
                    TOOL_DIAMETER,
                );
                (dock, frames, Some(div_x), tray, gear, NSRect::ZERO, close)
            };
        let mask_dock =
            (chrome_visible && chrome_alpha > 0.001).then_some((dock_rect, chrome_alpha));

        self.root.setFrameSize(size);
        let full_bounds = rect(0.0, 0.0, width, height);
        self.backdrop.setFrame(full_bounds);
        self.chrome.setFrame(full_bounds);

        let want_glass = finish == ShellFinish::DynamicGlass
            && layout.reveal > 0.01
            && width > 2.0
            && height > 2.0;
        let using_native_glass = want_glass && self.body_glass.is_some();
        let use_legacy_vibrancy = want_glass && !using_native_glass;

        if let Some(glass) = &self.body_glass {
            glass.setHidden(!using_native_glass);
            if using_native_glass {
                glass.setFrame(body_rect);
                glass.setAlphaValue(layout.reveal.clamp(0.0, 1.0));
                let radius = if layout.reveal <= 0.05 {
                    (body_rect.size.height / 2.0).min(body_rect.size.width / 2.0)
                } else {
                    ISLAND_RADIUS
                        .min(body_rect.size.height * 0.48)
                        .min(body_rect.size.width * 0.25)
                };
                set_glass_corner_radius(glass, radius);
            }
        }
        if let Some(glass) = &self.dock_glass {
            let show_dock_glass = using_native_glass && chrome_visible && chrome_alpha > 0.001;
            glass.setHidden(!show_dock_glass);
            if show_dock_glass {
                glass.setFrame(dock_rect);
                glass.setAlphaValue(chrome_alpha);
                set_glass_corner_radius(glass, DOCK_RADIUS);
            }
        }

        self.backdrop.setHidden(!use_legacy_vibrancy);
        if use_legacy_vibrancy {
            self.backdrop.setAlphaValue(layout.reveal.clamp(0.0, 1.0));
            let key = MaskKey::from(
                size,
                layout.camera,
                layout.reveal,
                mask_dock.map(|(rect, _)| rect),
                mask_dock.map_or(0.0, |(_, alpha)| alpha),
                finish,
                floating_island,
            );
            if self.mask_key.get() != Some(key) {
                self.mask_key.set(Some(key));
                self.backdrop.setMaskImage(Some(&notch_mask_image(
                    size,
                    layout.camera,
                    layout.reveal,
                    floating_island,
                    mask_dock,
                )));
            }
        }

        let ambient = self.ambient.borrow();
        let tone = ambient.as_ref().map(|ambient| ambient.tone.light_signal());

        // Root paints transparent clear + smooth cross-fade of pitch-black collapsed silhouette
        // underneath vibrancy so expand/collapse transitions never flash transparent.
        self.root.paint(Box::new(move |bounds| {
            clear(bounds);
            let solid_alpha = (1.0 - layout.reveal).clamp(0.0, 1.0);
            if solid_alpha > 0.001 {
                let path = shell_body_path(body_rect, layout.reveal, floating_island);
                color(tokens::SHELL_COLLAPSED_BG, solid_alpha).setFill();
                path.fill();
            }
        }));

        let content_x = if floating_island {
            16.0
        } else {
            shoulder + 6.0
        };
        let content_y = top_inset
            + if layout.hardware_notch && surface != Surface::Usage {
                (layout.camera.height + 6.0 - top_inset).max(16.0)
            } else {
                14.0
            };
        let content_w = (width - 2.0 * content_x).max(0.0);
        let content_h = (top_inset + body_h - content_y - 14.0).max(0.0);
        let content_frame = rect(content_x, content_y, content_w, content_h);

        // Chrome overlay paints either the Droppy Floating Dynamic Island (all 4 corners rounded,
        // pitch-black top melting smoothly to 0.0 clear Liquid Glass below) or OLED Black notch,
        // plus the floating bottom pill dock highlights.
        let active_tab_frame = (!setup)
            .then(|| {
                let target = tab_frames.get(surface.index()).copied();
                if layout.tab_progress < 1.0
                    && let Some(from_s) = layout.from_surface
                    && from_s != surface
                    && from_s.index() < 4
                    && surface.index() < 4
                    && let (Some(src), Some(dst)) =
                        (tab_frames.get(from_s.index()).copied(), target)
                {
                    let t = layout.tab_progress.clamp(0.0, 1.0);
                    return Some(rect(
                        halo_design::motion::lerp(src.origin.x, dst.origin.x, t),
                        halo_design::motion::lerp(src.origin.y, dst.origin.y, t),
                        halo_design::motion::lerp(src.size.width, dst.size.width, t),
                        halo_design::motion::lerp(src.size.height, dst.size.height, t),
                    ));
                }
                target
            })
            .flatten();
        let paint_expanded = layout.reveal > 0.01 && width > 2.0 && height > 2.0;
        self.chrome.paint(Box::new(move |_bounds| {
            if paint_expanded {
                let body_path = shell_body_path(body_rect, layout.reveal, floating_island);
                let lower_rim = island_lower_rim_path(body_rect, layout.reveal, floating_island);
                match finish {
                    ShellFinish::DynamicGlass => {
                        NSGraphicsContext::saveGraphicsState_class();
                        body_path.addClip();
                        let c_top = color(
                            tokens::SHELL_TOP_BG,
                            tokens::SHELL_GLASS_TOP_ALPHA * layout.reveal,
                        );
                        let c_mid = color(
                            tokens::SHELL_TOP_BG,
                            tokens::SHELL_GLASS_MID_ALPHA * layout.reveal,
                        );
                        let c_bot = color(
                            tokens::SHELL_BG,
                            if using_native_glass {
                                tokens::SHELL_GLASS_ALPHA * layout.reveal
                            } else {
                                0.34 * layout.reveal
                            },
                        );
                        let colors = NSArray::from_slice(&[&*c_top, &*c_top, &*c_mid, &*c_bot]);
                        if let Some(gradient) =
                            NSGradient::initWithColors(NSGradient::alloc(), &colors)
                        {
                            gradient.drawFromPoint_toPoint_options(
                                NSPoint::new(body_rect.origin.x, body_rect.origin.y),
                                NSPoint::new(
                                    body_rect.origin.x,
                                    body_rect.origin.y + body_rect.size.height,
                                ),
                                NSGradientDrawingOptions::empty(),
                            );
                        } else {
                            c_top.setFill();
                            body_path.fill();
                        }
                        if !using_native_glass {
                            // Legacy vibrancy fallback draws a manual glass rim; native
                            // NSGlassEffectView renders Apple's real specular refractive rim.
                            let rim_alpha = 0.14 * layout.reveal;
                            body_path.setLineWidth(2.0);
                            color(tokens::BORDER_RGB, rim_alpha * 0.45).setStroke();
                            body_path.stroke();
                            lower_rim.setLineWidth(2.0);
                            color(tokens::BORDER_RGB, rim_alpha).setStroke();
                            lower_rim.stroke();
                        }
                        NSGraphicsContext::restoreGraphicsState_class();
                    }
                    ShellFinish::OledBlack => {
                        color(tokens::SHELL_OLED_BG, layout.reveal.clamp(0.0, 1.0)).setFill();
                        body_path.fill();
                        NSGraphicsContext::saveGraphicsState_class();
                        body_path.addClip();
                        lower_rim.setLineWidth(2.0);
                        color(tokens::BORDER_RGB, 0.06 * layout.reveal).setStroke();
                        lower_rim.stroke();
                        NSGraphicsContext::restoreGraphicsState_class();
                    }
                }
            }
            if !chrome_visible {
                if let Some(tone) = tone {
                    let dot_x = width / 2.0 - layout.camera.width / 2.0 - 8.0;
                    if dot_x > 4.0 {
                        round_rect(rect(dot_x, height / 2.0 - 2.5, 5.0, 5.0), 2.5, tone, 1.0);
                    }
                }
                return;
            }
            if !custom {
                dp::draw_glass_card(
                    content_frame,
                    tokens::RADIUS_CARD,
                    background,
                    tokens::CARD_GLASS_ALPHA * chrome_alpha,
                );
            }
            // Floating bottom pill dock capsule.
            match finish {
                ShellFinish::DynamicGlass => {
                    let dock_fill_alpha = if using_native_glass {
                        tokens::DOCK_GLASS_ALPHA
                    } else {
                        0.56
                    };
                    dp::fill_rounded(
                        dock_rect,
                        DOCK_RADIUS,
                        tokens::DOCK_GLASS_BG,
                        dock_fill_alpha * chrome_alpha,
                    );
                    if !using_native_glass {
                        dp::stroke_rounded(
                            dock_rect,
                            DOCK_RADIUS,
                            tokens::BORDER_RGB,
                            0.20 * chrome_alpha,
                            1.0,
                        );
                    }
                }
                ShellFinish::OledBlack => {
                    dp::fill_rounded(
                        dock_rect,
                        DOCK_RADIUS,
                        tokens::DOCK_OLED_BG,
                        tokens::DOCK_OLED_ALPHA * chrome_alpha,
                    );
                    dp::stroke_rounded(
                        dock_rect,
                        DOCK_RADIUS,
                        tokens::BORDER_RGB,
                        0.10 * chrome_alpha,
                        1.0,
                    );
                }
            }
            if !setup {
                if let Some(active) = active_tab_frame {
                    dp::draw_glass_capsule(active, 0.18 * chrome_alpha, 0.14 * chrome_alpha);
                }
                if let Some(div_x) = divider_x {
                    dp::fill_rounded(
                        rect(
                            div_x,
                            dock_y + (DOCK_HEIGHT - DOCK_DIVIDER_H) / 2.0,
                            DOCK_DIVIDER_W,
                            DOCK_DIVIDER_H,
                        ),
                        0.5,
                        tokens::BORDER_RGB,
                        0.16 * chrome_alpha,
                    );
                }
                if tray_enabled {
                    let tray_alpha = if surface == Surface::Tray { 0.22 } else { 0.10 };
                    dp::draw_glass_capsule(
                        tray_frame,
                        tray_alpha * chrome_alpha,
                        0.12 * chrome_alpha,
                    );
                }
                dp::draw_glass_capsule(gear_frame, 0.10 * chrome_alpha, 0.12 * chrome_alpha);
            } else {
                dp::draw_glass_capsule(back_frame, 0.10 * chrome_alpha, 0.12 * chrome_alpha);
            }
            dp::draw_glass_capsule(close_frame, 0.10 * chrome_alpha, 0.12 * chrome_alpha);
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

        // Hide brand header in normal tabs; show "Setup" centered only inside the Setup dock pill.
        self.brand_icon.setHidden(true);
        self.brand.setHidden(!chrome_visible || !setup);
        self.brand.setAlphaValue(chrome_alpha);
        self.brand.setStringValue(ns_string!("Setup"));
        self.brand.setAlignment(NSTextAlignment::Center);
        let setup_label_x = back_frame.origin.x + back_frame.size.width + 4.0;
        let setup_label_w = (close_frame.origin.x - 4.0 - setup_label_x).max(0.0);
        self.brand
            .setFrame(rect(setup_label_x, dock_y + 8.0, setup_label_w, 18.0));

        self.back.setHidden(!chrome_visible || !setup);
        self.back.setAlphaValue(chrome_alpha);
        self.back.setFrame(back_frame);

        // 4 primary tabs inside the floating bottom pill dock.
        for (index, button) in self.nav.iter().take(4).enumerate() {
            button.setFrame(tab_frames[index]);
            button.setHidden(!chrome_visible || setup);
            button.setAlphaValue(chrome_alpha);
            let selected = Surface::ALL[index] == surface;
            button.setAccessibilitySelected(selected);
            let ink = if selected {
                tokens::INK_PRIMARY
            } else {
                tokens::INK_SECONDARY
            };
            button.set_tab_presentation(wide_dock, selected, ink);
        }

        // Settings gear circular button inside the floating dock (index 4 = Surface::Setup).
        if let Some(gear) = self.nav.get(4) {
            gear.setFrame(gear_frame);
            gear.setHidden(!chrome_visible || setup);
            gear.setAlphaValue(chrome_alpha);
            gear.setAccessibilitySelected(setup);
            gear.tint(Some(&color(tokens::INK_PRIMARY, 0.88)));
        }

        // Opt-in File Tray circular button inside the floating dock (index 5 = Surface::Tray).
        if let Some(tray_btn) = self.nav.get(5) {
            tray_btn.setFrame(tray_frame);
            tray_btn.setHidden(!chrome_visible || setup || !tray_enabled);
            tray_btn.setAlphaValue(chrome_alpha);
            let selected = surface == Surface::Tray;
            tray_btn.setAccessibilitySelected(selected);
            tray_btn.tint(Some(&color(
                if selected {
                    tokens::ACCENT_CODEX
                } else {
                    tokens::INK_PRIMARY
                },
                0.92,
            )));
        }

        self.close.setFrame(close_frame);
        self.close.setHidden(!chrome_visible);
        self.close.setAlphaValue(chrome_alpha);

        if layout.expanded && chrome_visible && layout.settled {
            if let Some(route) = route {
                self.mount(surface, route, content_frame, layout.animate_mount);
            } else {
                self.unmount();
            }
        } else if !layout.expanded || self.mounted.get() != Some(surface) {
            self.unmount();
        }

        self.scroll.setFrame(rect(
            content_x + 5.0,
            content_y + 6.0,
            (content_w - 10.0).max(0.0),
            (content_h - 12.0).max(0.0),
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
        let outline = tokens::BORDER_RGB;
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
                round_rect(*frame, 10.0, outline, 0.08);
            }
        }));
        self.scroll.setDocumentView(Some(&document));
    }
}

fn notch_shoulder(size: NSSize, reveal: f64) -> f64 {
    let target = 9.0 + (16.0 - 9.0) * reveal.clamp(0.0, 1.0);
    target.min(size.height * 0.40).min(size.width / 5.0)
}

fn notch_corner(size: NSSize) -> f64 {
    tokens::RADIUS_SHELL
        .min(size.height * 0.48)
        .min(size.width / 4.0)
}

/// Floating 4-rounded-corner Dynamic Island (Droppy Dynamic Glass / unnotched displays)
/// or seamless concave top-fillet notch (OLED Black on notched MacBooks).
fn shell_body_path(
    body_rect: NSRect,
    reveal: f64,
    floating_island: bool,
) -> Retained<NSBezierPath> {
    if floating_island {
        let radius = if reveal <= 0.05 {
            (body_rect.size.height / 2.0).min(body_rect.size.width / 2.0)
        } else {
            ISLAND_RADIUS
                .min(body_rect.size.height * 0.48)
                .min(body_rect.size.width * 0.25)
        };
        dp::rounded_path(body_rect, radius)
    } else {
        notch_body_path(body_rect, reveal)
    }
}

/// True concave top-fillet notch silhouette flush to the top screen edge (OLED Black on notched MacBooks).
fn notch_body_path(body_rect: NSRect, reveal: f64) -> Retained<NSBezierPath> {
    let ox = body_rect.origin.x;
    let oy = body_rect.origin.y;
    let w = body_rect.size.width;
    let h = body_rect.size.height;
    let shoulder = notch_shoulder(body_rect.size, reveal);
    let corner = notch_corner(body_rect.size);
    let path = NSBezierPath::bezierPath();
    let p = |x: f64, y: f64| NSPoint::new(ox + x, oy + y);
    path.moveToPoint(p(0.0, 0.0));
    path.lineToPoint(p(w, 0.0));
    path.curveToPoint_controlPoint1_controlPoint2(
        p(w - shoulder, shoulder),
        p(w - shoulder * 0.55, 0.0),
        p(w - shoulder, shoulder * 0.45),
    );
    path.lineToPoint(p(w - shoulder, h - corner));
    path.curveToPoint_controlPoint1_controlPoint2(
        p(w - shoulder - corner, h),
        p(w - shoulder, h - corner * 0.45),
        p(w - shoulder - corner * 0.45, h),
    );
    path.lineToPoint(p(shoulder + corner, h));
    path.curveToPoint_controlPoint1_controlPoint2(
        p(shoulder, h - corner),
        p(shoulder + corner * 0.45, h),
        p(shoulder, h - corner * 0.45),
    );
    path.lineToPoint(p(shoulder, shoulder));
    path.curveToPoint_controlPoint1_controlPoint2(
        p(0.0, 0.0),
        p(shoulder, shoulder * 0.45),
        p(shoulder * 0.55, 0.0),
    );
    path.closePath();
    path
}

/// Open lower-U specular rim path (lower sides + bottom corners only).
fn island_lower_rim_path(
    body_rect: NSRect,
    reveal: f64,
    floating_island: bool,
) -> Retained<NSBezierPath> {
    let ox = body_rect.origin.x;
    let oy = body_rect.origin.y;
    let w = body_rect.size.width;
    let h = body_rect.size.height;
    let shoulder = if floating_island {
        0.0
    } else {
        notch_shoulder(body_rect.size, reveal)
    };
    let corner = if floating_island {
        ISLAND_RADIUS.min(h * 0.48).min(w * 0.25)
    } else {
        notch_corner(body_rect.size)
    };
    let rim_start_y = (h * 0.44).max(shoulder + 10.0).min((h - corner).max(0.0));
    let path = NSBezierPath::bezierPath();
    let p = |x: f64, y: f64| NSPoint::new(ox + x, oy + y);
    path.moveToPoint(p(w - shoulder, rim_start_y));
    path.lineToPoint(p(w - shoulder, h - corner));
    path.curveToPoint_controlPoint1_controlPoint2(
        p(w - shoulder - corner, h),
        p(w - shoulder, h - corner * 0.45),
        p(w - shoulder - corner * 0.45, h),
    );
    path.lineToPoint(p(shoulder + corner, h));
    path.curveToPoint_controlPoint1_controlPoint2(
        p(shoulder, h - corner),
        p(shoulder + corner * 0.45, h),
        p(shoulder, h - corner * 0.45),
    );
    path.lineToPoint(p(shoulder, rim_start_y));
    path
}

fn notch_mask_image(
    size: NSSize,
    camera: NSSize,
    reveal: f64,
    floating_island: bool,
    dock_rect: Option<(NSRect, f64)>,
) -> Retained<NSImage> {
    let handler = RcBlock::new(move |dst: NSRect| {
        let dock_band = DOCK_BAND * reveal.clamp(0.0, 1.0);
        let top_inset = if floating_island {
            ISLAND_TOP_INSET * reveal.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let body_h = (dst.size.height - dock_band - top_inset)
            .max(camera.height)
            .min(dst.size.height - top_inset);
        let body_path = shell_body_path(
            rect(0.0, top_inset, dst.size.width, body_h),
            reveal,
            floating_island,
        );
        color(0x000000, 1.0).setFill();
        body_path.fill();
        if let Some((dock, dock_alpha)) = dock_rect {
            color(0x000000, dock_alpha.clamp(0.0, 1.0)).setFill();
            dp::rounded_path(dock, DOCK_RADIUS).fill();
        }
        Bool::YES
    });
    // SAFETY: `imageWithSize:flipped:drawingHandler:` executes the block synchronously on draw.
    NSImage::imageWithSize_flipped_drawingHandler(size, true, &handler)
}

/// Instantiate macOS 26+ public `NSGlassEffectView` (`NSGlassEffectViewStyleClear = 1`) for authentic
/// Liquid Glass behind-window refraction & lensing, returning `None` on older macOS releases.
fn new_native_glass_view(corner_radius: f64) -> Option<Retained<NSView>> {
    let cls = AnyClass::get(c"NSGlassEffectView")?;
    // SAFETY: `NSGlassEffectView` is a public `NSView` subclass on macOS 26+ with designated
    // `initWithFrame:`, `setStyle:` (`NSGlassEffectViewStyle`: 0 = Regular, 1 = Clear),
    // `setCornerRadius:` (`CGFloat`), and `setTintColor:` (`NSColor?`).
    unsafe {
        let alloc: *mut objc2::runtime::AnyObject = msg_send![cls, alloc];
        let raw: *mut NSView = msg_send![alloc, initWithFrame: NSRect::ZERO];
        let view = Retained::from_raw(raw)?;
        view.setAppearance(NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua).as_deref());
        let clear_style: isize = 1;
        let _: () = msg_send![&*view, setStyle: clear_style];
        let _: () = msg_send![&*view, setCornerRadius: corner_radius];
        let none_color: Option<&objc2_app_kit::NSColor> = None;
        let _: () = msg_send![&*view, setTintColor: none_color];
        Some(view)
    }
}

fn set_glass_corner_radius(view: &NSView, corner_radius: f64) {
    // SAFETY: Caller only passes a live `NSGlassEffectView` instance created by `new_native_glass_view`.
    unsafe {
        let _: () = msg_send![view, setCornerRadius: corner_radius];
    }
}

fn effective_finish(requested: ShellFinish) -> ShellFinish {
    if requested == ShellFinish::OledBlack {
        return ShellFinish::OledBlack;
    }
    if should_force_oled_for_power_or_accessibility() {
        ShellFinish::OledBlack
    } else {
        requested
    }
}

fn should_force_oled_for_power_or_accessibility() -> bool {
    // SAFETY: `NSProcessInfo.processInfo.isLowPowerModeEnabled` (macOS 12+) and
    // `NSWorkspace.sharedWorkspace.accessibilityDisplayShouldReduceTransparency` (macOS 10.10+)
    // are read-only main-thread Objective-C boolean getters with no side effects.
    unsafe {
        let low_power = AnyClass::get(c"NSProcessInfo").is_some_and(|cls| {
            let info: *mut objc2::runtime::AnyObject = msg_send![cls, processInfo];
            if info.is_null() {
                false
            } else {
                let enabled: Bool = msg_send![info, isLowPowerModeEnabled];
                enabled.as_bool()
            }
        });
        if low_power {
            return true;
        }
        AnyClass::get(c"NSWorkspace").is_some_and(|cls| {
            let ws: *mut objc2::runtime::AnyObject = msg_send![cls, sharedWorkspace];
            if ws.is_null() {
                false
            } else {
                let enabled: Bool = msg_send![ws, accessibilityDisplayShouldReduceTransparency];
                enabled.as_bool()
            }
        })
    }
}
