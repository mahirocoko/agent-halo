use std::cell::Cell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, NSObject};
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityGroupRole, NSAccessibilityHeadingRole, NSBezelStyle,
    NSBezierPath, NSButton, NSButtonCell, NSColor, NSControl, NSEvent, NSFont, NSFontWeightMedium,
    NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName, NSImage,
    NSImageScaling, NSImageSymbolConfiguration, NSImageView, NSLineBreakMode, NSResponder,
    NSScrollView, NSScrollerStyle, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{
    NSAttributedString, NSMutableAttributedString, NSPoint, NSRange, NSRect, NSSize, NSString,
};

pub(crate) const INK: u32 = 0x17161b;
pub(crate) const MUTED: u32 = 0x35313b;
pub(crate) const DANGER: u32 = 0x631b28;
pub(crate) const LAVENDER: u32 = 0xb59ae0;
pub(crate) const MINT: u32 = 0x98bca2;
pub(crate) const SAND: u32 = 0xd3bf85;
pub(crate) const CARD_INSET: f64 = 10.0;
pub(crate) const ACCENT: u32 = 0x111111;
pub(crate) const ACCENT_INK: u32 = 0xffffff;
const BUTTON_INK: u32 = 0x090910;
const DISABLED_BUTTON_INK: u32 = 0x433d4a;
const CARD_RADIUS: f64 = 16.0;

pub(crate) type Callback = Rc<dyn Fn(crate::FocusIntent)>;

pub(crate) struct Paint {
    fill: Option<(u32, f64)>,
    radius: f64,
    fraction: Cell<Option<f64>>,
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
            let paint = self.ivars();
            if let Some((fill, opacity)) = paint.fill {
                round_rect(bounds, paint.radius, fill, opacity);
            }
            if let Some(fraction) = paint.fraction.get() {
                round_rect(bounds, paint.radius, INK, 0.15);
                if fraction > 0.0 {
                    let fill = rect(0.0, 0.0, bounds.size.width * fraction, bounds.size.height);
                    round_rect(fill, paint.radius, INK, 0.88);
                }
            }
        }
    }
);

impl Canvas {
    pub(crate) fn new(mtm: MainThreadMarker, fill: Option<u32>, radius: f64) -> Retained<Self> {
        Self::with_fill(mtm, fill.map(|rgb| (rgb, 1.0)), radius)
    }

    fn with_fill(mtm: MainThreadMarker, fill: Option<(u32, f64)>, radius: f64) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Paint {
            fill,
            radius,
            fraction: Cell::new(None),
        });
        // SAFETY: This is the designated NSView initializer.
        unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn set_fraction(&self, fraction: f64) {
        if self.ivars().fraction.replace(Some(fraction)) != Some(fraction) {
            self.setNeedsDisplay(true);
        }
    }
}

pub(crate) fn heading_icon(parent: &NSView, symbol: &str) -> Retained<NSImageView> {
    let view = NSImageView::initWithFrame(NSImageView::alloc(parent.mtm()), NSRect::ZERO);
    if objc2::available!(macos = 11.0)
        && let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(symbol),
            None,
        )
    {
        image.setTemplate(true);
        view.setImage(Some(&image));
        // SAFETY: AppKit's font weights are process-lifetime constants.
        let weight = unsafe { NSFontWeightSemibold };
        view.setSymbolConfiguration(Some(
            &NSImageSymbolConfiguration::configurationWithPointSize_weight(12.5, weight),
        ));
    }
    view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    if objc2::available!(macos = 10.14) {
        view.setContentTintColor(Some(&color(INK, 0.85)));
    }
    view.setAccessibilityElement(false);
    parent.addSubview(&view);
    view
}

pub(crate) fn separator(parent: &NSView) -> Retained<Canvas> {
    let line = Canvas::with_fill(parent.mtm(), Some((ACCENT, 0.18)), 0.0);
    line.setAccessibilityElement(false);
    parent.addSubview(&line);
    line
}

pub(crate) fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(x, y),
        NSSize::new(width.max(0.0), height.max(0.0)),
    )
}

pub(crate) fn color(rgb: u32, alpha: f64) -> Retained<NSColor> {
    let channel = |shift: u32| ((rgb >> shift) & 255) as f64 / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), alpha)
}

pub(crate) fn round_rect(frame: NSRect, radius: f64, rgb: u32, alpha: f64) {
    color(rgb, alpha).setFill();
    let radius = radius
        .min(frame.size.width / 2.0)
        .min(frame.size.height / 2.0);
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(frame, radius, radius).fill();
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
            if self.isEnabled() && style == ButtonStyle::Secondary {
                // SAFETY: Keep AppKit's native secondary and pressed bezels.
                return unsafe { msg_send![super(self), drawBezelWithFrame: frame, inView: view] };
            }
            let height = (frame.size.height - 2.0).clamp(0.0, 24.0);
            let bezel = rect(
                frame.origin.x, frame.origin.y + (frame.size.height - height) / 2.0,
                frame.size.width, height,
            );
            if !self.isEnabled() {
                round_rect(bezel, 6.0, ACCENT_INK, 0.12);
                return;
            }
            let fill = if self.isHighlighted() { 0x000000 } else { ACCENT };
            round_rect(bezel, 6.0, fill, 1.0);
            if style == ButtonStyle::Confirm {
                let inner = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    rect(bezel.origin.x + 2.5, bezel.origin.y + 2.5, bezel.size.width - 5.0, height - 5.0),
                    4.0, 4.0,
                );
                color(ACCENT_INK, 1.0).setStroke();
                inner.setLineWidth(1.0);
                inner.stroke();
            }
        }

        #[unsafe(method(drawTitle:withFrame:inView:))]
        fn draw_title(&self, title: &NSAttributedString, frame: NSRect, view: &NSView) -> NSRect {
            // Disabled titles stay legible without using the active ink or bezel.
            let ink = match (self.isEnabled(), button_style(view)) {
                (false, _) => DISABLED_BUTTON_INK,
                (true, ButtonStyle::Secondary) => BUTTON_INK,
                (true, ButtonStyle::Primary | ButtonStyle::Confirm) => ACCENT_INK,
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
            // SAFETY: Keep AppKit's title placement, typography, and native bezel drawing.
            unsafe { msg_send![super(self), drawTitle: title, withFrame: frame, inView: view] }
        }
    }
);

#[derive(Clone, Copy, Eq, PartialEq)]
enum ButtonStyle {
    Secondary,
    Primary,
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
    button.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    button.setBezelStyle(NSBezelStyle::Push);
    button.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
    caption(&button, title, title);
    parent.addSubview(&button);
    Retained::into_super(button)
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
    let field = label(parent, "", 33.0, true, INK);
    set_clock_font(&field, 33.0);
    field.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
    field
}

pub(crate) fn fit_clock(field: &NSTextField, width: f64) {
    if width <= 0.0 || field.stringValue().length() == 0 {
        return;
    }
    // SF's tabular digits and separators have fixed advances. Account for
    // text-field insets so restored long durations fit the narrow card too.
    let text = field.stringValue().to_string();
    let units: f64 = text
        .bytes()
        .map(|byte| if byte == b':' { 0.28 } else { 0.66 })
        .sum();
    let size = ((width - 6.0) / units).floor().clamp(11.0, 33.0);
    if field.font().is_some_and(|font| font.pointSize() != size) {
        set_clock_font(field, size);
    }
}

fn set_clock_font(field: &NSTextField, size: f64) {
    // SAFETY: AppKit font weights are process-lifetime constants.
    field.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
        size,
        unsafe { NSFontWeightMedium },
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
    set_button_style(button, ButtonStyle::Primary);
    // SAFETY: AppKit's font weight is a process-lifetime constant.
    let weight = unsafe { NSFontWeightSemibold };
    button.setFont(Some(&NSFont::systemFontOfSize_weight(11.0, weight)));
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
            // In the stacked layout the outer scroll view owns the gesture,
            // even when it starts above one of the card's clipped subviews.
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
    pub(crate) fn new(mtm: MainThreadMarker, title: &str, fill: u32) -> Self {
        let backdrop = Canvas::new(mtm, Some(fill), CARD_RADIUS);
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
        let width = frame.size.width - 2.0 * CARD_INSET;
        let height = frame.size.height - 10.0;
        let offset = scroll_y(&self.scroll);
        self.backdrop.setFrame(frame);
        self.scroll.setFrame(rect(CARD_INSET, 5.0, width, height));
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
