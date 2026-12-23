use std::cell::{Cell, RefCell};
use std::rc::Rc;

use halo_design::{icons, paint as dp, tokens};
use objc2::rc::Retained;
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSButton,
    NSButtonType, NSCell, NSCellImagePosition, NSClipView, NSControl, NSControlStateValueOff,
    NSControlStateValueOn, NSEvent, NSEventModifierFlags, NSFocusRingType, NSFont,
    NSFontWeightBold, NSFontWeightRegular, NSFontWeightSemibold, NSLineBreakMode, NSResponder,
    NSScrollView, NSScroller, NSScrollerPart, NSScrollerStyle, NSTextAlignment, NSTextField,
    NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSSize, NSString,
};

pub(crate) use halo_design::paint::{color, rect};

pub(crate) const INK: u32 = tokens::INK_PRIMARY;
pub(crate) const MUTED: u32 = tokens::INK_SECONDARY;
pub(crate) const DARK_INK: u32 = tokens::INK_PRIMARY;
pub(crate) const DARK_MUTED: u32 = tokens::INK_SECONDARY;
pub(crate) const GAP: f64 = 10.0;

pub(crate) struct Paint {
    pub(crate) rgb: Option<u32>,
    pub(crate) radius: f64,
    pub(crate) alpha: f64,
    pub(crate) border_alpha: f64,
    pub(crate) glass_card: bool,
    pub(crate) mode: CanvasMode,
}

impl Default for Paint {
    fn default() -> Self {
        Self {
            rgb: None,
            radius: 0.0,
            alpha: 0.0,
            border_alpha: 0.0,
            glass_card: false,
            mode: CanvasMode::Rect,
        }
    }
}

pub(crate) enum CanvasMode {
    Rect,
    ConcentricRings {
        outer: Option<f64>,
        inner: Option<f64>,
        accent: u32,
    },
    DotMatrix {
        values: Vec<f64>,
        rows: usize,
        accent: u32,
    },
    SegmentedLed {
        fraction: f64,
        segments: usize,
        accent: u32,
    },
}

type Cancel = Box<dyn Fn() -> bool>;

pub(crate) struct CanvasState {
    paint: Paint,
    cancel: RefCell<Option<Cancel>>,
}

define_class!(
    // All drawing and view mutation stay on the AppKit main thread.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSystemCanvas"]
    #[ivars = CanvasState]
    pub(crate) struct Canvas;

    impl Canvas {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool { true }

        #[unsafe(method(cancelOperation:))]
        fn cancel(&self, sender: Option<&objc2::runtime::AnyObject>) {
            let handled = self.ivars().cancel.borrow().as_ref().is_some_and(|cancel| cancel());
            if !handled {
                // SAFETY: NSResponder forwards an unhandled command through its responder chain.
                let _: () = unsafe { msg_send![super(self), cancelOperation: sender] };
            }
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            let paint = &self.ivars().paint;
            let bounds = self.bounds();
            match &paint.mode {
                CanvasMode::ConcentricRings {
                    outer,
                    inner,
                    accent,
                } => {
                    dp::draw_concentric_rings(bounds, *outer, *inner, *accent);
                    return;
                }
                CanvasMode::DotMatrix {
                    values,
                    rows,
                    accent,
                } => {
                    dp::draw_dot_matrix_bars(bounds, values, *rows, *accent);
                    return;
                }
                CanvasMode::SegmentedLed {
                    fraction,
                    segments,
                    accent,
                } => {
                    dp::draw_segmented_led_bar(bounds, *fraction, *segments, *accent);
                    return;
                }
                CanvasMode::Rect => {}
            }
            if paint.glass_card {
                dp::draw_glass_card(
                    bounds,
                    paint.radius,
                    paint.rgb.unwrap_or(tokens::CARD_BG),
                    paint.alpha,
                );
                return;
            }
            if let Some(rgb) = paint.rgb {
                dp::fill_rounded(bounds, paint.radius, rgb, paint.alpha);
            }
            if paint.border_alpha > 0.0 {
                dp::stroke_rounded(
                    bounds,
                    paint.radius,
                    tokens::BORDER_RGB,
                    paint.border_alpha,
                    1.0,
                );
            }
        }
    }
);

impl Canvas {
    pub(crate) fn new(mtm: MainThreadMarker, frame: NSRect, paint: Paint) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(CanvasState {
            paint,
            cancel: RefCell::new(None),
        });
        // SAFETY: NSView's designated frame initializer.
        unsafe { msg_send![super(view), initWithFrame: frame] }
    }

    pub(crate) fn on_cancel(&self, action: impl Fn() -> bool + 'static) {
        self.ivars().cancel.replace(Some(Box::new(action)));
    }

    pub(crate) fn shell_root(mtm: MainThreadMarker) -> Retained<Self> {
        let view = Self::new(mtm, NSRect::ZERO, Paint::default());
        // SAFETY: DarkAqua is an immutable process-lifetime AppKit appearance constant.
        unsafe {
            view.setAppearance(NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua).as_deref());
        }
        view
    }

    pub(crate) fn plain(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        Self::new(mtm, frame, Paint::default())
    }
}

pub(crate) fn paint(parent: &NSView, frame: NSRect, rgb: u32, radius: f64, alpha: f64) {
    parent.addSubview(&Canvas::new(
        parent.mtm(),
        frame,
        Paint {
            rgb: Some(rgb),
            radius,
            alpha,
            ..Paint::default()
        },
    ));
}

pub(crate) fn well_box(parent: &NSView, frame: NSRect, radius: f64) {
    parent.addSubview(&Canvas::new(
        parent.mtm(),
        frame,
        Paint {
            rgb: Some(0x0e1017),
            radius,
            alpha: 0.56,
            border_alpha: 0.08,
            ..Paint::default()
        },
    ));
}

pub(crate) fn glass_well(
    parent: &NSView,
    frame: NSRect,
    radius: f64,
    rgb: u32,
    alpha: f64,
    border_alpha: f64,
) {
    parent.addSubview(&Canvas::new(
        parent.mtm(),
        frame,
        Paint {
            rgb: Some(rgb),
            radius,
            alpha,
            border_alpha,
            ..Paint::default()
        },
    ));
}

pub(crate) fn well_tinted(
    parent: &NSView,
    frame: NSRect,
    radius: f64,
    rgb: u32,
    border_alpha: f64,
) {
    parent.addSubview(&Canvas::new(
        parent.mtm(),
        frame,
        Paint {
            rgb: Some(rgb),
            radius,
            alpha: 0.94,
            border_alpha,
            ..Paint::default()
        },
    ));
}

pub(crate) fn concentric_rings(
    parent: &NSView,
    frame: NSRect,
    outer: Option<f64>,
    inner: Option<f64>,
    accent: u32,
) {
    parent.addSubview(&Canvas::new(
        parent.mtm(),
        frame,
        Paint {
            mode: CanvasMode::ConcentricRings {
                outer,
                inner,
                accent,
            },
            ..Paint::default()
        },
    ));
}

pub(crate) fn dot_matrix(
    parent: &NSView,
    frame: NSRect,
    values: Vec<f64>,
    rows: usize,
    accent: u32,
) {
    parent.addSubview(&Canvas::new(
        parent.mtm(),
        frame,
        Paint {
            mode: CanvasMode::DotMatrix {
                values,
                rows,
                accent,
            },
            ..Paint::default()
        },
    ));
}

pub(crate) fn segmented_led(
    parent: &NSView,
    frame: NSRect,
    fraction: f64,
    segments: usize,
    accent: u32,
) {
    parent.addSubview(&Canvas::new(
        parent.mtm(),
        frame,
        Paint {
            mode: CanvasMode::SegmentedLed {
                fraction,
                segments,
                accent,
            },
            ..Paint::default()
        },
    ));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ButtonStyle {
    Standard,
    Circular,
    Destructive,
    Checkbox,
    Disclosure,
    CardLink,
}

pub(crate) struct ButtonState {
    action: Rc<dyn Fn()>,
    style: Cell<ButtonStyle>,
    hovered: Cell<bool>,
    active_blue: Cell<bool>,
}

define_class!(
    // AppKit dispatches to the retained button's own main-thread action.
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSystemButton"]
    #[ivars = ButtonState]
    pub(crate) struct ActionButton;

    impl ActionButton {
        #[unsafe(method(acceptsFirstResponder))]
        fn focusable(&self) -> bool { self.isEnabled() }

        #[unsafe(method(invoke:))]
        fn invoke(&self, _sender: &objc2::runtime::AnyObject) {
            let action = self.ivars().action.clone();
            action();
        }

        #[unsafe(method(drawRect:))]
        fn draw_button(&self, dirty: NSRect) {
            self.draw_background();
            // SAFETY: NSButton draws its native label, state and focus appearance.
            let _: () = unsafe { msg_send![super(self), drawRect: dirty] };
            if matches!(self.ivars().style.get(), ButtonStyle::Checkbox)
                && self.state() == NSControlStateValueOff
            {
                self.draw_unchecked_box();
            }
        }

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

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if matches!(event.keyCode(), 36 | 76) && self.isEnabled() {
                // SAFETY: Dispatch the native control's own target and action.
                unsafe { self.performClick(None); }
                return;
            }
            if let Some(key) = UsageScrollKey::from_event(event)
                && let Some(tray) = usage_tray_for(self)
                && tray.scroll_with_key(key)
            {
                return;
            }
            // SAFETY: NSButton handles other keys through the normal responder chain.
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: &NSEvent) -> bool { true }
    }
);

pub(crate) fn button(
    parent: &NSView,
    frame: NSRect,
    title: &str,
    enabled: bool,
    action: impl Fn() + 'static,
) -> Retained<ActionButton> {
    let button = ActionButton::alloc(parent.mtm()).set_ivars(ButtonState {
        action: Rc::new(action),
        style: Cell::new(ButtonStyle::Standard),
        hovered: Cell::new(false),
        active_blue: Cell::new(false),
    });
    // SAFETY: NSButton's designated initializer and self-target with matching selector.
    let button: Retained<ActionButton> = unsafe { msg_send![super(button), initWithFrame: frame] };
    unsafe {
        button.setTarget(Some(&button));
        button.setAction(Some(sel!(invoke:)));
        button.setAppearance(NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua).as_deref());
    }
    let title = NSString::from_str(title);
    button.setTitle(&title);
    button.setAccessibilityLabel(Some(&title));
    button.setAccessibilityIdentifier(Some(&title));
    button.setBordered(false);
    button.setFocusRingType(NSFocusRingType::Exterior);
    // SAFETY: AppKit exports an immutable process-lifetime font weight.
    let weight = unsafe { NSFontWeightSemibold };
    button.setFont(Some(&NSFont::systemFontOfSize_weight(10.0, weight)));
    button.set_title_ink(&title, if enabled { INK } else { tokens::INK_MUTED });
    button.setEnabled(enabled);
    button.track_hover();
    parent.addSubview(&button);
    button
}

pub(crate) fn symbol_button(
    parent: &NSView,
    frame: NSRect,
    symbol: &str,
    label: &str,
    enabled: bool,
    action: impl Fn() + 'static,
) -> Retained<ActionButton> {
    let btn = button(parent, frame, "", enabled, action);
    // SAFETY: AppKit exports an immutable process-lifetime font weight.
    let weight = unsafe { NSFontWeightSemibold };
    if let Some(image) = icons::sf_symbol_image(symbol, 11.5, weight) {
        btn.setImage(Some(&image));
        btn.setImagePosition(NSCellImagePosition::ImageOnly);
        if objc2::available!(macos = 10.14) {
            btn.setContentTintColor(Some(&color(
                if enabled { INK } else { tokens::INK_MUTED },
                1.0,
            )));
        }
    } else {
        btn.setTitle(&NSString::from_str("↻"));
    }
    let accessible = NSString::from_str(label);
    btn.setAccessibilityLabel(Some(&accessible));
    btn.setAccessibilityIdentifier(Some(&accessible));
    btn.setToolTip(Some(&accessible));
    btn.circular(false);
    btn
}

impl ActionButton {
    pub(crate) fn circular(&self, active_blue: bool) {
        self.ivars().style.set(ButtonStyle::Circular);
        self.ivars().active_blue.set(active_blue);
        if objc2::available!(macos = 10.14) {
            let tint = if !self.isEnabled() {
                tokens::INK_MUTED
            } else if active_blue {
                tokens::INK_PRIMARY
            } else {
                INK
            };
            self.setContentTintColor(Some(&color(tint, 1.0)));
        }
        NSView::setNeedsDisplay(self, true);
    }

    pub(crate) fn destructive(&self) {
        self.ivars().style.set(ButtonStyle::Destructive);
        self.set_title_ink(&self.title(), tokens::INK_PRIMARY);
        NSView::setNeedsDisplay(self, true);
    }

    pub(crate) fn sync_selected(&self, selected: bool) {
        self.setState(if selected {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        // SAFETY: AppKit exports immutable process-lifetime font weights.
        let weight = unsafe {
            if selected {
                NSFontWeightBold
            } else {
                NSFontWeightSemibold
            }
        };
        self.setFont(Some(&NSFont::systemFontOfSize_weight(10.0, weight)));
        let ink = if !self.isEnabled() {
            tokens::INK_MUTED
        } else if selected {
            tokens::INK_PRIMARY
        } else {
            tokens::INK_SECONDARY
        };
        self.set_title_ink(&self.title(), ink);
        NSView::setNeedsDisplay(self, true);
    }

    pub(crate) fn disclosure(&self, expanded: bool) {
        self.ivars().style.set(ButtonStyle::Disclosure);
        self.setAlignment(NSTextAlignment::Left);
        self.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        // SAFETY: AppKit exports an immutable process-lifetime font weight.
        let weight = unsafe { NSFontWeightBold };
        let symbol = if expanded {
            "chevron.down"
        } else {
            "chevron.right"
        };
        let image = icons::sf_symbol_image(symbol, 8.0, weight);
        self.setImage(image.as_deref());
        self.setImagePosition(NSCellImagePosition::ImageLeft);
        self.setFont(Some(&NSFont::systemFontOfSize_weight(11.0, weight)));
    }

    pub(crate) fn card_link(&self) {
        self.ivars().style.set(ButtonStyle::CardLink);
        // SAFETY: AppKit exports an immutable process-lifetime font weight.
        let weight = unsafe { NSFontWeightSemibold };
        self.setFont(Some(&NSFont::systemFontOfSize_weight(9.5, weight)));
        self.set_title_ink(&self.title(), tokens::INK_SECONDARY);
    }

    pub(crate) fn checkbox(&self, checked: bool, title: &str) {
        self.ivars().style.set(ButtonStyle::Checkbox);
        self.setButtonType(NSButtonType::Switch);
        let title = NSString::from_str(title);
        self.setTitle(&title);
        self.set_title_ink(
            &title,
            if self.isEnabled() {
                INK
            } else {
                tokens::INK_MUTED
            },
        );
        self.setBordered(false);
        // SAFETY: AppKit exports an immutable appearance name.
        self.setAppearance(
            NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref(),
        );
        self.setState(if checked {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
    }

    fn set_title_ink(&self, title: &NSString, ink: u32) {
        let foreground = color(ink, 1.0);
        let attributes = NSDictionary::from_slices(
            // SAFETY: This attribute key expects NSColor.
            &[unsafe { objc2_app_kit::NSForegroundColorAttributeName }],
            &[&***foreground],
        );
        // SAFETY: The dictionary maps a Cocoa attribute key to the required NSColor type.
        let styled = unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                title,
                Some(&attributes),
            )
        };
        self.setAttributedTitle(&styled);
    }

    fn track_hover(&self) {
        // SAFETY: The control owns its area and is the callback target for its visible lifetime.
        let tracking = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::InVisibleRect
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::MouseEnteredAndExited,
                Some(self),
                None,
            )
        };
        self.addTrackingArea(&tracking);
    }

    fn draw_background(&self) {
        let hovered = self.ivars().hovered.get();
        let pressed = self.isHighlighted();
        let active = self.isEnabled() && (pressed || hovered);
        let style = self.ivars().style.get();
        let bounds = self.bounds();
        match style {
            ButtonStyle::Checkbox => {}
            ButtonStyle::Disclosure => {
                if active {
                    dp::fill_rounded(
                        bounds,
                        tokens::RADIUS_SMALL,
                        tokens::BORDER_RGB,
                        if pressed { 0.14 } else { 0.07 },
                    );
                }
            }
            ButtonStyle::CardLink => {
                let (rgb, alpha) = if !self.isEnabled() {
                    (tokens::PILL_DARK_BG, 0.45)
                } else if pressed {
                    (tokens::PILL_DARK_PRESSED, 0.98)
                } else if hovered {
                    (tokens::PILL_DARK_HOVER, 0.95)
                } else {
                    (tokens::PILL_DARK_BG, 0.80)
                };
                dp::draw_dark_pill(bounds, rgb, alpha);
            }
            ButtonStyle::Destructive => {
                if !self.isEnabled() {
                    dp::draw_dark_pill(bounds, tokens::PILL_DARK_BG, 0.45);
                } else {
                    dp::draw_tinted_capsule(
                        bounds,
                        tokens::ACTION_DANGER_BG,
                        tokens::ACTION_DANGER_PRESSED,
                        pressed,
                    );
                }
            }
            ButtonStyle::Circular => {
                if !self.isEnabled() {
                    dp::draw_dark_pill(bounds, tokens::PILL_DARK_BG, 0.45);
                } else if self.ivars().active_blue.get() {
                    dp::draw_tinted_capsule(
                        bounds,
                        tokens::ACTION_BLUE_BG,
                        tokens::ACTION_BLUE_PRESSED,
                        pressed,
                    );
                } else {
                    let fill = if pressed {
                        tokens::PILL_DARK_PRESSED
                    } else if hovered {
                        tokens::PILL_DARK_HOVER
                    } else {
                        tokens::PILL_DARK_BG
                    };
                    dp::draw_dark_pill(bounds, fill, 0.96);
                }
            }
            ButtonStyle::Standard => {
                if !self.isEnabled() {
                    dp::draw_dark_pill(bounds, tokens::PILL_DARK_BG, 0.45);
                } else if self.state() == NSControlStateValueOn {
                    dp::draw_tinted_capsule(
                        bounds,
                        tokens::ACTION_BLUE_BG,
                        tokens::ACTION_BLUE_PRESSED,
                        pressed,
                    );
                } else {
                    let fill = if pressed {
                        tokens::PILL_DARK_PRESSED
                    } else if hovered {
                        tokens::PILL_DARK_HOVER
                    } else {
                        tokens::PILL_DARK_BG
                    };
                    dp::draw_dark_pill(bounds, fill, 0.96);
                }
            }
        }
    }

    fn draw_unchecked_box(&self) {
        let bounds = self.bounds();
        let glyph = rect(0.5, (bounds.size.height - 15.0) / 2.0, 15.0, 15.0);
        stroke_outline(
            glyph,
            4.0,
            tokens::BORDER_RGB,
            if self.isEnabled() { 0.36 } else { 0.18 },
        );
    }
}

fn stroke_outline(bounds: NSRect, radius: f64, ink: u32, alpha: f64) {
    dp::stroke_rounded(bounds, radius, ink, alpha, 1.0);
}

pub(crate) fn template_icon(parent: &NSView, frame: NSRect, bytes: &[u8], rgb: u32, alpha: f64) {
    let _ = icons::template_png_view(parent, frame, bytes, rgb, alpha);
}

pub(crate) fn symbol_icon(
    parent: &NSView,
    frame: NSRect,
    symbol: &str,
    point_size: f64,
    rgb: u32,
    alpha: f64,
) {
    // SAFETY: AppKit exports an immutable process-lifetime font weight.
    let weight = unsafe { NSFontWeightBold };
    let _ = icons::sf_symbol_view(parent, frame, symbol, point_size, weight, rgb, alpha);
}

pub(crate) fn symbol_icon_regular(
    parent: &NSView,
    frame: NSRect,
    symbol: &str,
    point_size: f64,
    rgb: u32,
    alpha: f64,
) {
    // SAFETY: AppKit exports an immutable process-lifetime font weight.
    let weight = unsafe { NSFontWeightRegular };
    let _ = icons::sf_symbol_view(parent, frame, symbol, point_size, weight, rgb, alpha);
}

pub(crate) fn text_centered_semibold(
    parent: &NSView,
    frame: NSRect,
    title: &str,
    size: f64,
    rgb: u32,
) -> Retained<NSTextField> {
    let field = text_centered(parent, frame, title, size, false, rgb);
    // SAFETY: AppKit exports an immutable process-lifetime font weight.
    let weight = unsafe { NSFontWeightSemibold };
    field.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    field
}

pub(crate) fn text(
    parent: &NSView,
    frame: NSRect,
    title: &str,
    size: f64,
    bold: bool,
    rgb: u32,
) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&NSString::from_str(title), parent.mtm());
    // SAFETY: AppKit exports immutable process-lifetime constants.
    let weight = unsafe {
        if bold {
            NSFontWeightBold
        } else {
            NSFontWeightRegular
        }
    };
    field.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    field.setTextColor(Some(&color(rgb, 1.0)));
    field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    field.setToolTip(Some(&NSString::from_str(title)));
    field.setFrame(frame);
    parent.addSubview(&field);
    field
}

pub(crate) fn text_centered(
    parent: &NSView,
    frame: NSRect,
    title: &str,
    size: f64,
    bold: bool,
    rgb: u32,
) -> Retained<NSTextField> {
    let field = text(parent, frame, title, size, bold, rgb);
    field.setAlignment(NSTextAlignment::Center);
    field
}

pub(crate) fn mono_text(
    parent: &NSView,
    frame: NSRect,
    title: &str,
    size: f64,
    rgb: u32,
) -> Retained<NSTextField> {
    let field = text(parent, frame, title, size, true, rgb);
    // SAFETY: AppKit exports an immutable process-lifetime font weight.
    let weight = unsafe { NSFontWeightBold };
    field.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
        size, weight,
    )));
    field
}

pub(crate) struct Column {
    pub(crate) view: Retained<Canvas>,
    pub(crate) width: f64,
    pub(crate) y: f64,
    pub(crate) ink: u32,
    pub(crate) muted: u32,
}

impl Column {
    pub(crate) fn new(mtm: MainThreadMarker, width: f64, light: bool) -> Self {
        let (ink, muted) = if light {
            (DARK_INK, DARK_MUTED)
        } else {
            (INK, MUTED)
        };
        Self {
            view: Canvas::plain(mtm, NSRect::ZERO),
            width,
            y: 0.0,
            ink,
            muted,
        }
    }

    pub(crate) fn title(&mut self, title: &str, size: f64) {
        self.line(title, size, true, self.ink);
    }

    pub(crate) fn line(&mut self, title: &str, size: f64, bold: bool, rgb: u32) {
        let h = size + 7.0;
        text(
            &self.view,
            rect(0.0, self.y, self.width, h),
            title,
            size,
            bold,
            rgb,
        );
        self.y += h;
    }

    pub(crate) fn note(&mut self, message: &str) {
        let field =
            NSTextField::wrappingLabelWithString(&NSString::from_str(message), self.view.mtm());
        field.setFont(Some(&NSFont::systemFontOfSize(10.0)));
        field.setTextColor(Some(&color(self.muted, 1.0)));
        let w = self.width.max(1.0);
        let size = field
            .cell()
            .and_then(|cell| cell.downcast::<NSCell>().ok())
            .map_or(16.0, |cell| {
                cell.cellSizeForBounds(rect(0.0, 0.0, w, 90.0)).height
            });
        let height = size.clamp(15.0, 90.0).ceil();
        field.setFrame(rect(0.0, self.y, w, height));
        field.setToolTip(Some(&NSString::from_str(message)));
        self.view.addSubview(&field);
        self.y += height + 4.0;
    }

    pub(crate) fn gap(&mut self, points: f64) {
        self.y += points;
    }

    pub(crate) fn row(&mut self, label: &str, value: &str) {
        let width = (self.width * 0.42).min(108.0);
        text(
            &self.view,
            rect(0.0, self.y, width, 18.0),
            label,
            10.0,
            true,
            self.muted,
        );
        text(
            &self.view,
            rect(width + 2.0, self.y, self.width - width - 2.0, 18.0),
            value,
            10.0,
            false,
            self.ink,
        );
        self.y += 18.0;
    }

    pub(crate) fn buttons(
        &mut self,
        count: usize,
        index: usize,
        title: &str,
        enabled: bool,
        click: impl Fn() + 'static,
    ) -> Retained<ActionButton> {
        let width = self.width / count as f64;
        button(
            &self.view,
            rect(index as f64 * width, self.y, width - 2.0, 24.0),
            title,
            enabled,
            click,
        )
    }

    pub(crate) fn mono_line(&mut self, title: &str, size: f64, rgb: u32) {
        let h = size + 7.0;
        let field = text(
            &self.view,
            rect(0.0, self.y, self.width, h),
            title,
            size,
            true,
            rgb,
        );
        // SAFETY: AppKit exports an immutable process-lifetime font weight.
        let weight = unsafe { NSFontWeightBold };
        field.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
            size, weight,
        )));
        self.y += h;
    }

    pub(crate) fn inset(&mut self, child: Column, _tone: u32, _alpha: f64, padding: f64) {
        let height = child.y + 2.0 * padding;
        well_box(
            &self.view,
            rect(0.0, self.y, self.width, height),
            tokens::RADIUS_WELL,
        );
        child
            .view
            .setFrame(rect(padding, self.y + padding, child.width, child.y));
        self.view.addSubview(&child.view);
        self.y += height + 7.0;
    }

    pub(crate) fn inset_glass(
        &mut self,
        child: Column,
        rgb: u32,
        alpha: f64,
        border_alpha: f64,
        padding: f64,
        spacing: f64,
    ) {
        let height = child.y + 2.0 * padding;
        glass_well(
            &self.view,
            rect(0.0, self.y, self.width, height),
            tokens::RADIUS_WELL,
            rgb,
            alpha,
            border_alpha,
        );
        child
            .view
            .setFrame(rect(padding, self.y + padding, child.width, child.y));
        self.view.addSubview(&child.view);
        self.y += height + spacing;
    }

    pub(crate) fn inset_tinted(
        &mut self,
        child: Column,
        rgb: u32,
        border_alpha: f64,
        padding: f64,
    ) {
        let height = child.y + 2.0 * padding;
        well_tinted(
            &self.view,
            rect(0.0, self.y, self.width, height),
            tokens::RADIUS_WELL,
            rgb,
            border_alpha,
        );
        child
            .view
            .setFrame(rect(padding, self.y + padding, child.width, child.y));
        self.view.addSubview(&child.view);
        self.y += height + 7.0;
    }
}

pub(crate) fn scroller(parent: &NSView, frame: NSRect, horizontal: bool) -> Retained<NSScrollView> {
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(parent.mtm()), frame);
    scroll.setDrawsBackground(false);
    scroll.setAutohidesScrollers(true);
    scroll.setHasHorizontalScroller(horizontal);
    scroll.setHasVerticalScroller(!horizontal);
    scroll.setScrollerStyle(objc2_app_kit::NSScrollerStyle::Overlay);
    parent.addSubview(&scroll);
    scroll
}

enum UsageScrollKey {
    Top,
    Bottom,
    Line(f64),
    Page(f64),
}

impl UsageScrollKey {
    fn from_event(event: &NSEvent) -> Option<Self> {
        let shortcuts = NSEventModifierFlags::Command
            | NSEventModifierFlags::Control
            | NSEventModifierFlags::Option;
        if event.modifierFlags().intersects(shortcuts) {
            return None;
        }
        match event.keyCode() {
            115 => Some(Self::Top),
            119 => Some(Self::Bottom),
            116 => Some(Self::Page(-1.0)),
            121 => Some(Self::Page(1.0)),
            126 => Some(Self::Line(-1.0)),
            125 => Some(Self::Line(1.0)),
            _ => None,
        }
    }
}

define_class!(
    // The native scrollbar remains interactive. The clip extends underneath it.
    #[unsafe(super(NSScrollView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSystemUsageTray"]
    struct UsageTray;

    impl UsageTray {
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if !UsageScrollKey::from_event(event).is_some_and(|key| self.scroll_with_key(key)) {
                // SAFETY: Forward unhandled keys to NSScrollView.
                let _: () = unsafe { msg_send![super(self), keyDown: event] };
            }
        }

        #[unsafe(method(tile))]
        fn tile(&self) {
            // SAFETY: NSScrollView positions its clip and scroller before expanding the clip.
            let _: () = unsafe { msg_send![super(self), tile] };
            let clip = self.contentView();
            let frame = clip.frame();
            let width = self.bounds().size.width - frame.origin.x;
            if frame.size.width != width {
                clip.setFrameSize(NSSize::new(width, frame.size.height));
            }
        }
    }
);

impl UsageTray {
    fn scroll_with_key(&self, key: UsageScrollKey) -> bool {
        let Some(document) = self.documentView() else {
            return false;
        };
        let visible = self.documentVisibleRect();
        let bounds = document.bounds();
        let y = match key {
            UsageScrollKey::Top => bounds.origin.y,
            UsageScrollKey::Bottom => bounds.origin.y + bounds.size.height - visible.size.height,
            UsageScrollKey::Line(direction) => visible.origin.y + direction * 40.0,
            UsageScrollKey::Page(direction) => visible.origin.y + direction * visible.size.height,
        };
        scroll_to(self, NSPoint::new(visible.origin.x, y));
        true
    }
}

fn usage_tray_for(view: &NSView) -> Option<Retained<UsageTray>> {
    if let Some(tray) = view
        .enclosingScrollView()
        .and_then(|scroll| scroll.downcast::<UsageTray>().ok())
    {
        return Some(tray);
    }
    // Compact Usage toolbar buttons share a parent with the tray.
    // SAFETY: This main-thread key event owns a live view hierarchy.
    let board = unsafe { view.superview() }?;
    board
        .subviews()
        .iter()
        .find_map(|sibling| sibling.downcast::<UsageTray>().ok())
}

define_class!(
    // Only the thumb is painted. AppKit owns its position, dragging and accessibility.
    #[unsafe(super(NSScroller, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSystemTrayRail"]
    struct TrayRail;

    impl TrayRail {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            let knob = self.rectForPart(NSScrollerPart::Knob);
            if self.isEnabled() && knob.size.height > 0.0 {
                let width = 3.0;
                let x = (self.bounds().size.width - width) / 2.0;
                let thumb = rect(x, knob.origin.y, width, knob.size.height);
                dp::fill_rounded(thumb, 1.5, tokens::INK_PRIMARY, 0.36);
            }
        }
    }
);

pub(crate) fn usage_tray(parent: &NSView, frame: NSRect) -> Retained<NSScrollView> {
    let mtm = parent.mtm();
    let scroll = UsageTray::alloc(mtm).set_ivars(());
    // SAFETY: NSScrollView's designated frame initializer.
    let scroll: Retained<UsageTray> = unsafe { msg_send![super(scroll), initWithFrame: frame] };
    scroll.setDrawsBackground(false);
    scroll.setScrollerStyle(NSScrollerStyle::Legacy);
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(false);
    if let Some(native) = scroll.verticalScroller() {
        let rail = TrayRail::alloc(mtm).set_ivars(());
        // SAFETY: The existing scroller frame specifies a vertical scrollbar.
        let rail: Retained<TrayRail> =
            unsafe { msg_send![super(rail), initWithFrame: native.frame()] };
        scroll.setVerticalScroller(Some(&rail));
    }
    parent.addSubview(&scroll);
    Retained::into_super(scroll)
}

pub(crate) fn scroll_to(scroll: &NSScrollView, target: NSPoint) {
    let clip: Retained<NSClipView> = scroll.contentView();
    let bounds = NSRect::new(target, clip.bounds().size);
    clip.scrollToPoint(clip.constrainBoundsRect(bounds).origin);
    scroll.reflectScrolledClipView(&clip);
}

pub(crate) fn card(
    parent: &NSView,
    frame: NSRect,
    accent: Option<u32>,
    header: Option<(&str, &str)>,
    column: Column,
) -> Retained<NSScrollView> {
    card_with_id(parent, frame, accent, header, None, column)
}

pub(crate) fn card_with_id(
    parent: &NSView,
    frame: NSRect,
    accent: Option<u32>,
    header: Option<(&str, &str)>,
    id: Option<&str>,
    column: Column,
) -> Retained<NSScrollView> {
    let (view, top) = card_shell(parent, frame, accent, header, &column);
    if let Some(id) = id.or(header.map(|(_, title)| title)) {
        view.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
    }
    let scroll = scroller(
        &view,
        rect(
            10.0,
            top,
            frame.size.width - 20.0,
            frame.size.height - top - CARD_BOTTOM,
        ),
        false,
    );
    column.view.setFrame(rect(0.0, 0.0, column.width, column.y));
    scroll.setDocumentView(Some(&column.view));
    scroll
}

pub(crate) const HEADER_CARD_TOP: f64 = 38.0;
const CARD_BOTTOM: f64 = 9.0;

pub(crate) fn stack_card(
    parent: &NSView,
    frame: NSRect,
    accent: Option<u32>,
    header: Option<(&str, &str)>,
    column: Column,
) {
    stack_card_with_id(parent, frame, accent, header, None, column);
}

pub(crate) fn stack_card_with_id(
    parent: &NSView,
    frame: NSRect,
    accent: Option<u32>,
    header: Option<(&str, &str)>,
    id: Option<&str>,
    column: Column,
) {
    let (view, top) = card_shell(parent, frame, accent, header, &column);
    if let Some(id) = id.or(header.map(|(_, title)| title)) {
        view.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
    }
    column
        .view
        .setFrame(rect(10.0, top, column.width, column.y));
    view.addSubview(&column.view);
}

fn card_shell(
    parent: &NSView,
    frame: NSRect,
    _accent: Option<u32>,
    header: Option<(&str, &str)>,
    content: &Column,
) -> (Retained<Canvas>, f64) {
    let mtm = parent.mtm();
    let view = Canvas::new(
        mtm,
        frame,
        Paint {
            rgb: Some(tokens::CARD_BG),
            radius: tokens::RADIUS_CARD,
            alpha: tokens::CARD_GLASS_ALPHA,
            border_alpha: tokens::BORDER_HAIRLINE_ALPHA,
            glass_card: true,
            mode: CanvasMode::Rect,
        },
    );
    parent.addSubview(&view);
    let top = header.map_or(12.0, |(kicker, title)| {
        if kicker.is_empty() {
            text(
                &view,
                rect(12.0, 12.0, content.width, 20.0),
                title,
                13.5,
                true,
                content.ink,
            );
            HEADER_CARD_TOP
        } else {
            text(
                &view,
                rect(11.0, 9.0, content.width, 13.0),
                kicker,
                8.5,
                true,
                tokens::INK_MUTED,
            );
            text(
                &view,
                rect(11.0, 21.0, content.width, 22.0),
                title,
                14.0,
                true,
                content.ink,
            );
            46.0
        }
    });
    (view, top)
}

pub(crate) struct DividerRange {
    pub(crate) value: f64,
    pub(crate) minimum: f64,
    pub(crate) maximum: f64,
}

pub(crate) struct DividerState {
    drag: Cell<Option<(f64, f64)>>,
    range: DividerRange,
    adjust: Rc<dyn Fn(f64)>,
}

define_class!(
    // Events and accessibility actions are delivered on the AppKit main thread.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSystemDivider"]
    #[ivars = DividerState]
    pub(crate) struct Divider;

    impl Divider {
        #[unsafe(method(accessibilityRole))]
        fn accessibility_role(&self) -> &NSString {
            // SAFETY: AppKit exports an immutable process-lifetime constant.
            unsafe { objc2_app_kit::NSAccessibilitySplitterRole }
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn focusable(&self) -> bool { true }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: &NSEvent) -> bool { true }

        #[unsafe(method(mouseDown:))]
        fn down(&self, event: &NSEvent) {
            self.ivars().drag.set(Some((event.locationInWindow().x, self.frame().origin.x)));
            // SAFETY: The AppKit main thread owns the attached hierarchy throughout this event.
            if let Some(parent) = unsafe { self.superview() } {
                parent.addSubview_positioned_relativeTo(self, objc2_app_kit::NSWindowOrderingMode::Above, None);
            }
            self.setNeedsDisplay(true);
            if let Some(window) = self.window() {
                window.makeFirstResponder(Some(self));
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn dragged(&self, event: &NSEvent) {
            if let Some((start, origin)) = self.ivars().drag.get() {
                let range = &self.ivars().range;
                let delta = (range.value + event.locationInWindow().x - start)
                    .clamp(range.minimum, range.maximum) - range.value;
                self.setFrameOrigin(NSPoint::new(origin + delta, self.frame().origin.y));
            }
        }

        #[unsafe(method(mouseUp:))]
        fn up(&self, event: &NSEvent) {
            if let Some((start, origin)) = self.ivars().drag.take() {
                self.setFrameOrigin(NSPoint::new(origin, self.frame().origin.y));
                self.setNeedsDisplay(true);
                let adjust = self.ivars().adjust.clone();
                adjust(event.locationInWindow().x - start);
            }
        }

        #[unsafe(method_id(accessibilityValue))]
        fn value(&self) -> Retained<NSNumber> {
            NSNumber::numberWithDouble(self.ivars().range.value.round())
        }

        #[unsafe(method_id(accessibilityMinValue))]
        fn minimum(&self) -> Retained<NSNumber> {
            NSNumber::numberWithDouble(self.ivars().range.minimum.round())
        }

        #[unsafe(method_id(accessibilityMaxValue))]
        fn maximum(&self) -> Retained<NSNumber> {
            NSNumber::numberWithDouble(self.ivars().range.maximum.round())
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let adjust = self.ivars().adjust.clone();
            match event.keyCode() {
                123 => adjust(-16.0),
                124 => adjust(16.0),
                _ => {
                    // SAFETY: Send the inherited key handling message to NSView.
                    let _: () = unsafe { msg_send![super(self), keyDown: event] };
                }
            }
        }

        #[unsafe(method(accessibilityPerformIncrement))]
        fn increment(&self) -> bool {
            let adjust = self.ivars().adjust.clone();
            adjust(16.0);
            true
        }

        #[unsafe(method(accessibilityPerformDecrement))]
        fn decrement(&self) -> bool {
            let adjust = self.ivars().adjust.clone();
            adjust(-16.0);
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            dp::draw_divider_grip(self.bounds(), self.ivars().drag.get().is_some());
        }

        #[allow(deprecated)]
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            self.addCursorRect_cursor(self.bounds(), &objc2_app_kit::NSCursor::resizeLeftRightCursor());
        }
    }
);

pub(crate) fn divider(
    parent: &NSView,
    frame: NSRect,
    label: &str,
    range: DividerRange,
    adjust: impl Fn(f64) + 'static,
) {
    let view = Divider::alloc(parent.mtm()).set_ivars(DividerState {
        drag: Cell::new(None),
        range,
        adjust: Rc::new(adjust),
    });
    // SAFETY: NSView's designated frame initializer and AppKit's immutable role.
    let view: Retained<Divider> = unsafe { msg_send![super(view), initWithFrame: frame] };
    view.setAccessibilityElement(true);

    view.setAccessibilityLabel(Some(&NSString::from_str(label)));
    view.setAccessibilityIdentifier(Some(&NSString::from_str(label)));
    parent.addSubview(&view);
}

pub(crate) fn panel_controls(root: &NSView) -> Vec<Retained<NSView>> {
    fn append(view: Retained<NSView>, result: &mut Vec<Retained<NSView>>) {
        if view.isHidden() {
            return;
        }
        if (view.isKindOfClass(ActionButton::class()) || view.isKindOfClass(Divider::class()))
            && view.acceptsFirstResponder()
        {
            result.push(view);
            return;
        }
        for child in view.subviews().iter() {
            append(child, result);
        }
    }
    let mut views: Vec<_> = root.subviews().iter().collect();
    views.sort_by(|left, right| {
        let a = left.frame().origin;
        let b = right.frame().origin;
        a.y.total_cmp(&b.y).then_with(|| a.x.total_cmp(&b.x))
    });
    let mut result = Vec::new();
    for view in views {
        append(view, &mut result);
    }
    result
}
