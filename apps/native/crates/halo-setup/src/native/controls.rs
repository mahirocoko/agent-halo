use std::cell::RefCell;

use halo_design::{icons, paint as dp, tokens};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSAccessibilityCheckBoxRole, NSButton,
    NSButtonType, NSColor, NSControl, NSControlStateValueOff, NSControlStateValueOn,
    NSFocusRingType, NSFont, NSFontAttributeName, NSFontWeightSemibold,
    NSForegroundColorAttributeName, NSImageScaling, NSImageView, NSPopUpButton, NSResponder,
    NSSegmentSwitchTracking, NSSegmentedControl, NSStringDrawing, NSTextAlignment, NSTextField,
    NSView,
};
use objc2_foundation::{
    NSDictionary, NSNumber, NSObject, NSPoint, NSRect, NSSize, NSString, ns_string,
};

pub(super) use halo_design::paint::rect;

use super::paint::{Mark, ink, inset, inverse_ink, line, muted_ink, rounded};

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

const SECTION_LEFT_PAD: f64 = 10.0;
const SECTION_ICON_SIZE: f64 = 15.0;
const SECTION_ICON_GAP: f64 = 7.0;

#[derive(Clone, Copy)]
pub(super) enum ButtonStyle {
    Section,
    Choice,
    Secondary,
    Confirm,
    Cancel,
    Checkbox,
    Unavailable,
}

define_class!(
    #[unsafe(super(NSImageView, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupSidebarIcon"]
    struct SidebarIcon;

    impl SidebarIcon {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

struct ButtonIvars {
    style: ButtonStyle,
    icon: Option<Retained<SidebarIcon>>,
}

define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupButton"]
    #[ivars = ButtonIvars]
    struct StyledButton;

    impl StyledButton {
        #[unsafe(method(setState:))]
        fn set_state(&self, state: isize) {
            // SAFETY: Delegate state storage to NSButton before syncing the icon tint.
            unsafe {
                let _: () = msg_send![super(self), setState: state];
            }
            self.sync_icon_tint();
        }

        #[unsafe(method(resizeSubviewsWithOldSize:))]
        fn resize(&self, _old_size: NSSize) {
            self.layout_icon();
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let enabled = self.isEnabled();
            let selected = self.state() == NSControlStateValueOn;
            let pressed = self.isHighlighted();
            let style = self.ivars().style;
            if matches!(style, ButtonStyle::Checkbox) {
                let check = rect(4.5, (bounds.size.height - 15.0) / 2.0, 15.0, 15.0);
                let path = rounded(check, 4.0);
                let fill = if !selected {
                    dp::color(tokens::BORDER_RGB, 0.06)
                } else if enabled {
                    dp::color(tokens::ACTION_PRIMARY_BG, 1.0)
                } else {
                    dp::color(tokens::BORDER_RGB, 0.22)
                };
                fill.setFill();
                path.fill();
                dp::color(
                    tokens::BORDER_RGB,
                    if !enabled {
                        0.16
                    } else if selected || pressed {
                        0.90
                    } else {
                        0.32
                    },
                )
                .setStroke();
                path.setLineWidth(1.1);
                path.stroke();
                if selected {
                    let x = check.origin.x;
                    let y = bounds.size.height / 2.0;
                    let down = if self.isFlipped() { 1.0 } else { -1.0 };
                    line(
                        &[
                            NSPoint::new(x + 3.5, y),
                            NSPoint::new(x + 6.5, y + 3.0 * down),
                            NSPoint::new(x + 11.5, y - 3.0 * down),
                        ],
                        &inverse_ink(1.0),
                        1.7,
                    );
                }
                let title_ink = if enabled { ink(1.0) } else { muted_ink(0.60) };
                draw_title(&self.title(), bounds.size, Some(25.0), &title_ink, false);
                return;
            }

            let pill = inset(bounds, 1.0);
            let radius = pill.size.height / 2.0;
            let faded = matches!(style, ButtonStyle::Unavailable);
            if matches!(style, ButtonStyle::Confirm) {
                let fill = if pressed {
                    tokens::ACTION_DANGER_PRESSED
                } else {
                    tokens::ACTION_DANGER_BG
                };
                dp::fill_rounded(pill, radius, fill, 0.94);
                dp::stroke_rounded(pill, radius, tokens::STATUS_DANGER, 0.58, 1.0);
                draw_title(&self.title(), bounds.size, None, &ink(1.0), true);
                return;
            }
            if matches!(style, ButtonStyle::Section) {
                let leading = pill.origin.x
                    + SECTION_LEFT_PAD
                    + if self.ivars().icon.is_some() {
                        SECTION_ICON_SIZE + SECTION_ICON_GAP
                    } else {
                        0.0
                    };
                if selected {
                    dp::draw_tinted_capsule(
                        pill,
                        tokens::ACTION_BLUE_BG,
                        tokens::ACTION_BLUE_PRESSED,
                        pressed,
                    );
                    draw_title(&self.title(), bounds.size, Some(leading), &ink(1.0), true);
                } else {
                    if pressed {
                        dp::draw_dark_pill(pill, tokens::PILL_DARK_PRESSED, 0.96);
                    }
                    draw_title(
                        &self.title(),
                        bounds.size,
                        Some(leading),
                        &muted_ink(0.95),
                        false,
                    );
                }
                return;
            }
            if matches!(style, ButtonStyle::Choice) && selected {
                dp::draw_tinted_capsule(
                    pill,
                    tokens::ACTION_BLUE_BG,
                    tokens::ACTION_BLUE_PRESSED,
                    pressed,
                );
                draw_title(&self.title(), bounds.size, None, &ink(1.0), true);
                return;
            }

            let (fill, alpha) = if faded {
                (tokens::PILL_DARK_BG, 0.48)
            } else if pressed {
                (tokens::PILL_DARK_PRESSED, 0.96)
            } else {
                (tokens::PILL_DARK_BG, 0.96)
            };
            dp::draw_dark_pill(pill, fill, alpha);
            let text = if faded {
                muted_ink(0.60)
            } else if matches!(style, ButtonStyle::Choice) {
                muted_ink(0.95)
            } else {
                ink(1.0)
            };
            draw_title(
                &self.title(),
                bounds.size,
                None,
                &text,
                !faded && !matches!(style, ButtonStyle::Choice),
            );
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring(&self) {
            let pill = inset(self.bounds(), 1.0);
            rounded(pill, pill.size.height / 2.0).fill();
        }

        #[unsafe(method_id(accessibilityValue))]
        fn accessibility_value(&self) -> Option<Retained<AnyObject>> {
            if matches!(
                self.ivars().style,
                ButtonStyle::Checkbox | ButtonStyle::Section | ButtonStyle::Choice
            ) {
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
    fn new(
        mtm: MainThreadMarker,
        title: &str,
        style: ButtonStyle,
        symbol: Option<&str>,
    ) -> Retained<Self> {
        let icon = symbol.and_then(|name| {
            // SAFETY: AppKit font weights are process-lifetime constants.
            let image = icons::sf_symbol_image(name, 12.5, unsafe { NSFontWeightSemibold })?;
            // SAFETY: NSImageView's designated frame initializer.
            let view: Retained<SidebarIcon> =
                unsafe { msg_send![SidebarIcon::alloc(mtm), initWithFrame: NSRect::ZERO] };
            view.setImage(Some(&image));
            view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            view.setAccessibilityElement(false);
            Some(view)
        });
        // SAFETY: NSButton's designated frame initializer.
        let button: Retained<Self> = unsafe {
            msg_send![super(Self::alloc(mtm).set_ivars(ButtonIvars { style, icon })), initWithFrame: NSRect::ZERO]
        };
        if let Some(icon) = &button.ivars().icon {
            button.addSubview(icon);
        }
        button.layout_icon();
        button.sync_icon_tint();
        button.setTitle(&NSString::from_str(title));
        let button_type = match style {
            ButtonStyle::Checkbox => NSButtonType::Switch,
            ButtonStyle::Section | ButtonStyle::Choice => NSButtonType::PushOnPushOff,
            ButtonStyle::Secondary
            | ButtonStyle::Confirm
            | ButtonStyle::Cancel
            | ButtonStyle::Unavailable => NSButtonType::MomentaryPushIn,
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

    fn layout_icon(&self) {
        if let Some(icon) = &self.ivars().icon {
            let bounds = self.bounds();
            let pill = inset(bounds, 1.0);
            icon.setFrame(rect(
                pill.origin.x + SECTION_LEFT_PAD,
                (bounds.size.height - SECTION_ICON_SIZE) / 2.0,
                SECTION_ICON_SIZE,
                SECTION_ICON_SIZE,
            ));
        }
    }

    fn sync_icon_tint(&self) {
        if let Some(icon) = &self.ivars().icon
            && objc2::available!(macos = 10.14)
        {
            let tint = if self.state() == NSControlStateValueOn {
                ink(1.0)
            } else {
                muted_ink(0.95)
            };
            icon.setContentTintColor(Some(&tint));
        }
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
            dp::color(
                tokens::BORDER_RGB,
                if self.isEnabled() { 0.22 } else { 0.10 },
            )
            .setStroke();
            path.setLineWidth(1.0);
            path.stroke();
            let size = self.bounds().size;
            if size.width >= 64.0 && self.currentEditor().is_none() && self.stringValue().length() <= 3 {
                draw_title(ns_string!("%"), size, Some(size.width - 21.0), &muted_ink(0.85), false);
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
        let style = if enabled {
            ButtonStyle::Secondary
        } else {
            ButtonStyle::Unavailable
        };
        let button = StyledButton::new(mtm, title, style, None);
        let width = button.intrinsicContentSize().width + 18.0;
        Self::new(
            Retained::into_super(Retained::into_super(button)),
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
        let button = StyledButton::new(mtm, title, ButtonStyle::Checkbox, None);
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
        let button = StyledButton::new(mtm, title, style, None);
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

    pub(super) fn section_button(
        mtm: MainThreadMarker,
        id: &'static str,
        title: &str,
        label: &str,
        symbol: &str,
        invoke: impl Fn() + 'static,
    ) -> Self {
        let button = StyledButton::new(mtm, title, ButtonStyle::Section, Some(symbol));
        let width = button.intrinsicContentSize().width
            + SECTION_LEFT_PAD
            + SECTION_ICON_SIZE
            + SECTION_ICON_GAP
            + 12.0;
        Self::new(
            Retained::into_super(Retained::into_super(button)),
            id,
            label,
            width,
            true,
            move |_| invoke(),
        )
    }

    pub(super) fn toggle_button(
        mtm: MainThreadMarker,
        id: &'static str,
        title: &str,
        label: &str,
        enabled: bool,
        selected: bool,
        invoke: impl Fn() + 'static,
    ) -> Self {
        let button = StyledButton::new(mtm, title, ButtonStyle::Choice, None);
        button.setState(if selected {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        let width = button.intrinsicContentSize().width + 22.0;
        Self::new(
            Retained::into_super(Retained::into_super(button)),
            id,
            label,
            width,
            enabled,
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
        text.setTextColor(Some(&muted_ink(1.0)));
    } else {
        // SAFETY: The system font weight is an immutable AppKit constant.
        text.setFont(Some(&NSFont::systemFontOfSize_weight(size, unsafe {
            NSFontWeightSemibold
        })));
        text.setTextColor(Some(&ink(1.0)));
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
