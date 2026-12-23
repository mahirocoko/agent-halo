use std::cell::Cell;

use halo_design::{paint, tokens};
use halo_focus::{PomodoroPhase, TimerStatus};
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityStaticTextRole, NSFont, NSFontWeightBold, NSTextAlignment,
    NSTextField, NSView,
};
use objc2_foundation::{NSRect, NSString};

use crate::native::{Canvas, color, label, note, place_note, rect, round_rect};

#[derive(Clone, Copy, Eq, PartialEq)]
enum BadgeTone {
    Ready,
    Running,
    Paused,
    Complete,
}

impl BadgeTone {
    fn dot_rgb(self) -> Option<u32> {
        match self {
            Self::Ready => None,
            Self::Running => Some(tokens::STATUS_HEALTHY),
            Self::Paused => Some(tokens::STATUS_WARNING),
            Self::Complete => Some(tokens::ACCENT_ANTIGRAVITY),
        }
    }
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
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let tone = self.ivars().get();
            let bounds = self.bounds();
            let (fill, alpha) = match tone {
                BadgeTone::Ready => (tokens::PILL_DARK_BG, 0.90),
                BadgeTone::Running => (tokens::STATUS_HEALTHY, 0.14),
                BadgeTone::Paused => (tokens::STATUS_WARNING, 0.14),
                BadgeTone::Complete => (tokens::ACCENT_ANTIGRAVITY, 0.18),
            };
            paint::draw_dark_pill(bounds, fill, alpha);
            if let Some(dot) = tone.dot_rgb()
                && bounds.size.width > 20.0
            {
                let d = 5.5;
                round_rect(
                    rect(8.0, (bounds.size.height - d) / 2.0, d, d),
                    d / 2.0,
                    dot,
                    0.98,
                );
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
        let text = label(&view, "", 10.5, true, tokens::INK_SECONDARY);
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
            let ink = match tone {
                BadgeTone::Ready => tokens::INK_SECONDARY,
                BadgeTone::Running | BadgeTone::Paused | BadgeTone::Complete => tokens::INK_PRIMARY,
            };
            self.text.setTextColor(Some(&color(ink, 0.94)));
            self.view.setNeedsDisplay(true);
        }
        changed
    }

    pub(crate) fn measured_width(&self, capacity: f64) -> f64 {
        if self.view.isHidden() {
            return 0.0;
        }
        let dot_space = if self.view.ivars().get().dot_rgb().is_some() {
            12.0
        } else {
            0.0
        };
        self.text
            .cell()
            .map_or(0.0, |cell| cell.cellSize().width + 18.0 + dot_space)
            .ceil()
            .min(capacity)
    }

    pub(crate) fn place_leading(&self, x: f64, y: f64, max_width: f64) -> f64 {
        let width = self.measured_width(max_width);
        let height = 20.0;
        let has_dot = self.view.ivars().get().dot_rgb().is_some();
        self.view.setFrame(rect(x, y, width, height));
        let left = if has_dot { 16.0 } else { 6.0 };
        self.text
            .setFrame(rect(left, 2.0, (width - left - 6.0).max(0.0), 16.0));
        width
    }

    pub(crate) fn place_centered(&self, center_x: f64, y: f64, max_width: f64) {
        let width = self.measured_width(max_width);
        self.place_leading(center_x - width / 2.0, y, max_width);
    }

    pub(crate) fn place_trailing(&self, right_x: f64, y: f64, max_width: f64) {
        let width = self.measured_width(max_width);
        self.place_leading(right_x - width, y, max_width);
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct PhaseState {
    is_break: bool,
    status: TimerStatus,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloFocusPhaseBadge"]
    #[ivars = Cell<PhaseState>]
    struct PhaseBadgeView;

    impl PhaseBadgeView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let state = self.ivars().get();
            let bounds = self.bounds();
            let fill = if state.is_break {
                tokens::ACTION_MINT_BG
            } else {
                tokens::ACTION_AMBER_BG
            };
            paint::draw_dark_pill(bounds, fill, 0.98);
            let dot = match state.status {
                TimerStatus::Idle => None,
                TimerStatus::Running => Some(if state.is_break {
                    tokens::ACCENT_STOPWATCH
                } else {
                    tokens::INK_PRIMARY
                }),
                TimerStatus::Paused => Some(0xfde68a),
            };
            if let Some(dot_rgb) = dot
                && bounds.size.width > 24.0
            {
                let d = 5.5;
                round_rect(
                    rect(8.5, (bounds.size.height - d) / 2.0, d, d),
                    d / 2.0,
                    dot_rgb,
                    0.96,
                );
            }
        }
    }
);

pub(crate) struct PhaseBadge {
    view: Retained<PhaseBadgeView>,
    text: Retained<NSTextField>,
}

impl PhaseBadge {
    pub(crate) fn new(parent: &NSView, id: &str) -> Self {
        let view = PhaseBadgeView::alloc(parent.mtm()).set_ivars(Cell::new(PhaseState {
            is_break: false,
            status: TimerStatus::Idle,
        }));
        // SAFETY: NSView's designated initializer.
        let view: Retained<PhaseBadgeView> =
            unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] };
        let text = label(&view, "Focus", 11.0, true, tokens::INK_PRIMARY);
        // SAFETY: AppKit's font weight is a process-lifetime constant.
        text.setFont(Some(&NSFont::systemFontOfSize_weight(11.0, unsafe {
            NSFontWeightBold
        })));
        text.setAlignment(NSTextAlignment::Center);
        accessible_text(&text, id);
        parent.addSubview(&view);
        Self { view, text }
    }

    pub(crate) fn update(&self, phase: PomodoroPhase, status: TimerStatus) -> bool {
        let changed = set_text(&self.text, phase.label());
        let next = PhaseState {
            is_break: phase != PomodoroPhase::Focus,
            status,
        };
        if self.view.ivars().replace(next) != next {
            self.view.setNeedsDisplay(true);
            return true;
        }
        changed
    }

    pub(crate) fn place(&self, x: f64, y: f64, max_width: f64) -> f64 {
        let has_dot = self.view.ivars().get().status != TimerStatus::Idle;
        let dot_space = if has_dot { 11.0 } else { 0.0 };
        let width = self
            .text
            .cell()
            .map_or(52.0, |cell| cell.cellSize().width + 18.0 + dot_space)
            .ceil()
            .min(max_width.max(32.0));
        let height = 22.0;
        self.view.setFrame(rect(x, y, width, height));
        let left = if has_dot { 16.5 } else { 6.0 };
        self.text
            .setFrame(rect(left, 3.0, (width - left - 6.0).max(0.0), 16.0));
        width
    }
}

pub(crate) struct ErrorNotice {
    view: Retained<Canvas>,
    text: Retained<NSTextField>,
}

impl ErrorNotice {
    pub(crate) fn new(parent: &NSView) -> Self {
        let view = Canvas::callout(
            parent.mtm(),
            tokens::STATUS_DANGER,
            0.14,
            tokens::STATUS_DANGER,
            0.38,
            tokens::RADIUS_WELL,
        );
        let text = note(&view);
        text.setTextColor(Some(&color(0xfca5a5, 1.0)));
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
