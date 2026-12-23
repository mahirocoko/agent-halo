use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSButton, NSColor, NSControl, NSControlStateValueOff, NSControlStateValueOn,
    NSFont, NSFontWeightSemibold, NSPopUpButton, NSResponder, NSSegmentSwitchTracking,
    NSSegmentedControl, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString};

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
    pub(super) struct FlippedView;

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }
    }
);

impl FlippedView {
    pub(super) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: NSView's designated initializer.
        unsafe { msg_send![super(Self::alloc(mtm).set_ivars(())), initWithFrame: NSRect::ZERO] }
    }
}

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
        // SAFETY: The target is installed by Control::new before dispatch is possible.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(&NSString::from_str(title), None, None, mtm)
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
        // SAFETY: The target is installed by Control::new before dispatch is possible.
        let button = unsafe {
            NSButton::checkboxWithTitle_target_action(&NSString::from_str(title), None, None, mtm)
        };
        button.setState(if checked {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        let width = button.intrinsicContentSize().width + 8.0;
        Self::new(
            Retained::into_super(button),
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
        let width = popup.intrinsicContentSize().width.clamp(90.0, 255.0);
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
        let field = NSTextField::textFieldWithString(&NSString::from_str(value), mtm);
        field.setAlignment(NSTextAlignment::Right);
        if let Some(cell) = field.cell() {
            cell.setSendsActionOnEndEditing(true);
        }
        Self::new(
            Retained::into_super(field),
            id,
            label,
            60.0,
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
