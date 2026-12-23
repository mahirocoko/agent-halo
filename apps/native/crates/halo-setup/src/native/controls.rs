use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSAccessibilityCheckBoxRole, NSButton,
    NSButtonType, NSColor, NSControl, NSControlStateValueOff, NSControlStateValueOn,
    NSFocusRingType, NSFont, NSFontAttributeName, NSFontWeightSemibold,
    NSForegroundColorAttributeName, NSPopUpButton, NSResponder, NSSegmentSwitchTracking,
    NSSegmentedControl, NSStringDrawing, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{
    NSDictionary, NSNumber, NSObject, NSPoint, NSRect, NSSize, NSString, ns_string,
};

use super::paint::{Mark, ink, inset, line, paper, rounded};

pub(super) fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(x, y),
        NSSize::new(width.max(0.0), height.max(0.0)),
    )
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupFlippedView"]
    #[ivars = RefCell<Vec<Mark>>]
    pub(super) struct FlippedView;

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            for mark in self.ivars().borrow().iter() { mark.draw(); }
        }
    }
);

impl FlippedView {
    pub(super) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: NSView's designated initializer.
        unsafe {
            msg_send![super(Self::alloc(mtm).set_ivars(RefCell::default())), initWithFrame: NSRect::ZERO]
        }
    }

    pub(super) fn set_marks(&self, marks: Vec<Mark>) {
        if *self.ivars().borrow() != marks {
            self.ivars().replace(marks);
            self.setNeedsDisplay(true);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ButtonStyle {
    Section,
    Confirm,
    Cancel,
    Checkbox,
    Unavailable,
}

define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupButton"]
    #[ivars = ButtonStyle]
    struct StyledButton;

    impl StyledButton {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let enabled = self.isEnabled();
            let selected = self.state() == NSControlStateValueOn;
            let pressed = self.isHighlighted();
            let style = *self.ivars();
            if matches!(style, ButtonStyle::Checkbox) {
                let check = rect(4.5, (bounds.size.height - 15.0) / 2.0, 15.0, 15.0);
                let path = rounded(check, 4.0);
                let fill = if !selected { paper(0.46) } else if enabled { ink(1.0) } else { ink(0.38) };
                fill.setFill();
                path.fill();
                ink(if !enabled { 0.33 } else if pressed { 1.0 } else { 0.64 }).setStroke();
                path.setLineWidth(1.2);
                path.stroke();
                if selected {
                    let x = check.origin.x;
                    let y = bounds.size.height / 2.0;
                    let down = if self.isFlipped() { 1.0 } else { -1.0 };
                    line(&[NSPoint::new(x + 3.5, y), NSPoint::new(x + 6.5, y + 3.0 * down), NSPoint::new(x + 11.5, y - 3.0 * down)], &paper(1.0), 1.65);
                }
                draw_title(&self.title(), bounds.size, Some(25.0), &ink(if enabled { 1.0 } else { 0.58 }), false);
                return;
            }

            let primary = matches!(style, ButtonStyle::Confirm)
                || (matches!(style, ButtonStyle::Section) && selected);
            let path = rounded(inset(bounds, 1.0), 8.0);
            let faded = matches!(style, ButtonStyle::Unavailable);
            let fill = if primary { ink(if pressed { 0.82 } else { 1.0 }) }
                else if pressed { ink(0.15) }
                else if faded { paper(0.10) }
                else if matches!(style, ButtonStyle::Cancel) { paper(0.60) }
                else { paper(0.17) };
            fill.setFill();
            path.fill();
            if matches!(style, ButtonStyle::Cancel | ButtonStyle::Unavailable) {
                path.setLineWidth(1.0);
                ink(if faded { 0.23 } else { 0.40 }).setStroke();
                path.stroke();
            }
            let text = if primary { paper(1.0) } else { ink(if faded { 0.64 } else { 1.0 }) };
            draw_title(&self.title(), bounds.size, None, &text, !faded);
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring(&self) {
            rounded(inset(self.bounds(), 1.0), 8.0).fill();
        }

        #[unsafe(method_id(accessibilityValue))]
        fn accessibility_value(&self) -> Option<Retained<AnyObject>> {
            if matches!(self.ivars(), ButtonStyle::Checkbox | ButtonStyle::Section) {
                let value = NSNumber::numberWithBool(self.state() == NSControlStateValueOn);
                Some(Retained::into_super(Retained::into_super(Retained::into_super(value))))
            } else {
                // SAFETY: NSButton provides the standard value for momentary buttons.
                unsafe { msg_send![super(self), accessibilityValue] }
            }
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_press(&self) -> bool {
            let enabled = self.isEnabled();
            if enabled {
                // SAFETY: Invoke the same AppKit target/action as a pointer click.
                unsafe { self.performClick(None); }
            }
            enabled
        }
    }
);

impl StyledButton {
    fn new(mtm: MainThreadMarker, title: &str, style: ButtonStyle) -> Retained<Self> {
        // SAFETY: NSButton's designated frame initializer.
        let button: Retained<Self> = unsafe {
            msg_send![super(Self::alloc(mtm).set_ivars(style)), initWithFrame: NSRect::ZERO]
        };
        button.setTitle(&NSString::from_str(title));
        let button_type = match style {
            ButtonStyle::Checkbox => NSButtonType::Switch,
            ButtonStyle::Section => NSButtonType::PushOnPushOff,
            ButtonStyle::Confirm | ButtonStyle::Cancel | ButtonStyle::Unavailable => {
                NSButtonType::MomentaryPushIn
            }
        };
        button.setButtonType(button_type);
        button.setAccessibilityElement(true);
        // SAFETY: These are AppKit's immutable accessibility role constants.
        let role = unsafe {
            if matches!(style, ButtonStyle::Checkbox) {
                NSAccessibilityCheckBoxRole
            } else {
                NSAccessibilityButtonRole
            }
        };
        button.setAccessibilityRole(Some(role));
        button.setFocusRingType(NSFocusRingType::Exterior);
        button
    }
}

fn draw_title(
    title: &NSString,
    bounds: NSSize,
    leading: Option<f64>,
    color: &NSColor,
    emphasis: bool,
) {
    let font = if emphasis {
        // SAFETY: AppKit's system font weight has process lifetime.
        NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightSemibold })
    } else {
        NSFont::systemFontOfSize(13.0)
    };
    // SAFETY: These are AppKit's immutable keys with matching font and color values.
    unsafe {
        let attributes = NSDictionary::from_slices(
            &[NSFontAttributeName, NSForegroundColorAttributeName],
            &[&*font as &AnyObject, color as &AnyObject],
        );
        let size = title.sizeWithAttributes(Some(&attributes));
        let x = leading.unwrap_or((bounds.width - size.width).max(0.0) / 2.0);
        title.drawAtPoint_withAttributes(
            NSPoint::new(x, (bounds.height - size.height) / 2.0),
            Some(&attributes),
        );
    }
}

define_class!(
    #[unsafe(super(NSTextField, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupThresholdField"]
    struct ThresholdField;

    impl ThresholdField {
        #[unsafe(method(drawRect:))]
        fn draw(&self, dirty: NSRect) {
            // SAFETY: Preserve AppKit's text field drawing, including current editor state.
            unsafe { let _: () = msg_send![super(self), drawRect: dirty]; }
            let path = rounded(inset(self.bounds(), 0.75), 7.5);
            ink(if self.isEnabled() { 0.58 } else { 0.30 }).setStroke();
            path.setLineWidth(1.1);
            path.stroke();
            let size = self.bounds().size;
            if size.width >= 64.0 && self.currentEditor().is_none() && self.stringValue().length() <= 3 {
                draw_title(ns_string!("%"), size, Some(size.width - 21.0), &ink(0.58), false);
            }
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring(&self) {
            rounded(inset(self.bounds(), 1.0), 7.0).fill();
        }
    }
);

type Click = Box<dyn Fn(&AnyObject)>;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupTarget"]
    #[ivars = Click]
    struct Target;

    impl Target {
        #[unsafe(method(performSetupAction:))]
        fn perform(&self, sender: &AnyObject) {
            (self.ivars())(sender);
        }
    }
);

pub(super) struct Control {
    pub(super) view: Retained<NSControl>,
    pub(super) width: f64,
    pub(super) id: &'static str,
    _target: Retained<Target>,
}

impl Control {
    fn new(
        view: Retained<NSControl>,
        id: &'static str,
        label: &str,
        width: f64,
        enabled: bool,
        invoke: impl Fn(&AnyObject) + 'static,
    ) -> Self {
        // SAFETY: Target uses NSObject's initializer and is retained with its control.
        let target: Retained<Target> = unsafe {
            msg_send![
                super(Target::alloc(view.mtm()).set_ivars(Box::new(invoke))),
                init
            ]
        };
        unsafe {
            view.setTarget(Some(&target));
            view.setAction(Some(sel!(performSetupAction:)));
        }
        view.setAccessibilityLabel(Some(&NSString::from_str(label)));
        view.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
        view.setEnabled(enabled);
        Self {
            view,
            width,
            id,
            _target: target,
        }
    }

    pub(super) fn button(
        mtm: MainThreadMarker,
        id: &'static str,
        title: &str,
        label: &str,
        enabled: bool,
        invoke: impl Fn() + 'static,
    ) -> Self {
        let button = if enabled {
            // SAFETY: The target is installed by Control::new before dispatch is possible.
            unsafe {
                NSButton::buttonWithTitle_target_action(&NSString::from_str(title), None, None, mtm)
            }
        } else {
            Retained::into_super(StyledButton::new(mtm, title, ButtonStyle::Unavailable))
        };
        let width = button.intrinsicContentSize().width + 12.0;
        Self::new(
            Retained::into_super(button),
            id,
            label,
            width,
            enabled,
            move |_| invoke(),
        )
    }

    pub(super) fn checkbox(
        mtm: MainThreadMarker,
        id: &'static str,
        title: &str,
        label: &str,
        enabled: bool,
        checked: bool,
        invoke: impl Fn(bool) + 'static,
    ) -> Self {
        let button = StyledButton::new(mtm, title, ButtonStyle::Checkbox);
        button.setState(if checked {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        let width = button.intrinsicContentSize().width.max(54.0) + 4.0;
        Self::new(
            Retained::into_super(Retained::into_super(button)),
            id,
            label,
            width,
            enabled,
            move |sender| {
                if let Some(button) = sender.downcast_ref::<NSButton>() {
                    invoke(button.state() == NSControlStateValueOn);
                }
            },
        )
    }

    pub(super) fn styled_button(
        mtm: MainThreadMarker,
        id: &'static str,
        title: &str,
        label: &str,
        style: ButtonStyle,
        invoke: impl Fn() + 'static,
    ) -> Self {
        let button = StyledButton::new(mtm, title, style);
        let width = button.intrinsicContentSize().width + 16.0;
        Self::new(
            Retained::into_super(Retained::into_super(button)),
            id,
            label,
            width,
            true,
            move |_| invoke(),
        )
    }

    pub(super) fn segments(
        mtm: MainThreadMarker,
        id: &'static str,
        label: &str,
        choices: &[&str],
        selected: usize,
        invoke: impl Fn(usize) + 'static,
    ) -> Self {
        let control =
            NSSegmentedControl::initWithFrame(NSSegmentedControl::alloc(mtm), NSRect::ZERO);
        control.setTrackingMode(NSSegmentSwitchTracking::SelectOne);
        control.setSegmentCount(choices.len() as isize);
        for (index, choice) in choices.iter().enumerate() {
            control.setLabel_forSegment(&NSString::from_str(choice), index as isize);
        }
        control.setSelectedSegment(selected as isize);
        let width = control.intrinsicContentSize().width.max(110.0);
        Self::new(
            Retained::into_super(control),
            id,
            label,
            width,
            true,
            move |sender| {
                if let Some(control) = sender.downcast_ref::<NSSegmentedControl>()
                    && let Ok(index) = usize::try_from(control.selectedSegment())
                {
                    invoke(index);
                }
            },
        )
    }

    pub(super) fn popup(
        mtm: MainThreadMarker,
        id: &'static str,
        label: &str,
        choices: &[impl AsRef<str>],
        selected: usize,
        enabled: bool,
        invoke: impl Fn(usize) + 'static,
    ) -> Self {
        let popup =
            NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), NSRect::ZERO, false);
        for choice in choices {
            popup.addItemWithTitle(&NSString::from_str(choice.as_ref()));
        }
        if selected < choices.len() {
            popup.selectItemAtIndex(selected as isize);
        }
        let width = 166.0;
        Self::new(
            Retained::into_super(Retained::into_super(popup)),
            id,
            label,
            width,
            enabled,
            move |sender| {
                if let Some(popup) = sender.downcast_ref::<NSPopUpButton>()
                    && let Ok(index) = usize::try_from(popup.indexOfSelectedItem())
                {
                    invoke(index);
                }
            },
        )
    }

    pub(super) fn input(
        mtm: MainThreadMarker,
        id: &'static str,
        label: &str,
        value: &str,
        enabled: bool,
        invoke: impl Fn(String) + 'static,
    ) -> Self {
        // SAFETY: NSTextField's designated frame initializer.
        let field: Retained<ThresholdField> = unsafe {
            msg_send![super(ThresholdField::alloc(mtm).set_ivars(())), initWithFrame: NSRect::ZERO]
        };
        field.setStringValue(&NSString::from_str(value));
        field.setEditable(true);
        field.setSelectable(true);
        field.setBezeled(true);
        field.setDrawsBackground(true);
        field.setFocusRingType(NSFocusRingType::Exterior);
        field.setAlignment(NSTextAlignment::Center);
        if let Some(cell) = field.cell() {
            cell.setSendsActionOnEndEditing(true);
        }
        Self::new(
            Retained::into_super(Retained::into_super(field)),
            id,
            label,
            72.0,
            enabled,
            move |sender| {
                if let Some(field) = sender.downcast_ref::<NSTextField>() {
                    invoke(field.stringValue().to_string());
                }
            },
        )
    }
}

pub(super) fn label(mtm: MainThreadMarker, title: &str, kind: LabelKind) -> Retained<NSTextField> {
    let text = NSTextField::wrappingLabelWithString(&NSString::from_str(title), mtm);
    text.setMaximumNumberOfLines(0);
    if let Some(cell) = text.cell() {
        cell.setWraps(true);
    }
    let size = match kind {
        LabelKind::Heading => 17.0,
        LabelKind::Title => 13.0,
        LabelKind::Detail => 12.0,
    };
    if matches!(kind, LabelKind::Detail) {
        text.setFont(Some(&NSFont::systemFontOfSize(size)));
        text.setTextColor(Some(&NSColor::secondaryLabelColor()));
    } else {
        // SAFETY: The system font weight is an immutable AppKit constant.
        text.setFont(Some(&NSFont::systemFontOfSize_weight(size, unsafe {
            NSFontWeightSemibold
        })));
    }
    text
}

pub(super) enum LabelKind {
    Heading,
    Title,
    Detail,
}

pub(super) fn line_height(text: &NSTextField, width: f64) -> f64 {
    text.cell().map_or(18.0, |cell| {
        cell.cellSizeForBounds(rect(0.0, 0.0, width, 10_000.0))
            .height
            .ceil()
            .max(16.0)
    })
}
