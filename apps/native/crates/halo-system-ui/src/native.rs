use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSBezierPath, NSButton, NSButtonType, NSCell, NSClipView, NSColor,
    NSControl, NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSFocusRingType, NSFont,
    NSFontWeightBold, NSFontWeightRegular, NSLineBreakMode, NSResponder, NSScrollView, NSTextField,
    NSView,
};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSSize, NSString,
};

pub(crate) const INK: u32 = 0xf6f6f4;
pub(crate) const MUTED: u32 = 0xc6ced4;
pub(crate) const DARK_INK: u32 = 0x1b2526;
pub(crate) const DARK_MUTED: u32 = 0x354348;
pub(crate) const GAP: f64 = 12.0;

pub(crate) fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w.max(0.0), h.max(0.0)))
}

fn color(rgb: u32, alpha: f64) -> Retained<NSColor> {
    let channel = |shift: u32| f64::from((rgb >> shift) & 255) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), alpha)
}

#[derive(Default)]
pub(crate) struct Paint {
    pub(crate) rgb: Option<u32>,
    pub(crate) radius: f64,
    pub(crate) alpha: f64,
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
            if let Some(rgb) = paint.rgb {
                color(rgb, paint.alpha).setFill();
                let bounds = self.bounds();
                let radius = paint.radius.min(bounds.size.width / 2.0);
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius).fill();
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
        },
    ));
}

pub(crate) struct ButtonState {
    action: Rc<dyn Fn()>,
    checkbox: Cell<bool>,
    destructive: Cell<bool>,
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
            if !self.ivars().checkbox.get() {
                let (fill, alpha) = if !self.isEnabled() {
                    (0x36444e, 0.55)
                } else if self.ivars().destructive.get() {
                    (0x82373b, 1.0)
                } else if self.state() == NSControlStateValueOn {
                    (0x205f4a, 1.0)
                } else if self.isHighlighted() {
                    (0x53636e, 1.0)
                } else {
                    (0x36444e, 1.0)
                };
                color(fill, alpha).setFill();
                let bounds = self.bounds();
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 6.0, 6.0);
                path.fill();
                if self.state() == NSControlStateValueOn {
                    color(0x99dcc1, 1.0).setStroke();
                    let inset = rect(0.75, 0.75, bounds.size.width - 1.5, bounds.size.height - 1.5);
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, 6.0, 6.0).stroke();
                }
            }
            // SAFETY: NSButton draws its native label, state and focus appearance.
            let _: () = unsafe { msg_send![super(self), drawRect: dirty] };
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if matches!(event.keyCode(), 36 | 76) && self.isEnabled() {
                // SAFETY: Dispatch the native control's own target and action.
                unsafe { self.performClick(None); }
            } else {
                // SAFETY: NSButton handles other keys through the normal responder chain.
                let _: () = unsafe { msg_send![super(self), keyDown: event] };
            }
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
        checkbox: Cell::new(false),
        destructive: Cell::new(false),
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
    let foreground = color(if enabled { INK } else { 0xc6ced4 }, 1.0);
    let attributes = NSDictionary::from_slices(
        // SAFETY: This attribute key expects NSColor.
        &[unsafe { objc2_app_kit::NSForegroundColorAttributeName }],
        &[&***foreground],
    );
    let font = NSFont::systemFontOfSize(10.0);
    button.setFont(Some(&font));
    // SAFETY: The supplied dictionary maps a Cocoa attribute key to the required NSColor type.
    let styled = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &title,
            Some(&attributes),
        )
    };
    button.setAttributedTitle(&styled);
    button.setEnabled(enabled);
    parent.addSubview(&button);
    button
}

impl ActionButton {
    pub(crate) fn destructive(&self) {
        self.ivars().destructive.set(true);
        NSView::setNeedsDisplay(self, true);
    }

    pub(crate) fn checkbox(&self, checked: bool, title: &str) {
        self.ivars().checkbox.set(true);
        self.setButtonType(NSButtonType::Switch);
        self.setTitle(&NSString::from_str(title));
        self.setBordered(false);
        // SAFETY: AppKit exports an immutable appearance name.
        self.setAppearance(
            NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }).as_deref(),
        );
        self.setState(if checked {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
    }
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

    pub(crate) fn inset(&mut self, child: Column, tone: u32, alpha: f64, padding: f64) {
        let height = child.y + 2.0 * padding;
        paint(
            &self.view,
            rect(0.0, self.y, self.width, height),
            tone,
            9.0,
            alpha,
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

pub(crate) fn scroll_to(scroll: &NSScrollView, target: NSPoint) {
    let clip: Retained<NSClipView> = scroll.contentView();
    let bounds = NSRect::new(target, clip.bounds().size);
    clip.scrollToPoint(clip.constrainBoundsRect(bounds).origin);
    scroll.reflectScrolledClipView(&clip);
}

pub(crate) fn card(
    parent: &NSView,
    frame: NSRect,
    tone: u32,
    header: Option<(&str, &str)>,
    column: Column,
) -> Retained<NSScrollView> {
    let (view, top) = card_shell(parent, frame, tone, header, &column);
    let scroll = scroller(
        &view,
        rect(
            9.0,
            top,
            frame.size.width - 18.0,
            frame.size.height - top - CARD_BOTTOM,
        ),
        false,
    );
    column.view.setFrame(rect(0.0, 0.0, column.width, column.y));
    scroll.setDocumentView(Some(&column.view));
    scroll
}

pub(crate) const HEADER_CARD_TOP: f64 = 47.0;
const CARD_BOTTOM: f64 = 8.0;

pub(crate) fn stack_card(
    parent: &NSView,
    frame: NSRect,
    tone: u32,
    header: (&str, &str),
    column: Column,
) {
    let (view, top) = card_shell(parent, frame, tone, Some(header), &column);
    view.setAccessibilityIdentifier(Some(&NSString::from_str(header.1)));
    column.view.setFrame(rect(9.0, top, column.width, column.y));
    view.addSubview(&column.view);
}

fn card_shell(
    parent: &NSView,
    frame: NSRect,
    tone: u32,
    header: Option<(&str, &str)>,
    content: &Column,
) -> (Retained<Canvas>, f64) {
    let mtm = parent.mtm();
    let view = Canvas::new(
        mtm,
        frame,
        Paint {
            rgb: Some(tone),
            radius: 13.0,
            alpha: 1.0,
        },
    );
    parent.addSubview(&view);
    let top = header.map_or(11.0, |(kicker, title)| {
        text(
            &view,
            rect(10.0, 8.0, content.width, 13.0),
            kicker,
            8.0,
            true,
            content.muted,
        );
        text(
            &view,
            rect(10.0, 20.0, content.width, 23.0),
            title,
            15.0,
            true,
            content.ink,
        );
        HEADER_CARD_TOP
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
            let center = self.bounds().size.height / 2.0;
            color(0xb2b7bd, 0.8).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(5.0, center - 13.0, 2.0, 26.0), 1.0, 1.0).fill();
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
