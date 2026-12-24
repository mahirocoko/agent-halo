use std::cell::{Cell, RefCell};
use std::rc::Rc;

use halo_design::{icons, paint, tokens};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityGroupRole, NSAccessibilityHeadingRole, NSBezelStyle, NSButton,
    NSButtonCell, NSCellImagePosition, NSControl, NSCursor, NSEvent, NSFont, NSFontWeightBold,
    NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName,
    NSImageView, NSLineBreakMode, NSResponder, NSScrollView, NSScrollerStyle, NSTextAlignment,
    NSTextField, NSView,
};
use objc2_foundation::{
    NSAttributedString, NSMutableAttributedString, NSPoint, NSRange, NSRect, NSString,
};

pub(crate) use halo_design::paint::{color, fill_rounded as round_rect, rect};

pub(crate) const INK: u32 = tokens::INK_PRIMARY;
pub(crate) const MUTED: u32 = tokens::INK_SECONDARY;
pub(crate) const DANGER: u32 = tokens::STATUS_DANGER;
pub(crate) const LAVENDER: u32 = tokens::ACCENT_POMODORO;
pub(crate) const MINT: u32 = tokens::ACCENT_STOPWATCH;
pub(crate) const SAND: u32 = tokens::ACCENT_MOVE;
pub(crate) const CARD_INSET: f64 = 16.0;
pub(crate) const ACCENT_INK: u32 = tokens::INK_INVERSE;
const DISABLED_BUTTON_INK: u32 = tokens::INK_MUTED;
const CARD_RADIUS: f64 = tokens::RADIUS_CARD;

pub(crate) type Callback = Rc<dyn Fn(crate::FocusIntent)>;
pub(crate) type ScrubCallback = Rc<dyn Fn(u16)>;

const TAPE_POINTS_PER_MINUTE: f64 = 10.0;

fn trigger_alignment_haptic() {
    // SAFETY: NSHapticFeedbackManager is a standard AppKit class on macOS 10.11+.
    // Pattern 1 = NSHapticFeedbackPatternAlignment, performanceTime 0 = Default.
    unsafe {
        if let Some(cls) = AnyClass::get(c"NSHapticFeedbackManager") {
            let performer: *mut AnyObject = msg_send![cls, defaultPerformer];
            if !performer.is_null() {
                let _: () = msg_send![
                    performer,
                    performFeedbackPattern: 1_isize,
                    performanceTime: 0_usize
                ];
            }
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SurfaceStyle {
    Plain,
    GlassCard,
    DialRuler,
    Dot,
}

pub(crate) struct Paint {
    style: SurfaceStyle,
    fill: Option<(u32, f64)>,
    border: Option<(u32, f64)>,
    radius: f64,
    fraction: Cell<Option<f64>>,
    progress_rgb: Cell<u32>,
    active_minutes: Cell<f64>,
    min_minutes: Cell<u16>,
    max_minutes: Cell<u16>,
    scrub_enabled: Cell<bool>,
    drag_start_x: Cell<Option<f64>>,
    drag_start_minutes: Cell<f64>,
    scroll_accum: Cell<f64>,
    last_haptic_minute: Cell<Option<u16>>,
    on_scrub_preview: RefCell<Option<ScrubCallback>>,
    on_scrub_commit: RefCell<Option<ScrubCallback>>,
}

impl Paint {
    fn base(
        style: SurfaceStyle,
        fill: Option<(u32, f64)>,
        border: Option<(u32, f64)>,
        radius: f64,
        fraction: Option<f64>,
        progress_rgb: u32,
    ) -> Self {
        Self {
            style,
            fill,
            border,
            radius,
            fraction: Cell::new(fraction),
            progress_rgb: Cell::new(progress_rgb),
            active_minutes: Cell::new(25.0),
            min_minutes: Cell::new(1),
            max_minutes: Cell::new(120),
            scrub_enabled: Cell::new(false),
            drag_start_x: Cell::new(None),
            drag_start_minutes: Cell::new(25.0),
            scroll_accum: Cell::new(0.0),
            last_haptic_minute: Cell::new(None),
            on_scrub_preview: RefCell::default(),
            on_scrub_commit: RefCell::default(),
        }
    }
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloFocusCanvas"]
    #[ivars = Paint]
    pub(crate) struct Canvas;

    impl Canvas {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            self.ivars().style == SurfaceStyle::DialRuler
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if self.ivars().style == SurfaceStyle::DialRuler && self.ivars().scrub_enabled.get() {
                let cursor = if objc2::available!(macos = 15.0) {
                    NSCursor::columnResizeCursor()
                } else {
                    #[allow(deprecated)]
                    NSCursor::resizeLeftRightCursor()
                };
                self.addCursorRect_cursor(self.bounds(), &cursor);
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let spec = self.ivars();
            if spec.style == SurfaceStyle::DialRuler && spec.scrub_enabled.get() {
                let minutes = spec.active_minutes.get();
                spec.drag_start_x.set(Some(event.locationInWindow().x));
                spec.drag_start_minutes.set(minutes);
                spec.last_haptic_minute
                    .set(Some(self.clamped_minute(minutes)));
            } else {
                // SAFETY: Forward unhandled mouse events to NSView.
                unsafe { msg_send![super(self), mouseDown: event] }
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let spec = self.ivars();
            if spec.style == SurfaceStyle::DialRuler
                && spec.scrub_enabled.get()
                && let Some(start_x) = spec.drag_start_x.get()
            {
                let dx = event.locationInWindow().x - start_x;
                let min = f64::from(spec.min_minutes.get());
                let max = f64::from(spec.max_minutes.get());
                // Natural ruler drag: drag left = higher minutes, drag right = lower minutes.
                let next = (spec.drag_start_minutes.get() - dx / TAPE_POINTS_PER_MINUTE)
                    .clamp(min, max);
                spec.active_minutes.set(next);
                self.setNeedsDisplay(true);
                let rounded = self.clamped_minute(next);
                if spec.last_haptic_minute.replace(Some(rounded)) != Some(rounded) {
                    trigger_alignment_haptic();
                    if let Some(callback) = spec.on_scrub_preview.borrow().clone() {
                        callback(rounded);
                    }
                }
            } else {
                // SAFETY: Forward unhandled mouse events to NSView.
                unsafe { msg_send![super(self), mouseDragged: event] }
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let spec = self.ivars();
            if spec.style == SurfaceStyle::DialRuler && spec.drag_start_x.take().is_some() {
                let rounded = self.clamped_minute(spec.active_minutes.get());
                spec.active_minutes.set(f64::from(rounded));
                spec.last_haptic_minute.set(None);
                self.setNeedsDisplay(true);
                if spec.scrub_enabled.get()
                    && let Some(callback) = spec.on_scrub_commit.borrow().clone()
                {
                    callback(rounded);
                }
            } else {
                // SAFETY: Forward unhandled mouse events to NSView.
                unsafe { msg_send![super(self), mouseUp: event] }
            }
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let spec = self.ivars();
            if spec.style == SurfaceStyle::DialRuler && spec.scrub_enabled.get() {
                let scale = if event.hasPreciseScrollingDeltas() {
                    1.0
                } else {
                    TAPE_POINTS_PER_MINUTE
                };
                let dx = event.scrollingDeltaX() * scale;
                let dy = event.scrollingDeltaY() * scale;
                let delta = if dx.abs() >= dy.abs() { -dx } else { dy };
                let mut accum = spec.scroll_accum.get() + delta;
                let steps = (accum / TAPE_POINTS_PER_MINUTE).trunc();
                if steps != 0.0 {
                    accum -= steps * TAPE_POINTS_PER_MINUTE;
                    let cur = self.clamped_minute(spec.active_minutes.get());
                    let min = i32::from(spec.min_minutes.get());
                    let max = i32::from(spec.max_minutes.get());
                    let next = (i32::from(cur) + steps as i32).clamp(min, max) as u16;
                    if next != cur {
                        spec.active_minutes.set(f64::from(next));
                        spec.last_haptic_minute.set(Some(next));
                        self.setNeedsDisplay(true);
                        trigger_alignment_haptic();
                        if let Some(callback) = spec.on_scrub_preview.borrow().clone() {
                            callback(next);
                        }
                    } else {
                        accum = 0.0;
                    }
                }
                spec.scroll_accum.set(accum);
                // Commit once on gesture end/cancel for trackpad swipes, or immediately for discrete wheel ticks.
                // SAFETY: `phase` and `momentumPhase` are standard `NSEvent` getters returning `NSUInteger`.
                let (phase, momentum): (usize, usize) =
                    unsafe { (msg_send![event, phase], msg_send![event, momentumPhase]) };
                let gesture_ended = ((phase | momentum) & (8 | 16)) != 0;
                let discrete_wheel = phase == 0 && momentum == 0 && steps != 0.0;
                if gesture_ended || discrete_wheel {
                    if gesture_ended {
                        spec.scroll_accum.set(0.0);
                    }
                    let rounded = self.clamped_minute(spec.active_minutes.get());
                    if spec.last_haptic_minute.take().is_some()
                        && let Some(callback) = spec.on_scrub_commit.borrow().clone()
                    {
                        callback(rounded);
                    }
                }
            } else {
                // SAFETY: Forward unhandled scroll events to NSView.
                unsafe { msg_send![super(self), scrollWheel: event] }
            }
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let paint_spec = self.ivars();
            match paint_spec.style {
                SurfaceStyle::GlassCard => {
                    paint::draw_glass_card(bounds, paint_spec.radius, tokens::CARD_BG, tokens::CARD_GLASS_ALPHA);
                    return;
                }
                SurfaceStyle::DialRuler => {
                    let fraction = paint_spec.fraction.get().unwrap_or(0.0);
                    paint::draw_time_tape_dial(
                        bounds,
                        paint_spec.active_minutes.get(),
                        f64::from(paint_spec.min_minutes.get()),
                        f64::from(paint_spec.max_minutes.get()),
                        fraction,
                        paint_spec.progress_rgb.get(),
                        true,
                    );
                    return;
                }
                SurfaceStyle::Dot => {
                    let radius = bounds.size.width.min(bounds.size.height) / 2.0;
                    if paint_spec.fraction.get().unwrap_or(0.0) > 0.5 {
                        // Subtle glowing outer halo + bright 7pt core dot.
                        round_rect(bounds, radius, paint_spec.progress_rgb.get(), 0.24);
                        let core = paint::inset(bounds, 1.0);
                        let core_r = core.size.width.min(core.size.height) / 2.0;
                        round_rect(core, core_r, paint_spec.progress_rgb.get(), 0.98);
                    } else {
                        let core = paint::inset(bounds, 1.0);
                        let core_r = core.size.width.min(core.size.height) / 2.0;
                        round_rect(core, core_r, tokens::BORDER_RGB, 0.16);
                    }
                    return;
                }
                SurfaceStyle::Plain => {}
            }
            if let Some((fill, opacity)) = paint_spec.fill {
                round_rect(bounds, paint_spec.radius, fill, opacity);
            }
            if let Some((border_rgb, border_alpha)) = paint_spec.border {
                paint::stroke_rounded(bounds, paint_spec.radius, border_rgb, border_alpha, 1.0);
            }
            if let Some(fraction) = paint_spec.fraction.get() {
                round_rect(bounds, paint_spec.radius, tokens::BORDER_RGB, 0.14);
                if fraction > 0.0 {
                    let fill = rect(0.0, 0.0, bounds.size.width * fraction, bounds.size.height);
                    round_rect(fill, paint_spec.radius, paint_spec.progress_rgb.get(), 0.96);
                }
            }
        }
    }
);

impl Canvas {
    pub(crate) fn new(mtm: MainThreadMarker, fill: Option<u32>, radius: f64) -> Retained<Self> {
        Self::with_fill(mtm, fill.map(|rgb| (rgb, 1.0)), radius)
    }

    pub(crate) fn card_surface(mtm: MainThreadMarker, accent: u32) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint::base(
            SurfaceStyle::GlassCard,
            None,
            None,
            CARD_RADIUS,
            None,
            accent,
        ));
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn matte_well(mtm: MainThreadMarker, rgb: u32, radius: f64) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint::base(
            SurfaceStyle::Plain,
            Some((rgb, 0.56)),
            Some((tokens::BORDER_RGB, tokens::BORDER_HAIRLINE_ALPHA)),
            radius,
            None,
            tokens::INK_PRIMARY,
        ));
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn dial_ruler(mtm: MainThreadMarker, accent: u32) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint::base(
            SurfaceStyle::DialRuler,
            None,
            None,
            0.0,
            Some(0.0),
            accent,
        ));
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn dot(mtm: MainThreadMarker, accent: u32) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint::base(
            SurfaceStyle::Dot,
            None,
            None,
            3.5,
            Some(0.0),
            accent,
        ));
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn callout(
        mtm: MainThreadMarker,
        fill_rgb: u32,
        fill_alpha: f64,
        border_rgb: u32,
        border_alpha: f64,
        radius: f64,
    ) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint::base(
            SurfaceStyle::Plain,
            Some((fill_rgb, fill_alpha)),
            Some((border_rgb, border_alpha)),
            radius,
            None,
            tokens::ACCENT_POMODORO,
        ));
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    fn with_fill(mtm: MainThreadMarker, fill: Option<(u32, f64)>, radius: f64) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint::base(
            SurfaceStyle::Plain,
            fill,
            None,
            radius,
            None,
            tokens::INK_PRIMARY,
        ));
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    fn clamped_minute(&self, value: f64) -> u16 {
        let spec = self.ivars();
        value.round().clamp(
            f64::from(spec.min_minutes.get()),
            f64::from(spec.max_minutes.get()),
        ) as u16
    }

    pub(crate) fn is_scrubbing(&self) -> bool {
        self.ivars().drag_start_x.get().is_some()
    }

    pub(crate) fn set_scrub_callbacks(&self, on_preview: ScrubCallback, on_commit: ScrubCallback) {
        self.ivars().on_scrub_preview.replace(Some(on_preview));
        self.ivars().on_scrub_commit.replace(Some(on_commit));
    }

    pub(crate) fn set_time_tape(
        &self,
        active_minutes: f64,
        min_minutes: u16,
        max_minutes: u16,
        scrub_enabled: bool,
    ) {
        let spec = self.ivars();
        let mut dirty = false;
        if spec.min_minutes.replace(min_minutes) != min_minutes {
            dirty = true;
        }
        if spec.max_minutes.replace(max_minutes) != max_minutes {
            dirty = true;
        }
        let scrub_changed = spec.scrub_enabled.replace(scrub_enabled) != scrub_enabled;
        if scrub_changed {
            if !scrub_enabled {
                spec.drag_start_x.set(None);
                spec.last_haptic_minute.set(None);
                spec.scroll_accum.set(0.0);
            }
            if let Some(window) = self.window() {
                window.invalidateCursorRectsForView(self);
            }
            dirty = true;
        }
        if !self.is_scrubbing() && (spec.active_minutes.get() - active_minutes).abs() > 0.001 {
            spec.active_minutes.set(active_minutes);
            dirty = true;
        }
        if dirty {
            self.setNeedsDisplay(true);
        }
    }

    pub(crate) fn set_fraction(&self, fraction: f64) {
        if self.ivars().fraction.replace(Some(fraction)) != Some(fraction) {
            self.setNeedsDisplay(true);
        }
    }

    pub(crate) fn set_accent(&self, accent: u32) {
        if self.ivars().progress_rgb.replace(accent) != accent {
            self.setNeedsDisplay(true);
        }
    }
}

pub(crate) fn heading_icon(parent: &NSView, symbol: &str, tint_rgb: u32) -> Retained<NSImageView> {
    // SAFETY: AppKit's font weights are process-lifetime constants.
    let weight = unsafe { NSFontWeightSemibold };
    icons::sf_symbol_view(parent, NSRect::ZERO, symbol, 13.5, weight, tint_rgb, 0.96)
        .unwrap_or_else(|| {
            let fallback =
                NSImageView::initWithFrame(NSImageView::alloc(parent.mtm()), NSRect::ZERO);
            fallback.setAccessibilityElement(false);
            parent.addSubview(&fallback);
            fallback
        })
}

pub(crate) fn row_symbol_icon(
    parent: &NSView,
    symbol: &str,
    fallback_symbol: &str,
) -> Retained<NSImageView> {
    // SAFETY: AppKit's font weights are process-lifetime constants.
    let weight = unsafe { NSFontWeightSemibold };
    icons::sf_symbol_view(
        parent,
        NSRect::ZERO,
        symbol,
        18.0,
        weight,
        tokens::INK_PRIMARY,
        0.92,
    )
    .or_else(|| {
        icons::sf_symbol_view(
            parent,
            NSRect::ZERO,
            fallback_symbol,
            18.0,
            weight,
            tokens::INK_PRIMARY,
            0.92,
        )
    })
    .unwrap_or_else(|| {
        let fallback = NSImageView::initWithFrame(NSImageView::alloc(parent.mtm()), NSRect::ZERO);
        fallback.setAccessibilityElement(false);
        parent.addSubview(&fallback);
        fallback
    })
}

pub(crate) fn separator(parent: &NSView) -> Retained<Canvas> {
    let line = Canvas::with_fill(
        parent.mtm(),
        Some((tokens::BORDER_RGB, tokens::DIVIDER_ALPHA)),
        0.0,
    );
    line.setAccessibilityElement(false);
    parent.addSubview(&line);
    line
}

define_class!(
    #[unsafe(super(NSButtonCell))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloFocusButtonCell"]
    struct FocusButtonCell;

    impl FocusButtonCell {
        #[unsafe(method(drawBezelWithFrame:inView:))]
        fn draw_bezel(&self, frame: NSRect, view: &NSView) {
            let style = button_style(view);
            let is_icon_only = view
                .downcast_ref::<ActionButton>()
                .is_some_and(|button| button.imagePosition() == NSCellImagePosition::ImageOnly);
            let height = if is_icon_only {
                (frame.size.height - 2.0)
                    .min(frame.size.width)
                    .clamp(0.0, 32.0)
            } else {
                (frame.size.height - 2.0).clamp(0.0, 32.0)
            };
            let bezel = if is_icon_only {
                rect(
                    frame.origin.x + (frame.size.width - height) / 2.0,
                    frame.origin.y + (frame.size.height - height) / 2.0,
                    height,
                    height,
                )
            } else {
                rect(
                    frame.origin.x,
                    frame.origin.y + (frame.size.height - height) / 2.0,
                    frame.size.width,
                    height,
                )
            };
            let radius = bezel.size.height / 2.0;
            if !self.isEnabled() {
                paint::draw_dark_pill(bezel, tokens::PILL_DARK_BG, 0.42);
                return;
            }
            let hovered = button_hovered(view) && !self.isHighlighted();
            match style {
                ButtonStyle::Primary(ButtonTone::Frosted) => {
                    paint::draw_primary_capsule(bezel, self.isHighlighted());
                    if hovered {
                        paint::fill_rounded(bezel, radius, tokens::BORDER_RGB, 0.10);
                    }
                }
                ButtonStyle::Primary(ButtonTone::Amber) => {
                    paint::draw_tinted_capsule(
                        bezel,
                        tokens::ACTION_AMBER_BG,
                        tokens::ACTION_AMBER_PRESSED,
                        self.isHighlighted(),
                    );
                    if hovered {
                        paint::fill_rounded(bezel, radius, tokens::BORDER_RGB, 0.10);
                    }
                }
                ButtonStyle::Primary(ButtonTone::Mint) => {
                    paint::draw_tinted_capsule(
                        bezel,
                        tokens::ACTION_MINT_BG,
                        tokens::ACTION_MINT_PRESSED,
                        self.isHighlighted(),
                    );
                    if hovered {
                        paint::fill_rounded(bezel, radius, tokens::BORDER_RGB, 0.10);
                    }
                }
                ButtonStyle::Secondary => {
                    let fill = if self.isHighlighted() {
                        tokens::PILL_DARK_PRESSED
                    } else {
                        tokens::PILL_DARK_BG
                    };
                    paint::draw_dark_pill(bezel, fill, 0.96);
                    if hovered {
                        paint::fill_rounded(bezel, radius, tokens::BORDER_RGB, 0.05);
                        paint::stroke_rounded(bezel, radius, tokens::BORDER_RGB, 0.16, 1.0);
                    }
                }
                ButtonStyle::Confirm => {
                    let fill = if self.isHighlighted() {
                        tokens::ACTION_DANGER_PRESSED
                    } else {
                        tokens::ACTION_DANGER_BG
                    };
                    round_rect(bezel, radius, fill, 0.94);
                    let border_alpha = if hovered { 0.82 } else { 0.58 };
                    paint::stroke_rounded(bezel, radius, tokens::STATUS_DANGER, border_alpha, 1.0);
                }
            }
        }

        #[unsafe(method(drawTitle:withFrame:inView:))]
        fn draw_title(&self, title: &NSAttributedString, frame: NSRect, view: &NSView) -> NSRect {
            let ink = match (self.isEnabled(), button_style(view)) {
                (false, _) => DISABLED_BUTTON_INK,
                (true, ButtonStyle::Primary(ButtonTone::Frosted)) => ACCENT_INK,
                (
                    true,
                    ButtonStyle::Primary(ButtonTone::Amber | ButtonTone::Mint)
                    | ButtonStyle::Secondary
                    | ButtonStyle::Confirm,
                ) => INK,
            };
            let title = NSMutableAttributedString::initWithAttributedString(
                NSMutableAttributedString::alloc(), title,
            );
            // SAFETY: The foreground attribute holds an NSColor and the range spans the title.
            unsafe {
                title.addAttribute_value_range(
                    NSForegroundColorAttributeName,
                    &color(ink, 1.0),
                    NSRange::new(0, title.length()),
                );
            }
            let title: &NSAttributedString = &title;
            // SAFETY: Keep AppKit's title placement and typography inside our custom bezel.
            unsafe { msg_send![super(self), drawTitle: title, withFrame: frame, inView: view] }
        }
    }
);

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ButtonTone {
    Frosted,
    Amber,
    Mint,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ButtonStyle {
    Secondary,
    Primary(ButtonTone),
    Confirm,
}

struct ButtonState {
    action: Box<dyn Fn()>,
    style: Cell<ButtonStyle>,
    hovered: Cell<bool>,
}

fn button_style(view: &NSView) -> ButtonStyle {
    view.downcast_ref::<ActionButton>()
        .map_or(ButtonStyle::Secondary, |button| button.ivars().style.get())
}

fn button_hovered(view: &NSView) -> bool {
    view.downcast_ref::<ActionButton>()
        .is_some_and(|button| button.ivars().hovered.get())
}

fn set_button_style(button: &NSButton, style: ButtonStyle) {
    let custom = button
        .downcast_ref::<ActionButton>()
        .expect("Focus action button");
    if custom.ivars().style.replace(style) != style {
        NSView::setNeedsDisplay(button, true);
    }
}

define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloFocusButton"]
    #[ivars = ButtonState]
    struct ActionButton;

    impl ActionButton {
        #[unsafe(method(cellClass))]
        fn cell_class() -> &'static AnyClass { FocusButtonCell::class() }

        #[unsafe(method(invoke:))]
        fn invoke(&self, _sender: Option<&objc2::runtime::AnyObject>) {
            if self.isEnabled() {
                (self.ivars().action)();
            }
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool { true }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool { self.isEnabled() }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hovered.set(true);
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            NSView::setNeedsDisplay(self, true);
        }
    }
);

pub(crate) fn button(
    parent: &NSView,
    id: &str,
    title: &str,
    action: impl Fn() + 'static,
) -> Retained<NSButton> {
    let button = ActionButton::alloc(parent.mtm()).set_ivars(ButtonState {
        action: Box::new(action),
        style: Cell::new(ButtonStyle::Secondary),
        hovered: Cell::new(false),
    });
    // SAFETY: NSButton initializer and a selector implemented by the retained self-target.
    let button: Retained<ActionButton> = unsafe {
        let button: Retained<ActionButton> = msg_send![super(button), initWithFrame: NSRect::ZERO];
        button.setTarget(Some(&button));
        button.setAction(Some(sel!(invoke:)));
        button
    };
    halo_design::motion::attach_hover_tracking(&button);
    let button: Retained<NSButton> = Retained::into_super(button);
    // SAFETY: AppKit font weights are process-lifetime constants.
    button.setFont(Some(&NSFont::systemFontOfSize_weight(11.5, unsafe {
        NSFontWeightMedium
    })));
    button.setBezelStyle(NSBezelStyle::Push);
    button.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
    caption(&button, title, title);
    parent.addSubview(&button);
    button
}

pub(crate) fn set_button_icon(button: &NSButton, symbol: &str, fallback: &str, size: f64) {
    // SAFETY: AppKit font weights are process-lifetime constants.
    let weight = unsafe { NSFontWeightMedium };
    let image = icons::sf_symbol_image(symbol, size, weight)
        .or_else(|| icons::sf_symbol_image(fallback, size, weight));
    if let Some(image) = image {
        button.setImage(Some(&image));
        button.setImagePosition(NSCellImagePosition::ImageOnly);
        if objc2::available!(macos = 10.14) {
            button.setContentTintColor(Some(&color(tokens::INK_PRIMARY, 0.90)));
        }
    }
}

pub(crate) fn set_button_leading_symbol(button: &NSButton, symbol: &str, fallback: &str) {
    // SAFETY: AppKit font weights are process-lifetime constants.
    let weight = unsafe { NSFontWeightMedium };
    let image = icons::sf_symbol_image(symbol, 11.5, weight)
        .or_else(|| icons::sf_symbol_image(fallback, 11.5, weight));
    if let Some(image) = image {
        button.setImage(Some(&image));
        button.setImagePosition(NSCellImagePosition::ImageLeading);
        button.setImageHugsTitle(true);
        if objc2::available!(macos = 10.14) {
            button.setContentTintColor(Some(&color(tokens::INK_PRIMARY, 0.90)));
        }
    }
}

pub(crate) fn set_button_tint(button: &NSButton, rgb: u32, alpha: f64) {
    if objc2::available!(macos = 10.14) {
        button.setContentTintColor(Some(&color(rgb, alpha)));
    }
}

pub(crate) fn caption(button: &NSButton, title: &str, accessibility: &str) {
    let title = NSString::from_str(title);
    if button.title() != title {
        button.setTitle(&title);
    }
    let accessibility = NSString::from_str(accessibility);
    if button.accessibilityLabel().as_deref() != Some(&accessibility) {
        button.setAccessibilityLabel(Some(&accessibility));
        button.setToolTip(Some(&accessibility));
    }
}

pub(crate) fn label(
    parent: &NSView,
    value: &str,
    size: f64,
    strong: bool,
    rgb: u32,
) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&NSString::from_str(value), parent.mtm());
    // SAFETY: AppKit font weights are process-lifetime constants.
    let weight = unsafe {
        if strong {
            NSFontWeightSemibold
        } else {
            NSFontWeightRegular
        }
    };
    field.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    field.setTextColor(Some(&color(rgb, 1.0)));
    field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    parent.addSubview(&field);
    field
}

pub(crate) fn clock(parent: &NSView, id: &str) -> Retained<NSTextField> {
    let field = label(parent, "", 34.0, true, INK);
    set_clock_font(&field, 34.0);
    field.setAlignment(NSTextAlignment::Center);
    field.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
    field
}

pub(crate) fn fit_clock_max(field: &NSTextField, width: f64, max_size: f64) {
    if width <= 0.0 || field.stringValue().length() == 0 {
        return;
    }
    let text = field.stringValue().to_string();
    let units: f64 = text
        .bytes()
        .map(|byte| if byte == b':' { 0.28 } else { 0.68 })
        .sum();
    let size = ((width - 6.0) / units).floor().clamp(11.0, max_size);
    if field.font().is_some_and(|font| font.pointSize() != size) {
        set_clock_font(field, size);
    }
}

fn set_clock_font(field: &NSTextField, size: f64) {
    // SAFETY: AppKit font weights are process-lifetime constants.
    field.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
        size,
        unsafe { NSFontWeightBold },
    )));
}

pub(crate) fn note(parent: &NSView) -> Retained<NSTextField> {
    let field = NSTextField::wrappingLabelWithString(&NSString::from_str(""), parent.mtm());
    field.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    field.setTextColor(Some(&color(MUTED, 1.0)));
    parent.addSubview(&field);
    field
}

pub(crate) fn place_note(field: &NSTextField, width: f64, y: f64) -> f64 {
    if field.isHidden() {
        return y;
    }
    let size = field.cell().map_or(16.0, |cell| {
        cell.cellSizeForBounds(rect(0.0, 0.0, width, 10_000.0))
            .height
    });
    field.setFrame(rect(0.0, y, width, size.max(16.0)));
    y + size.max(16.0)
}

pub(crate) fn value(field: &NSTextField, value: &str) {
    let value = NSString::from_str(value);
    if field.stringValue() != value {
        field.setStringValue(&value);
    }
}

pub(crate) fn aligned_label(parent: &NSView, size: f64, strong: bool) -> Retained<NSTextField> {
    let field = label(parent, "", size, strong, MUTED);
    field.setAlignment(NSTextAlignment::Right);
    field
}

pub(crate) fn accessibility_group(view: &NSView, title: &str) {
    // SAFETY: AppKit exports a process-lifetime standard group role.
    view.setAccessibilityRole(Some(unsafe { NSAccessibilityGroupRole }));
    view.setAccessibilityLabel(Some(&NSString::from_str(title)));
    view.setAccessibilityElement(true);
}

pub(crate) fn heading(parent: &NSView, title: &str) -> Retained<NSTextField> {
    let field = label(parent, title, 13.0, true, INK);
    // SAFETY: AppKit's font weight is a process-lifetime constant.
    field.setFont(Some(&NSFont::systemFontOfSize_weight(13.0, unsafe {
        NSFontWeightBold
    })));
    // SAFETY: AppKit exports a process-lifetime standard heading role.
    field.setAccessibilityRole(Some(unsafe { NSAccessibilityHeadingRole }));
    field
}

pub(crate) fn destructive(button: &NSButton, armed: bool) {
    set_button_style(
        button,
        if armed {
            ButtonStyle::Confirm
        } else {
            ButtonStyle::Secondary
        },
    );
}

pub(crate) fn primary(button: &NSButton) {
    primary_tinted(button, ButtonTone::Frosted);
}

pub(crate) fn primary_tinted(button: &NSButton, tone: ButtonTone) {
    set_button_style(button, ButtonStyle::Primary(tone));
    // SAFETY: AppKit's font weight is a process-lifetime constant.
    let weight = match tone {
        ButtonTone::Amber | ButtonTone::Mint => unsafe { NSFontWeightBold },
        ButtonTone::Frosted => unsafe { NSFontWeightSemibold },
    };
    button.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, weight)));
}

pub(crate) fn scroll(mtm: MainThreadMarker, document: &NSView) -> Retained<NSScrollView> {
    // SAFETY: NSScrollView's designated initializer.
    let scroll: Retained<FocusScroll> =
        unsafe { msg_send![FocusScroll::alloc(mtm), initWithFrame: NSRect::ZERO] };
    scroll.setDrawsBackground(false);
    scroll.setScrollerStyle(NSScrollerStyle::Overlay);
    scroll.setAutohidesScrollers(true);
    scroll.setLineScroll(26.0);
    scroll.setDocumentView(Some(document));
    Retained::into_super(scroll)
}

define_class!(
    #[unsafe(super(NSScrollView))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloFocusScrollView"]
    struct FocusScroll;

    impl FocusScroll {
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            // SAFETY: AppKit keeps the attached ancestor hierarchy alive on this thread.
            let container = unsafe { self.superview() };
            if !self.hasVerticalScroller()
                && let Some(outer) = container.and_then(|parent| parent.enclosingScrollView())
            {
                outer.scrollWheel(event);
            } else {
                // SAFETY: Forward the same main-thread event to NSScrollView's implementation.
                unsafe { msg_send![super(self), scrollWheel: event] }
            }
        }
    }
);

pub(crate) fn scroll_to(scroll: &NSScrollView, y: f64) {
    let clip = scroll.contentView();
    clip.scrollToPoint(NSPoint::new(0.0, y.max(0.0)));
    scroll.reflectScrolledClipView(&clip);
}

pub(crate) fn scroll_y(scroll: &NSScrollView) -> f64 {
    scroll.contentView().bounds().origin.y
}

pub(crate) struct Card {
    pub(crate) backdrop: Retained<Canvas>,
    pub(crate) body: Retained<Canvas>,
    pub(crate) scroll: Retained<NSScrollView>,
}

impl Card {
    pub(crate) fn new(mtm: MainThreadMarker, title: &str, accent: u32) -> Self {
        let backdrop = Canvas::card_surface(mtm, accent);
        let body = Canvas::new(mtm, None, 0.0);
        accessibility_group(&body, title);
        let scroll = scroll(mtm, &body);
        let id = NSString::from_str(&format!("focus-card-{}-scroll", title.to_ascii_lowercase()));
        scroll.setAccessibilityIdentifier(Some(&id));
        backdrop.addSubview(&scroll);
        Self {
            backdrop,
            body,
            scroll,
        }
    }

    pub(crate) fn arrange(&self, frame: NSRect, content_height: f64, scroll_inside: bool) {
        let width = (frame.size.width - 2.0 * CARD_INSET).max(0.0);
        let height = (frame.size.height - 28.0).max(0.0);
        let offset = scroll_y(&self.scroll);
        self.backdrop.setFrame(frame);
        self.scroll.setFrame(rect(CARD_INSET, 14.0, width, height));
        self.scroll.setHasVerticalScroller(scroll_inside);
        self.body
            .setFrame(rect(0.0, 0.0, width, content_height.max(height)));
        scroll_to(
            &self.scroll,
            if scroll_inside {
                offset.min((content_height - height).max(0.0))
            } else {
                0.0
            },
        );
    }
}
