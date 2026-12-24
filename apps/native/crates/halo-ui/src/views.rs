use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAccessibility, NSButton, NSCellImagePosition, NSColor, NSControl, NSEvent, NSFont,
    NSFontWeight, NSFontWeightMedium, NSFontWeightSemibold, NSForegroundColorAttributeName,
    NSImage, NSImageSymbolConfiguration, NSResponder, NSTextAlignment, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{NSAttributedString, NSDictionary, NSObject, NSPoint, NSRect, NSString};

pub(crate) use halo_design::paint::{clear_rect as clear, color, fill_rounded as round_rect, rect};

use crate::Pointer;

type Paint = Box<dyn Fn(NSRect)>;
type DragHandler = Rc<dyn Fn(crate::shelf::DragEvent)>;

pub(crate) struct CanvasState {
    paint: RefCell<Option<Paint>>,
    pointer: Option<Rc<dyn Fn(Pointer)>>,
    drag: RefCell<Option<DragHandler>>,
    passthrough: bool,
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

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> *mut NSView {
            if self.ivars().passthrough {
                return std::ptr::null_mut();
            }
            // SAFETY: Forward normal hit-testing to NSView.
            unsafe { msg_send![super(self), hitTest: point] }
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

        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: *const objc2::runtime::AnyObject) -> usize {
            let Some(handler) = self.ivars().drag.borrow().clone() else {
                return crate::shelf::drag_operation_for_drop(false);
            };
            // SAFETY: AppKit passes a live id<NSDraggingInfo> for the drag callback duration.
            let paths = unsafe { crate::shelf::extract_file_urls_raw(sender) };
            let ok = !paths.is_empty();
            if ok {
                handler(crate::shelf::DragEvent::Entered);
            }
            crate::shelf::drag_operation_for_drop(ok)
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, sender: *const objc2::runtime::AnyObject) -> usize {
            let Some(_handler) = self.ivars().drag.borrow().as_ref() else {
                return crate::shelf::drag_operation_for_drop(false);
            };
            // SAFETY: AppKit passes a live id<NSDraggingInfo> for the drag callback duration.
            let paths = unsafe { crate::shelf::extract_file_urls_raw(sender) };
            crate::shelf::drag_operation_for_drop(!paths.is_empty())
        }

        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _sender: *const objc2::runtime::AnyObject) {
            if let Some(handler) = self.ivars().drag.borrow().clone() {
                handler(crate::shelf::DragEvent::Exited);
            }
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, sender: *const objc2::runtime::AnyObject) -> bool {
            let Some(handler) = self.ivars().drag.borrow().clone() else {
                return false.into();
            };
            // SAFETY: AppKit passes a live id<NSDraggingInfo> for the drag callback duration.
            let paths = unsafe { crate::shelf::extract_file_urls_raw(sender) };
            if paths.is_empty() {
                false
            } else {
                handler(crate::shelf::DragEvent::Dropped(paths));
                true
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
        Self::build(mtm, bounds, pointer, false)
    }

    pub(crate) fn overlay(mtm: MainThreadMarker, bounds: NSRect) -> Retained<Self> {
        Self::build(mtm, bounds, None, true)
    }

    fn build(
        mtm: MainThreadMarker,
        bounds: NSRect,
        pointer: Option<Rc<dyn Fn(Pointer)>>,
        passthrough: bool,
    ) -> Retained<Self> {
        let tracking = pointer.is_some();
        let this = Self::alloc(mtm).set_ivars(CanvasState {
            paint: RefCell::default(),
            pointer,
            drag: RefCell::default(),
            passthrough,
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

    pub(crate) fn on_drag(&self, handler: Option<Rc<dyn Fn(crate::shelf::DragEvent)>>) {
        self.ivars().drag.replace(handler);
    }
}

pub struct ButtonState {
    action: Box<dyn Fn()>,
    label: String,
    symbol: Option<String>,
    text_mode: Cell<bool>,
    tab_state: Cell<Option<(bool, bool, u32)>>,
    hovered: Cell<bool>,
    hover_pill: Cell<bool>,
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

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            if self.ivars().hover_pill.get() && self.ivars().hovered.get() && self.isEnabled() {
                let bounds = self.bounds();
                round_rect(
                    bounds,
                    bounds.size.height / 2.0,
                    halo_design::tokens::BORDER_RGB,
                    0.09,
                );
            }
            // SAFETY: Forward normal button title/image rendering to NSButton.
            unsafe {
                let _: () = msg_send![super(self), drawRect: dirty];
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hovered.set(true);
            if self.ivars().hover_pill.get() {
                NSView::setNeedsDisplay(self, true);
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            if self.ivars().hover_pill.get() {
                NSView::setNeedsDisplay(self, true);
            }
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
            label: title.to_owned(),
            symbol: symbol.map(str::to_owned),
            text_mode: Cell::new(symbol.is_none()),
            tab_state: Cell::new(None),
            hovered: Cell::new(false),
            hover_pill: Cell::new(false),
        });
        // SAFETY: NSButton's designated initializer and a target kept alive by the control itself.
        let button: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        // SAFETY: NSView owns the tracking area and is its owner until detachment.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(&button),
                None,
            )
        };
        button.addTrackingArea(&area);
        let title_ns = NSString::from_str(title);
        button.setTitle(&title_ns);
        button.setAccessibilityLabel(Some(&title_ns));
        button.setToolTip(Some(&title_ns));
        if symbol.is_some() {
            button.apply_symbol_mode();
        }
        unsafe {
            button.setTarget(Some(&button));
            button.setAction(Some(sel!(haloInvoke:)));
        }
        button
    }

    /// Switch a tab button cleanly between 2A text-pill mode (wide) and compact SF Symbol mode (narrow).
    pub(crate) fn set_tab_presentation(&self, show_text: bool, selected: bool, ink_rgb: u32) {
        let next = Some((show_text, selected, ink_rgb));
        if self.ivars().tab_state.get() == next {
            return;
        }
        self.ivars().tab_state.set(next);
        self.setBordered(false);
        self.setAlignment(NSTextAlignment::Center);
        if show_text {
            self.ivars().text_mode.set(true);
            self.setImage(None);
            self.setImagePosition(NSCellImagePosition::NoImage);
            // SAFETY: AppKit font weight constants are process-lifetime immutable values.
            let weight = unsafe {
                if selected {
                    NSFontWeightSemibold
                } else {
                    NSFontWeightMedium
                }
            };
            let font = NSFont::systemFontOfSize_weight(12.5, weight);
            let fg = color(ink_rgb, 1.0);
            let attrs = NSDictionary::from_slices(
                // SAFETY: AppKit attribute keys expect NSFont and NSColor values.
                &[unsafe { objc2_app_kit::NSFontAttributeName }, unsafe {
                    NSForegroundColorAttributeName
                }],
                &[&***font, &***fg],
            );
            let title_ns = NSString::from_str(&self.ivars().label);
            // SAFETY: Cocoa attributed string with validated attribute dictionary.
            let styled = unsafe {
                NSAttributedString::initWithString_attributes(
                    NSAttributedString::alloc(),
                    &title_ns,
                    Some(&attrs),
                )
            };
            self.setAttributedTitle(&styled);
        } else {
            if self.ivars().text_mode.replace(false) {
                self.apply_symbol_mode();
            }
            self.tint(Some(&color(ink_rgb, 1.0)));
        }
    }

    fn apply_symbol_mode(&self) {
        let Some(symbol) = self.ivars().symbol.as_deref() else {
            return;
        };
        let title_ns = NSString::from_str(&self.ivars().label);
        self.setBordered(false);
        let image = if objc2::available!(macos = 11.0) {
            NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(symbol),
                Some(&title_ns),
            )
        } else {
            None
        };
        if let Some(image) = image {
            self.setTitle(&NSString::from_str(""));
            self.setImagePosition(NSCellImagePosition::ImageOnly);
            // SAFETY: AppKit font weight constants are process-lifetime immutable values.
            let weight = unsafe { NSFontWeightMedium };
            let config = NSImageSymbolConfiguration::configurationWithPointSize_weight(
                if symbol == "xmark" { 11.5 } else { 13.0 },
                weight,
            );
            let configured = image.imageWithSymbolConfiguration(&config);
            self.setImage(configured.as_deref().or(Some(&image)));
        } else {
            let glyph = if symbol == "xmark" {
                "×".to_owned()
            } else {
                self.ivars().label.chars().take(1).collect()
            };
            self.setTitle(&NSString::from_str(&glyph));
        }
    }

    pub(crate) fn tint(&self, color: Option<&NSColor>) {
        if objc2::available!(macos = 10.14) {
            self.setContentTintColor(color);
        }
    }

    pub(crate) fn set_hover_pill(&self, enabled: bool) {
        if self.ivars().hover_pill.replace(enabled) != enabled {
            NSView::setNeedsDisplay(self, true);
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
