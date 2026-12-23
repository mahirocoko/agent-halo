use std::cell::{Cell, RefCell};
use std::rc::Rc;

use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};
use halo_focus::{
    FocusAction, FocusController, StopwatchHistoryEntry, TimerStatus, format_stopwatch_elapsed,
    group_stopwatch_history,
};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSAccessibility, NSButton, NSControl, NSTextField};
use objc2_foundation::NSString;

use crate::FocusIntent;
use crate::chrome::StatusBadge;
use crate::native::{
    Callback, Canvas, Card, INK, MINT, MUTED, accessibility_group, aligned_label, button, caption,
    clock, destructive, fit_clock, heading, heading_icon, label, note, place_note, primary, rect,
    separator, value,
};

fn local_time(timestamp_ms: u64) -> Option<DateTime<Local>> {
    i64::try_from(timestamp_ms)
        .ok()
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .map(DateTime::into)
}

fn day_title(date: Option<NaiveDate>, today: Option<NaiveDate>) -> String {
    let Some(date) = date else {
        return "Unknown date".to_owned();
    };
    if today == Some(date) {
        "Today".to_owned()
    } else if today.and_then(|today| today.pred_opt()) == Some(date) {
        "Yesterday".to_owned()
    } else if today.is_some_and(|today| today.year() == date.year()) {
        date.format("%b %-d").to_string()
    } else {
        date.format("%b %-d, %Y").to_string()
    }
}

fn time_range(entry: &StopwatchHistoryEntry) -> String {
    let clock = |time| {
        local_time(time).map_or_else(
            || "—".to_owned(),
            |time| time.format("%-I:%M %p").to_string(),
        )
    };
    format!("{}–{}", clock(entry.started_at), clock(entry.ended_at))
}

struct HistoryRow {
    range: Retained<NSTextField>,
    duration: Retained<NSTextField>,
}

struct HistoryGroup {
    view: Retained<Canvas>,
    day: Retained<NSTextField>,
    total: Retained<NSTextField>,
    rows: Vec<HistoryRow>,
}

pub(crate) struct StopwatchCard {
    pub(crate) card: Card,
    icon: Retained<objc2_app_kit::NSImageView>,
    title: Retained<NSTextField>,
    status: StatusBadge,
    elapsed: Retained<NSTextField>,
    start: Retained<NSButton>,
    finish: Retained<NSButton>,
    discard: Retained<NSButton>,
    history_title: Retained<NSTextField>,
    history_separators: [Retained<Canvas>; 2],
    clear: Retained<NSButton>,
    empty: Retained<NSTextField>,
    groups: RefCell<Vec<HistoryGroup>>,
    history: RefCell<Vec<StopwatchHistoryEntry>>,
    calendar: Cell<Option<(NaiveDate, i32)>>,
    timer_status: Cell<TimerStatus>,
    discard_armed: Cell<bool>,
    clear_armed: Cell<bool>,
    action: Callback,
}

impl StopwatchCard {
    pub(crate) fn new(mtm: MainThreadMarker, action: Callback) -> Rc<Self> {
        Rc::new_cyclic(|owner: &std::rc::Weak<Self>| {
            let card = Card::new(mtm, "Stopwatch", MINT);
            let parent = &card.body;
            let icon = heading_icon(parent, "stopwatch");
            let title = heading(parent, "Stopwatch");
            let status = StatusBadge::new(parent, "focus-stopwatch-status");
            let elapsed = clock(parent, "focus-stopwatch-elapsed");
            elapsed.setAccessibilityLabel(Some(&NSString::from_str("Stopwatch elapsed time")));
            let start = button(parent, "focus-stopwatch-start", "Start", {
                let owner = owner.clone();
                move || {
                    if let Some(owner) = owner.upgrade() {
                        let action = if owner.timer_status.get() == TimerStatus::Running {
                            FocusAction::PauseStopwatch
                        } else {
                            FocusAction::StartStopwatch
                        };
                        (owner.action)(FocusIntent::Timer(action));
                    }
                }
            });
            primary(&start);
            let finish = button(parent, "focus-stopwatch-finish", "Finish", {
                let action = action.clone();
                move || action(FocusIntent::Timer(FocusAction::FinishStopwatch))
            });
            let discard = button(parent, "focus-stopwatch-discard", "Discard", {
                let owner = owner.clone();
                move || {
                    if let Some(owner) = owner.upgrade() {
                        let armed = owner.discard_armed.get();
                        owner.arm_discard(!armed);
                        if armed {
                            (owner.action)(FocusIntent::Timer(FocusAction::DiscardStopwatch));
                        }
                    }
                }
            });
            let history_title = label(parent, "History", 11.0, true, INK);
            let history_separators = std::array::from_fn(|_| separator(parent));
            let clear = button(parent, "focus-stopwatch-clear", "Clear history", {
                let owner = owner.clone();
                move || {
                    if let Some(owner) = owner.upgrade() {
                        let armed = owner.clear_armed.get();
                        owner.arm_clear(!armed);
                        if armed {
                            (owner.action)(FocusIntent::Timer(FocusAction::ClearStopwatchHistory));
                        }
                    }
                }
            });
            let empty = note(parent);
            empty.setHidden(true);
            for control in [&start, &finish, &discard, &clear] {
                control.setEnabled(false);
            }
            Self {
                card,
                icon,
                title,
                status,
                elapsed,
                start,
                finish,
                discard,
                history_title,
                history_separators,
                clear,
                empty,
                groups: RefCell::default(),
                history: RefCell::default(),
                calendar: Cell::new(None),
                timer_status: Cell::new(TimerStatus::Idle),
                discard_armed: Cell::new(false),
                clear_armed: Cell::new(false),
                action,
            }
        })
    }

    fn arm_discard(&self, armed: bool) {
        if self.discard_armed.replace(armed) != armed {
            destructive(&self.discard, armed);
        }
        let (title, name) = if armed {
            (
                "Confirm discard",
                "Confirm discard current Stopwatch session",
            )
        } else {
            ("Discard", "Discard current Stopwatch session")
        };
        caption(&self.discard, title, name);
    }

    fn arm_clear(&self, armed: bool) {
        if self.clear_armed.replace(armed) != armed {
            destructive(&self.clear, armed);
        }
        let (title, name) = if armed {
            ("Confirm clear", "Confirm clear all Stopwatch history")
        } else {
            ("Clear history", "Clear all Stopwatch history")
        };
        caption(&self.clear, title, name);
    }

    pub(crate) fn disarm_confirmations(&self) {
        self.arm_discard(false);
        self.arm_clear(false);
    }

    pub(crate) fn update(&self, controller: &FocusController, now: u64) -> bool {
        let timer = controller.stopwatch();
        let action = match timer.status {
            TimerStatus::Idle => "Start",
            TimerStatus::Running => "Pause",
            TimerStatus::Paused => "Resume",
        };
        caption(&self.start, action, action);
        self.start.setEnabled(true);
        self.finish.setEnabled(timer.status != TimerStatus::Idle);
        self.discard.setEnabled(timer.status != TimerStatus::Idle);
        let status_changed = self.timer_status.replace(timer.status) != timer.status;
        self.arm_discard(self.discard_armed.get() && !status_changed);
        let badge_changed = self.status.update(timer.status, None);
        value(&self.elapsed, &timer.elapsed_label_at(now));
        fit_clock(&self.elapsed, self.elapsed.frame().size.width);

        let history = controller.stopwatch_history();
        let calendar =
            local_time(now).map(|time| (time.date_naive(), time.offset().local_minus_utc()));
        let history_changed = self.history.borrow().as_slice() != history;
        let calendar_changed = self.calendar.replace(calendar) != calendar;
        if history_changed {
            self.history.replace(history.to_vec());
        }
        self.arm_clear(self.clear_armed.get() && !history_changed);
        self.clear.setEnabled(!history.is_empty());
        self.empty.setHidden(!history.is_empty());
        value(&self.empty, "Finished sessions will appear here.");
        if history_changed || calendar_changed {
            self.replace_groups(history, calendar.map(|(date, _)| date));
        }
        history_changed || calendar_changed || badge_changed
    }

    fn replace_groups(&self, history: &[StopwatchHistoryEntry], today: Option<NaiveDate>) {
        let mut groups = self.groups.borrow_mut();
        for group in groups.drain(..) {
            group.view.removeFromSuperview();
        }
        for group in group_stopwatch_history(history) {
            let parent = &self.card.body;
            let view = Canvas::new(parent.mtm(), None, 0.0);
            let title = day_title(group.date, today);
            accessibility_group(&view, &format!("{title} Stopwatch history"));
            let day = label(&view, &title, 11.0, true, INK);
            let total = aligned_label(&view, 10.0, true);
            value(&total, &format_stopwatch_elapsed(group.total_ms));
            total.setAccessibilityLabel(Some(&NSString::from_str("Day total")));
            let rows = group
                .entries
                .into_iter()
                .map(|entry| {
                    let range = label(&view, &time_range(entry), 10.0, false, MUTED);
                    let duration = aligned_label(&view, 10.0, true);
                    value(&duration, &format_stopwatch_elapsed(entry.duration_ms));
                    duration.setAccessibilityLabel(Some(&NSString::from_str("Session duration")));
                    HistoryRow { range, duration }
                })
                .collect();
            parent.addSubview(&view);
            groups.push(HistoryGroup {
                view,
                day,
                total,
                rows,
            });
        }
    }

    pub(crate) fn layout(&self, width: f64) -> f64 {
        self.icon.setFrame(rect(0.0, 9.0, 15.0, 15.0));
        self.title
            .setFrame(rect(19.0, 7.0, (width - 19.0).max(0.0), 20.0));
        if width >= 145.0 {
            let badge_x = self.status.place(width, 7.0, 59.0);
            self.title
                .setFrame(rect(19.0, 7.0, (badge_x - 23.0).max(0.0), 20.0));
        } else {
            self.status.place(width, 27.0, width);
        }
        self.elapsed.setFrame(rect(0.0, 45.0, width, 43.0));
        fit_clock(&self.elapsed, width);

        self.start.setFrame(rect(0.0, 92.0, 60.0, 26.0));
        self.finish.setFrame(rect(64.0, 92.0, 58.0, 26.0));
        let (discard_x, discard_y) = if width >= 235.0 {
            (126.0, 92.0)
        } else {
            (0.0, 120.0)
        };
        self.discard
            .setFrame(rect(discard_x, discard_y, 102.0, 26.0));

        let heading_y = discard_y + 37.0;
        self.history_separators[0].setFrame(rect(0.0, heading_y - 7.0, width, 1.0));
        self.history_title
            .setFrame(rect(0.0, heading_y, width, 19.0));
        let clear_y = if width >= 152.0 {
            heading_y - 3.0
        } else {
            heading_y + 19.0
        };
        let clear_width = 94.0;
        let clear_x = if width >= 152.0 {
            width - clear_width
        } else {
            0.0
        };
        self.clear
            .setFrame(rect(clear_x, clear_y, clear_width, 24.0));
        let mut y = clear_y + 28.0;
        self.history_separators[1].setFrame(rect(0.0, y - 2.0, width, 1.0));
        y = place_note(&self.empty, width, y);

        for group in &*self.groups.borrow() {
            let value_width = 65.0_f64.min(width * 0.47);
            let text_width = width - value_width - 3.0;
            let date_needs_row = group
                .day
                .cell()
                .is_some_and(|cell| cell.cellSize().width > text_width);
            let duration_y = if date_needs_row {
                group.day.setFrame(rect(0.0, 0.0, width, 17.0));
                15.0
            } else {
                group.day.setFrame(rect(0.0, 0.0, text_width, 17.0));
                0.0
            };
            group
                .total
                .setFrame(rect(width - value_width, duration_y, value_width, 17.0));
            let mut row_y = duration_y + 21.0;
            for row in &group.rows {
                if width >= 166.0 {
                    row.range.setFrame(rect(0.0, row_y, text_width, 17.0));
                    row.duration
                        .setFrame(rect(width - value_width, row_y, value_width, 17.0));
                    row_y += 20.0;
                } else {
                    row.range.setFrame(rect(0.0, row_y, width, 16.0));
                    row.duration.setFrame(rect(
                        width - value_width,
                        row_y + 15.0,
                        value_width,
                        16.0,
                    ));
                    row_y += 32.0;
                }
            }
            group.view.setFrame(rect(0.0, y, width, row_y));
            y += row_y + 6.0;
        }
        y + 5.0
    }

    pub(crate) fn controls(&self) -> [&NSControl; 4] {
        [&self.start, &self.finish, &self.discard, &self.clear]
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::day_title;

    #[test]
    fn relative_labels_work_at_year_boundary() {
        let today = NaiveDate::from_ymd_opt(2026, 1, 1);
        assert_eq!(day_title(today, today), "Today");
        assert_eq!(
            day_title(NaiveDate::from_ymd_opt(2025, 12, 31), today),
            "Yesterday"
        );
        assert_eq!(
            day_title(NaiveDate::from_ymd_opt(2025, 12, 30), today),
            "Dec 30, 2025"
        );
        assert_eq!(
            day_title(NaiveDate::from_ymd_opt(2026, 1, 5), today),
            "Jan 5"
        );
        assert_eq!(day_title(None, today), "Unknown date");
    }
}
