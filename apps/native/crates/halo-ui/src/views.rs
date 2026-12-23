use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSButton, NSCellImagePosition, NSColor, NSControl, NSEvent,
    NSFont, NSFontWeight, NSFontWeightMedium, NSGraphicsContext, NSImage,
    NSImageSymbolConfiguration, NSResponder, NSTextAlignment, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString};

use crate::Pointer;

type Paint = Box<dyn Fn(NSRect)>;

pub(crate) struct CanvasState {
    paint: RefCell<Option<Paint>>,
    pointer: Option<Rc<dyn Fn(Pointer)>>,
}

define_class!(
    // SAFETY: Only draws from drawRect and manages tracking on the AppKit main thread.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloCanvas"]
    #[ivars = CanvasState]
    pub(crate) struct Canvas;

    impl Canvas {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            if let Some(paint) = self.ivars().paint.borrow().as_ref() {
                paint(self.bounds());
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            if let Some(pointer) = &self.ivars().pointer {
                pointer(Pointer::Entered);
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            if let Some(pointer) = &self.ivars().pointer {
                pointer(Pointer::Exited);
            }
        }
    }
);

impl Canvas {
    pub(crate) fn new(
        mtm: MainThreadMarker,
        bounds: NSRect,
        pointer: Option<Rc<dyn Fn(Pointer)>>,
    ) -> Retained<Self> {
        let tracking = pointer.is_some();
        let this = Self::alloc(mtm).set_ivars(CanvasState {
            paint: RefCell::default(),
            pointer,
        });
        // SAFETY: NSView's designated initializer with the supplied frame.
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: bounds] };
        if tracking {
            // SAFETY: NSView owns the tracking area and is its owner until detachment.
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    NSRect::ZERO,
                    NSTrackingAreaOptions::MouseEnteredAndExited
                        | NSTrackingAreaOptions::ActiveAlways
                        | NSTrackingAreaOptions::InVisibleRect
                        | NSTrackingAreaOptions::EnabledDuringMouseDrag,
                    Some(&view),
                    None,
                )
            };
            view.addTrackingArea(&area);
        }
        view
    }

    pub(crate) fn paint(&self, paint: Paint) {
        self.ivars().paint.replace(Some(paint));
        self.setNeedsDisplay(true);
    }
}

pub struct ButtonState {
    action: Box<dyn Fn()>,
}

define_class!(
    // SAFETY: The control controls its own target lifetime and dispatches on the main thread.
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloActionButton"]
    #[ivars = ButtonState]
    pub struct ActionButton;

    impl ActionButton {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(haloInvoke:))]
        fn invoke(&self, _sender: &objc2::runtime::AnyObject) {
            (self.ivars().action)();
        }
    }
);

impl ActionButton {
    pub(crate) fn new(
        mtm: MainThreadMarker,
        title: &str,
        symbol: Option<&str>,
        action: impl Fn() + 'static,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ButtonState {
            action: Box::new(action),
        });
        // SAFETY: NSButton's designated initializer and a target kept alive by the control itself.
        let button: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        let title = NSString::from_str(title);
        button.setTitle(&title);
        button.setAccessibilityLabel(Some(&title));
        button.setToolTip(Some(&title));
        if let Some(symbol) = symbol {
            button.setBordered(false);
            let image = if objc2::available!(macos = 11.0) {
                NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &NSString::from_str(symbol),
                    Some(&title),
                )
            } else {
                None
            };
            if let Some(image) = image {
                button.setTitle(&NSString::from_str(""));
                button.setImagePosition(NSCellImagePosition::ImageOnly);
                // SAFETY: AppKit font weight constants are process-lifetime immutable values.
                let weight = unsafe { NSFontWeightMedium };
                let config = NSImageSymbolConfiguration::configurationWithPointSize_weight(
                    if symbol == "xmark" { 11.5 } else { 13.0 },
                    weight,
                );
                let configured = image.imageWithSymbolConfiguration(&config);
                button.setImage(configured.as_deref().or(Some(&image)));
            } else {
                let glyph = if symbol == "xmark" {
                    "×".to_owned()
                } else {
                    title.to_string().chars().take(1).collect()
                };
                button.setTitle(&NSString::from_str(&glyph));
            }
        }
        unsafe {
            button.setTarget(Some(&button));
            button.setAction(Some(sel!(haloInvoke:)));
        }
        button
    }

    pub(crate) fn tint(&self, color: Option<&NSColor>) {
        if objc2::available!(macos = 10.14) {
            self.setContentTintColor(color);
        }
    }

    pub fn activate(&self) {
        // SAFETY: performClick dispatches to the control's own retained target state.
        unsafe { self.performClick(None) };
    }
}

pub(crate) fn attach(parent: &NSView, view: &NSView) {
    parent.addSubview(view);
}

pub(crate) fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(x, y),
        NSSize::new(width.max(0.0), height.max(0.0)),
    )
}

pub(crate) fn color(rgb: u32, alpha: f64) -> Retained<NSColor> {
    let channel = |shift: u32| f64::from((rgb >> shift) & 0xff_u32) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), alpha)
}

pub(crate) fn round_rect(frame: NSRect, radius: f64, rgb: u32, alpha: f64) {
    if frame.size.width > 0.0 && frame.size.height > 0.0 {
        color(rgb, alpha).setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(frame, radius, radius).fill();
    }
}

pub(crate) fn label(
    parent: &NSView,
    text: &str,
    frame: NSRect,
    size: f64,
    weight: NSFontWeight,
    rgb: u32,
    alignment: NSTextAlignment,
) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&NSString::from_str(text), parent.mtm());
    field.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    field.setTextColor(Some(&color(rgb, 1.0)));
    field.setAlignment(alignment);
    field.setFrame(frame);
    attach(parent, &field);
    field
}

pub(crate) fn clear(bounds: NSRect) {
    // Clear the backing store as the silhouette changes during in-place window resizing.
    if let Some(context) = NSGraphicsContext::currentContext() {
        context.saveGraphicsState();
        context.setCompositingOperation(objc2_app_kit::NSCompositingOperation::Copy);
        NSColor::clearColor().setFill();
        NSBezierPath::fillRect(bounds);
        context.restoreGraphicsState();
    }
}
