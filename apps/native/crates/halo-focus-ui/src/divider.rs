use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityOrientation, NSAccessibilitySplitterRole, NSControl, NSCursor,
    NSEvent, NSEventModifierFlags, NSResponder, NSView,
};
use objc2_foundation::{NSNumber, NSRect, NSString};

use crate::native::{rect, round_rect};

pub(crate) const DEFAULT_RATIOS: [f64; 3] = [0.40, 0.32, 0.28];
pub(crate) const DIVIDER_WIDTH: f64 = 12.0;
const MIN_WIDTHS: [f64; 3] = [166.0, 144.0, 120.0];
const STEP: f64 = 16.0;

pub(crate) fn normalize(ratios: [f64; 3]) -> [f64; 3] {
    let sum: f64 = ratios.iter().sum();
    if ratios
        .iter()
        .any(|ratio| !ratio.is_finite() || *ratio <= 0.04)
        || (sum - 1.0).abs() > 0.1
    {
        DEFAULT_RATIOS
    } else {
        ratios.map(|ratio| ratio / sum)
    }
}

pub(crate) struct ColumnWidths {
    pub(crate) widths: [f64; 3],
    minimums: [f64; 3],
    available: f64,
}

impl ColumnWidths {
    pub(crate) fn new(viewport: f64, ratios: [f64; 3]) -> Self {
        let available = viewport - 2.0 * DIVIDER_WIDTH;
        // Widths saved from large displays still have to satisfy the legacy ratio floor.
        let minimums = MIN_WIDTHS.map(|min| min.max(available * 0.041));
        let mut widths = [0.0; 3];
        let mut remaining = available;
        let mut free_weight: f64 = ratios.iter().sum();

        // Pin undersized cards one at a time and distribute the remaining
        // width proportionally among the unpinned cards.
        while let Some(index) = (0..3).find(|&index| {
            widths[index] == 0.0 && remaining * ratios[index] / free_weight < minimums[index]
        }) {
            widths[index] = minimums[index];
            remaining -= minimums[index];
            free_weight -= ratios[index];
        }
        for (index, width) in widths.iter_mut().enumerate() {
            if *width == 0.0 {
                *width = remaining * ratios[index] / free_weight;
            }
        }
        Self {
            widths,
            minimums,
            available,
        }
    }

    pub(crate) fn bounds(&self, divider: usize) -> (f64, f64) {
        let min = self.minimums[divider];
        let max = self.widths[divider] + self.widths[divider + 1] - self.minimums[divider + 1];
        (min, max.max(min))
    }

    pub(crate) fn shifted(&self, divider: usize, dx: f64) -> Option<[f64; 3]> {
        let (min, max) = self.bounds(divider);
        let mut widths = self.widths;
        let start = widths[divider];
        let next = (start + dx).clamp(min, max);
        if (next - start).abs() < 0.01 {
            return None;
        }
        widths[divider] = next;
        widths[divider + 1] += start - next;
        Some(widths.map(|width| width / self.available))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DividerEvent {
    Begin(f64),
    Drag(f64),
    End(f64),
    Nudge(f64),
    Reset,
}

pub(crate) type DividerAction = Box<dyn Fn(DividerEvent) -> bool>;

define_class!(
    #[unsafe(super(NSControl))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloFocusDivider"]
    #[ivars = DividerAction]
    pub(crate) struct Divider;

    impl Divider {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool { self.isEnabled() }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool { true }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            NSView::setNeedsDisplay(self, true);
            self.isEnabled()
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            NSView::setNeedsDisplay(self, true);
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let size = self.bounds().size;
            let focused = self.window().is_some_and(|window| {
                window.firstResponder().is_some_and(|first| {
                    let responder: &NSResponder = self;
                    std::ptr::eq(&*first, responder)
                })
            });
            let center = size.width / 2.0;
            let height = 28.0_f64.min(size.height);
            let y = (size.height - height) / 2.0;
            if focused {
                round_rect(rect(center - 4.0, y - 4.0, 8.0, height + 8.0), 4.0, 0x414141, 1.0);
            }
            let grip = if focused { 0xf2f2f2 } else { 0x949494 };
            round_rect(rect(center - 2.0, y, 4.0, height), 2.0, grip, 1.0);
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let cursor = if objc2::available!(macos = 15.0) {
                NSCursor::columnResizeCursor()
            } else {
                #[allow(deprecated)]
                NSCursor::resizeLeftRightCursor()
            };
            self.addCursorRect_cursor(self.bounds(), &cursor);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let action = if event.clickCount() == 2 {
                DividerEvent::Reset
            } else {
                DividerEvent::Begin(event.locationInWindow().x)
            };
            self.send(action);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.send(DividerEvent::Drag(event.locationInWindow().x));
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.send(DividerEvent::End(event.locationInWindow().x));
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let shortcut = event.modifierFlags().intersects(
                NSEventModifierFlags::Command | NSEventModifierFlags::Control | NSEventModifierFlags::Option,
            );
            let action = match event.keyCode() {
                123 if !shortcut => Some(DividerEvent::Nudge(-STEP)),
                124 if !shortcut => Some(DividerEvent::Nudge(STEP)),
                115 if !shortcut => Some(DividerEvent::Reset),
                _ => None,
            };
            if let Some(action) = action {
                self.send(action);
            } else {
                // SAFETY: Pass unhandled main-thread key events to NSControl.
                unsafe { msg_send![super(self), keyDown: event] }
            }
        }

        #[unsafe(method(accessibilityPerformIncrement))]
        fn accessibility_increment(&self) -> bool { self.send(DividerEvent::Nudge(STEP)) }

        #[unsafe(method(accessibilityPerformDecrement))]
        fn accessibility_decrement(&self) -> bool { self.send(DividerEvent::Nudge(-STEP)) }
    }
);

impl Divider {
    pub(crate) fn new(
        mtm: MainThreadMarker,
        index: usize,
        action: DividerAction,
    ) -> Retained<Self> {
        let divider = Self::alloc(mtm).set_ivars(action);
        // SAFETY: NSControl inherits NSView's designated initializer.
        let divider: Retained<Self> =
            unsafe { msg_send![super(divider), initWithFrame: NSRect::ZERO] };
        let label = ["Resize Pomodoro and Stopwatch", "Resize Stopwatch and Move"][index];
        let help = NSString::from_str(
            "Drag or use the arrow keys to resize. Double-click or press Home to restore default widths.",
        );
        divider.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
            "focus-divider-{index}"
        ))));
        // SAFETY: AppKit's standard splitter role is a process-lifetime constant.
        divider.setAccessibilityRole(Some(unsafe { NSAccessibilitySplitterRole }));
        divider.setAccessibilityOrientation(NSAccessibilityOrientation::Vertical);
        divider.setAccessibilityLabel(Some(&NSString::from_str(label)));
        divider.setAccessibilityHelp(Some(&help));
        divider.setAccessibilityElement(true);
        divider.setToolTip(Some(&NSString::from_str(label)));
        divider.setHidden(true);
        divider
    }

    fn send(&self, event: DividerEvent) -> bool {
        self.isEnabled() && !self.isHiddenOrHasHiddenAncestor() && (self.ivars())(event)
    }

    pub(crate) fn place(&self, x: f64, height: f64, index: usize, columns: &ColumnWidths) {
        self.setFrame(rect(x, 0.0, DIVIDER_WIDTH, height));
        let (min, max) = columns.bounds(index);
        // SAFETY: The accessibility splitter accepts NSNumber values in points.
        unsafe {
            self.setAccessibilityMinValue(Some(&NSNumber::new_f64(min.round())));
            self.setAccessibilityMaxValue(Some(&NSNumber::new_f64(max.round())));
            self.setAccessibilityValue(Some(&NSNumber::new_f64(columns.widths[index].round())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ColumnWidths, DEFAULT_RATIOS, normalize};

    #[test]
    fn legacy_ratios_normalize_and_invalid_input_uses_defaults() {
        assert_eq!(normalize([0.42, 0.29, 0.29]), [0.42, 0.29, 0.29]);
        assert_eq!(normalize([f64::NAN, 0.25, 0.75]), DEFAULT_RATIOS);
        assert_eq!(normalize([0.04, 0.46, 0.50]), DEFAULT_RATIOS);
        assert_eq!(normalize([0.8, 0.4, 0.2]), DEFAULT_RATIOS);
    }

    #[test]
    fn divider_conserves_width_and_clamps_the_adjacent_cards() {
        for viewport in [490.0, 720.0, 4000.0] {
            for ratios in [DEFAULT_RATIOS, [0.90, 0.05, 0.05], [0.05, 0.05, 0.90]] {
                let columns = ColumnWidths::new(viewport, ratios);
                assert!((columns.widths.iter().sum::<f64>() - columns.available).abs() < 0.001);
                for index in 0..2 {
                    for dx in [-1000.0, 1000.0] {
                        if let Some(changed) = columns.shifted(index, dx) {
                            let rendered = ColumnWidths::new(viewport, changed);
                            let other = (index + 2) % 3;
                            assert!((rendered.widths[other] - columns.widths[other]).abs() < 0.001);
                            assert!(changed.iter().all(|ratio| *ratio > 0.04));
                            for (width, min) in rendered.widths.iter().zip(columns.minimums) {
                                assert!(*width >= min - 0.001);
                            }
                        }
                    }
                }
            }
        }
    }
}
