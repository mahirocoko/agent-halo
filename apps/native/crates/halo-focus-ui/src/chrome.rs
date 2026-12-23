use std::cell::Cell;

use halo_focus::TimerStatus;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityStaticTextRole, NSBezierPath, NSTextAlignment, NSTextField,
    NSView,
};
use objc2_foundation::{NSRect, NSString};

use crate::native::{ACCENT, ACCENT_INK, Canvas, color, label, note, place_note, rect, round_rect};

#[derive(Clone, Copy, Eq, PartialEq)]
enum BadgeTone {
    Ready,
    Running,
    Paused,
    Complete,
}

fn accessible_text(field: &NSTextField, id: &str) {
    // SAFETY: AppKit's static-text accessibility role is a process-lifetime constant.
    field.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
    field.setAccessibilityElement(true);
    field.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
}

fn set_text(field: &NSTextField, text: &str) -> bool {
    let text = NSString::from_str(text);
    if field.stringValue() == text {
        return false;
    }
    field.setStringValue(&text);
    // SAFETY: The value of an accessibility static-text element is an NSString.
    unsafe { field.setAccessibilityValue(Some(&text)) };
    true
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloFocusStatusBadge"]
    #[ivars = Cell<BadgeTone>]
    struct BadgeView;

    impl BadgeView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let tone = self.ivars().get();
            let (width, height) = (self.bounds().size.width, self.bounds().size.height);
            let (fill, alpha, radius) = match tone {
                BadgeTone::Ready => (ACCENT_INK, 0.34, height / 2.0),
                BadgeTone::Running => (ACCENT, 1.0, height / 2.0),
                BadgeTone::Paused => (ACCENT_INK, 1.0, height / 2.0),
                BadgeTone::Complete => (ACCENT_INK, 1.0, 3.0),
            };
            round_rect(self.bounds(), radius, fill, alpha);
            if tone == BadgeTone::Running || width < 5.0 {
                return;
            }
            let outline = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                rect(0.5, 0.5, width - 1.0, height - 1.0),
                radius - 0.5, radius - 0.5,
            );
            outline.setLineWidth(1.0);
            if tone == BadgeTone::Paused {
                let dash = [2.0, 2.0];
                // SAFETY: The two CGFloat dash lengths are valid for the duration of the call.
                unsafe { outline.setLineDash_count_phase(dash.as_ptr(), 2, 0.0) };
            }
            color(ACCENT, if tone == BadgeTone::Ready { 0.18 } else { 1.0 }).setStroke();
            outline.stroke();
            if tone == BadgeTone::Complete {
                NSBezierPath::strokeRect(rect(2.5, 2.5, width - 5.0, height - 5.0));
            }
        }
    }
);

pub(crate) struct StatusBadge {
    view: Retained<BadgeView>,
    text: Retained<NSTextField>,
}

impl StatusBadge {
    pub(crate) fn new(parent: &NSView, id: &str) -> Self {
        let view = BadgeView::alloc(parent.mtm()).set_ivars(Cell::new(BadgeTone::Ready));
        // SAFETY: NSView's designated initializer.
        let view: Retained<BadgeView> =
            unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] };
        let text = label(&view, "", 10.0, true, ACCENT);
        text.setAlignment(NSTextAlignment::Center);
        accessible_text(&text, id);
        view.setHidden(true);
        parent.addSubview(&view);
        Self { view, text }
    }

    pub(crate) fn update(&self, status: TimerStatus, completion: Option<&str>) -> bool {
        let (tone, title) = match status {
            TimerStatus::Idle => completion.map_or((BadgeTone::Ready, "Ready"), |title| {
                (BadgeTone::Complete, title)
            }),
            TimerStatus::Running => (BadgeTone::Running, "Running"),
            TimerStatus::Paused => (BadgeTone::Paused, "Paused"),
        };
        let changed = set_text(&self.text, title);
        self.view.setHidden(false);
        if self.view.ivars().replace(tone) != tone {
            let ink = if tone == BadgeTone::Running {
                ACCENT_INK
            } else {
                ACCENT
            };
            self.text.setTextColor(Some(&color(ink, 1.0)));
            self.view.setNeedsDisplay(true);
        }
        changed
    }

    pub(crate) fn place(&self, right: f64, y: f64, capacity: f64) -> f64 {
        let width = if self.view.isHidden() {
            0.0
        } else {
            self.text
                .cell()
                .map_or(0.0, |cell| cell.cellSize().width + 12.0)
                .ceil()
                .min(capacity)
        };
        self.view.setFrame(rect(right - width, y, width, 19.0));
        self.text.setFrame(rect(4.0, 1.0, width - 8.0, 16.0));
        right - width
    }
}

pub(crate) struct ErrorNotice {
    view: Retained<Canvas>,
    text: Retained<NSTextField>,
}

impl ErrorNotice {
    pub(crate) fn new(parent: &NSView) -> Self {
        let view = Canvas::new(parent.mtm(), Some(ACCENT), 7.0);
        let text = note(&view);
        text.setTextColor(Some(&color(ACCENT_INK, 1.0)));
        accessible_text(&text, "focus-pomodoro-notification");
        view.setHidden(true);
        parent.addSubview(&view);
        Self { view, text }
    }

    pub(crate) fn update(&self, message: Option<&str>) -> bool {
        let text_changed = set_text(&self.text, message.unwrap_or(""));
        let changed = self.view.isHidden() != message.is_none() || text_changed;
        self.view.setHidden(message.is_none());
        changed
    }

    pub(crate) fn layout(&self, width: f64, y: f64) -> f64 {
        if self.view.isHidden() {
            return y;
        }
        let height = place_note(&self.text, width - 14.0, 5.0) + 5.0;
        let mut frame = self.text.frame();
        frame.origin.x = 7.0;
        self.text.setFrame(frame);
        self.view.setFrame(rect(0.0, y, width, height));
        y + height
    }
}
