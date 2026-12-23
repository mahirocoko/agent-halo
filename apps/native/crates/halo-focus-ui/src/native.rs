use std::cell::Cell;
use std::rc::Rc;

use halo_design::{icons, paint, tokens};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, NSObject};
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityGroupRole, NSAccessibilityHeadingRole, NSBezelStyle, NSButton,
    NSButtonCell, NSCellImagePosition, NSControl, NSEvent, NSFont, NSFontWeightBold,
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
                    paint::draw_amber_dial_ruler(bounds, fraction, paint_spec.progress_rgb.get());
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
        let view = Self::alloc(mtm).set_ivars(Paint {
            style: SurfaceStyle::GlassCard,
            fill: None,
            border: None,
            radius: CARD_RADIUS,
            fraction: Cell::new(None),
            progress_rgb: Cell::new(accent),
        });
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn matte_well(mtm: MainThreadMarker, rgb: u32, radius: f64) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint {
            style: SurfaceStyle::Plain,
            fill: Some((rgb, 0.56)),
            border: Some((tokens::BORDER_RGB, tokens::BORDER_HAIRLINE_ALPHA)),
            radius,
            fraction: Cell::new(None),
            progress_rgb: Cell::new(tokens::INK_PRIMARY),
        });
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn dial_ruler(mtm: MainThreadMarker, accent: u32) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint {
            style: SurfaceStyle::DialRuler,
            fill: None,
            border: None,
            radius: 0.0,
            fraction: Cell::new(Some(0.0)),
            progress_rgb: Cell::new(accent),
        });
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn dot(mtm: MainThreadMarker, accent: u32) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint {
            style: SurfaceStyle::Dot,
            fill: None,
            border: None,
            radius: 3.5,
            fraction: Cell::new(Some(0.0)),
            progress_rgb: Cell::new(accent),
        });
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
        let view = Self::alloc(mtm).set_ivars(Paint {
            style: SurfaceStyle::Plain,
            fill: Some((fill_rgb, fill_alpha)),
            border: Some((border_rgb, border_alpha)),
            radius,
            fraction: Cell::new(None),
            progress_rgb: Cell::new(tokens::ACCENT_POMODORO),
        });
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    fn with_fill(mtm: MainThreadMarker, fill: Option<(u32, f64)>, radius: f64) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint {
            style: SurfaceStyle::Plain,
            fill,
            border: None,
            radius,
            fraction: Cell::new(None),
            progress_rgb: Cell::new(tokens::INK_PRIMARY),
        });
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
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
            let height = (frame.size.height - 2.0).clamp(0.0, 32.0);
            let bezel = rect(
                frame.origin.x,
                frame.origin.y + (frame.size.height - height) / 2.0,
                frame.size.width,
                height,
            );
            let radius = bezel.size.height / 2.0;
            if !self.isEnabled() {
                paint::draw_dark_pill(bezel, tokens::PILL_DARK_BG, 0.42);
                return;
            }
            match style {
                ButtonStyle::Primary(ButtonTone::Frosted) => {
                    paint::draw_primary_capsule(bezel, self.isHighlighted());
                }
                ButtonStyle::Primary(ButtonTone::Amber) => {
                    paint::draw_tinted_capsule(
                        bezel,
                        tokens::ACTION_AMBER_BG,
                        tokens::ACTION_AMBER_PRESSED,
                        self.isHighlighted(),
                    );
                }
                ButtonStyle::Primary(ButtonTone::Mint) => {
                    paint::draw_tinted_capsule(
                        bezel,
                        tokens::ACTION_MINT_BG,
                        tokens::ACTION_MINT_PRESSED,
                        self.isHighlighted(),
                    );
                }
                ButtonStyle::Secondary => {
                    let fill = if self.isHighlighted() {
                        tokens::PILL_DARK_PRESSED
                    } else {
                        tokens::PILL_DARK_BG
                    };
                    paint::draw_dark_pill(bezel, fill, 0.96);
                }
                ButtonStyle::Confirm => {
                    let fill = if self.isHighlighted() {
                        tokens::ACTION_DANGER_PRESSED
                    } else {
                        tokens::ACTION_DANGER_BG
                    };
                    round_rect(bezel, radius, fill, 0.94);
                    paint::stroke_rounded(bezel, radius, tokens::STATUS_DANGER, 0.58, 1.0);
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
}

fn button_style(view: &NSView) -> ButtonStyle {
    view.downcast_ref::<ActionButton>()
        .map_or(ButtonStyle::Secondary, |button| button.ivars().style.get())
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
    });
    // SAFETY: NSButton initializer and a selector implemented by the retained self-target.
    let button: Retained<ActionButton> = unsafe {
        let button: Retained<ActionButton> = msg_send![super(button), initWithFrame: NSRect::ZERO];
        button.setTarget(Some(&button));
        button.setAction(Some(sel!(invoke:)));
        button
    };
    // SAFETY: AppKit font weights are process-lifetime constants.
    button.setFont(Some(&NSFont::systemFontOfSize_weight(11.5, unsafe {
        NSFontWeightMedium
    })));
    button.setBezelStyle(NSBezelStyle::Push);
    button.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
    caption(&button, title, title);
    parent.addSubview(&button);
    Retained::into_super(button)
}

pub(crate) fn set_button_leading_symbol(button: &NSButton, symbol: &str, fallback: &str) {
    // SAFETY: AppKit font weights are process-lifetime constants.
    let weight = unsafe { NSFontWeightMedium };
    let image = icons::sf_symbol_image(symbol, 11.5, weight)
        .or_else(|| icons::sf_symbol_image(fallback, 11.5, weight));
    if let Some(image) = image {
        button.setImage(Some(&image));
        button.setImagePosition(NSCellImagePosition::ImageLeading);
        if objc2::available!(macos = 10.14) {
            button.setContentTintColor(Some(&color(tokens::INK_PRIMARY, 0.90)));
        }
    }
}

pub(crate) fn set_button_icon_mode(button: &NSButton, icon_only: bool) {
    let target = if icon_only {
        NSCellImagePosition::ImageOnly
    } else {
        NSCellImagePosition::ImageLeading
    };
    if button.imagePosition() != target {
        button.setImagePosition(target);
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
        let height = (frame.size.height - 14.0).max(0.0);
        let offset = scroll_y(&self.scroll);
        self.backdrop.setFrame(frame);
        self.scroll.setFrame(rect(CARD_INSET, 7.0, width, height));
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
