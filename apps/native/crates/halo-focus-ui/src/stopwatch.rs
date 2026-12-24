use std::cell::{Cell, RefCell};
use std::rc::Rc;

use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};
use halo_design::tokens;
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
    ButtonTone, Callback, Canvas, Card, INK, MINT, MUTED, accessibility_group, aligned_label,
    button, caption, clock, color, destructive, fit_clock_max, heading, heading_icon, label, note,
    place_note, primary_tinted, rect, separator, value,
};

const HISTORY_WELL_BG: u32 = 0x0e1017;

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
    status_host: Retained<Canvas>,
    status: StatusBadge,
    elapsed: Retained<NSTextField>,
    start: Retained<NSButton>,
    finish: Retained<NSButton>,
    discard: Retained<NSButton>,
    history_title: Retained<NSTextField>,
    history_divider: Retained<Canvas>,
    clear: Retained<NSButton>,
    empty: Retained<NSTextField>,
    groups: RefCell<Vec<HistoryGroup>>,
    history: RefCell<Vec<StopwatchHistoryEntry>>,
    calendar: Cell<Option<(NaiveDate, i32)>>,
    timer_status: Cell<TimerStatus>,
    discard_armed: Cell<bool>,
    clear_armed: Cell<bool>,
    action: Callback,
    relayout: crate::pomodoro::SettingsRelayout,
}

impl StopwatchCard {
    pub(crate) fn new(
        mtm: MainThreadMarker,
        action: Callback,
        relayout: crate::pomodoro::SettingsRelayout,
    ) -> Rc<Self> {
        Rc::new_cyclic(|owner: &std::rc::Weak<Self>| {
            let card = Card::new(mtm, "Stopwatch", MINT);
            let parent = &card.body;
            let icon = heading_icon(parent, "stopwatch", MINT);
            let title = heading(parent, "Stopwatch");
            let status_host = Canvas::new(mtm, None, 0.0);
            status_host.setHidden(true);
            parent.addSubview(&status_host);
            let status = StatusBadge::new(&status_host, "focus-stopwatch-status");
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
            primary_tinted(&start, ButtonTone::Mint);
            let finish = button(parent, "focus-stopwatch-finish", "Finish", {
                let action = action.clone();
                move || action(FocusIntent::Timer(FocusAction::FinishStopwatch))
            });
            finish.setHidden(true);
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
            discard.setHidden(true);
            let history_title = label(parent, "History", 11.0, true, INK);
            let history_divider = separator(parent);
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
            clear.setHidden(true);
            let empty = note(parent);
            empty.setHidden(true);
            for control in [&start, &finish, &discard, &clear] {
                control.setEnabled(false);
            }
            Self {
                card,
                icon,
                title,
                status_host,
                status,
                elapsed,
                start,
                finish,
                discard,
                history_title,
                history_divider,
                clear,
                empty,
                groups: RefCell::default(),
                history: RefCell::default(),
                calendar: Cell::new(None),
                timer_status: Cell::new(TimerStatus::Idle),
                discard_armed: Cell::new(false),
                clear_armed: Cell::new(false),
                action,
                relayout,
            }
        })
    }

    fn arm_discard(&self, armed: bool) {
        let changed = self.discard_armed.replace(armed) != armed;
        if changed {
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
        if changed {
            (self.relayout)(None);
        }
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
        let active = timer.status != TimerStatus::Idle;
        let action = match timer.status {
            TimerStatus::Idle => "Start",
            TimerStatus::Running => "Pause",
            TimerStatus::Paused => "Resume",
        };
        caption(&self.start, action, action);
        self.start.setEnabled(true);
        let controls_visibility_changed = self.finish.isHidden() == active;
        self.finish.setEnabled(active);
        self.finish.setHidden(!active);
        self.discard.setEnabled(active);
        self.discard.setHidden(!active);
        let status_changed = self.timer_status.replace(timer.status) != timer.status;
        self.arm_discard(self.discard_armed.get() && !status_changed);
        let badge_changed = self.status.update(timer.status, None);
        let status_visibility_changed = self.status_host.isHidden() == active;
        self.status_host.setHidden(!active);
        self.elapsed.setTextColor(Some(&color(
            if timer.status == TimerStatus::Running {
                MINT
            } else {
                INK
            },
            1.0,
        )));
        value(&self.elapsed, &timer.elapsed_label_at(now));
        fit_clock_max(&self.elapsed, self.elapsed.frame().size.width, 32.0);

        let history = controller.stopwatch_history();
        let calendar =
            local_time(now).map(|time| (time.date_naive(), time.offset().local_minus_utc()));
        let history_changed = self.history.borrow().as_slice() != history;
        let calendar_changed = self.calendar.replace(calendar) != calendar;
        if history_changed {
            self.history.replace(history.to_vec());
        }
        self.arm_clear(self.clear_armed.get() && !history_changed);
        let has_history = !history.is_empty();
        let clear_visibility_changed = self.clear.isHidden() == has_history;
        self.clear.setEnabled(has_history);
        self.clear.setHidden(!has_history);
        self.empty.setHidden(has_history);
        value(&self.empty, "Finished sessions will appear here.");
        if history_changed || calendar_changed {
            self.replace_groups(history, calendar.map(|(date, _)| date));
        }
        history_changed
            || calendar_changed
            || badge_changed
            || status_changed
            || controls_visibility_changed
            || status_visibility_changed
            || clear_visibility_changed
    }

    fn replace_groups(&self, history: &[StopwatchHistoryEntry], today: Option<NaiveDate>) {
        let mut groups = self.groups.borrow_mut();
        for group in groups.drain(..) {
            group.view.removeFromSuperview();
        }
        for group in group_stopwatch_history(history) {
            let parent = &self.card.body;
            let view = Canvas::matte_well(parent.mtm(), HISTORY_WELL_BG, tokens::RADIUS_WELL);
            let title = day_title(group.date, today);
            accessibility_group(&view, &format!("{title} Stopwatch history"));
            let day = label(&view, &title, 10.5, true, INK);
            let total = aligned_label(&view, 10.0, true);
            total.setTextColor(Some(&color(MINT, 0.96)));
            value(&total, &format_stopwatch_elapsed(group.total_ms));
            total.setAccessibilityLabel(Some(&NSString::from_str("Day total")));
            let rows = group
                .entries
                .into_iter()
                .map(|entry| {
                    let range = label(&view, &time_range(entry), 10.0, false, MUTED);
                    let duration = aligned_label(&view, 10.0, true);
                    duration.setTextColor(Some(&color(INK, 0.92)));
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
        // Band 1 — Header (y = 0..26pt, visual center y = 13pt matching PhaseBadge):
        // mint stopwatch icon + bold title on left, status badge only when Running/Paused.
        self.icon.setFrame(rect(0.0, 5.5, 15.0, 15.0));
        let show_status = !self.status_host.isHidden();
        let badge_in_header = show_status && width >= 176.0;
        let title_w = if badge_in_header {
            (width - 96.0).max(0.0)
        } else {
            (width - 21.0).max(0.0)
        };
        self.title.setFrame(rect(21.0, 3.5, title_w, 19.0));

        // Band 2 — Center Hero (y = 46..86pt): centered 32pt tabular readout.
        let elapsed_y = 46.0;
        self.elapsed.setFrame(rect(0.0, elapsed_y, width, 40.0));
        fit_clock_max(&self.elapsed, width, 32.0);
        if show_status {
            if badge_in_header {
                let status_w = self.status.measured_width(92.0);
                self.status_host
                    .setFrame(rect((width - status_w).max(0.0), 3.0, status_w, 20.0));
                self.status.place_trailing(status_w, 0.0, status_w);
            } else {
                let status_w = self.status.measured_width(width);
                self.status_host.setFrame(rect(
                    ((width - status_w) / 2.0).max(0.0).round(),
                    elapsed_y + 39.0,
                    status_w,
                    20.0,
                ));
                self.status.place_centered(status_w / 2.0, 0.0, status_w);
            }
        }

        // Band 3 — Action Row (y = 110..144pt, locked to Pomodoro):
        // - Idle: single centered Mint [ Start ] capsule.
        // - Running / Paused: 1 clean row [ Pause/Resume ] + [ Finish ] + [ Discard ] when >= 184pt.
        let actions_y = 110.0;
        let after_controls = if self.finish.isHidden() {
            let start_w = width.min(132.0).round();
            let start_x = ((width - start_w) / 2.0).round();
            self.start.setFrame(rect(start_x, actions_y, start_w, 34.0));
            actions_y + 34.0
        } else if width >= 184.0 && !self.discard_armed.get() {
            let row_w = width.min(256.0).round();
            let row_x = ((width - row_w) / 2.0).round();
            let gap = 6.0;
            let usable = (row_w - 2.0 * gap).max(0.0);
            let start_w = (usable * 0.36).round();
            let finish_w = (usable * 0.31).round();
            let discard_w = (usable - start_w - finish_w).max(0.0);
            self.start.setFrame(rect(row_x, actions_y, start_w, 34.0));
            self.finish
                .setFrame(rect(row_x + start_w + gap, actions_y, finish_w, 34.0));
            self.discard.setFrame(rect(
                row_x + start_w + finish_w + 2.0 * gap,
                actions_y + 2.0,
                discard_w,
                30.0,
            ));
            actions_y + 34.0
        } else {
            let row_w = width.min(240.0).round();
            let row_x = ((width - row_w) / 2.0).round();
            let discard_y = if width < 140.0 {
                self.start.setFrame(rect(row_x, actions_y, row_w, 32.0));
                self.finish
                    .setFrame(rect(row_x, actions_y + 38.0, row_w, 28.0));
                actions_y + 72.0
            } else {
                let half = ((row_w - 6.0) / 2.0).floor();
                self.start.setFrame(rect(row_x, actions_y, half, 32.0));
                self.finish
                    .setFrame(rect(row_x + row_w - half, actions_y, half, 32.0));
                actions_y + 32.0 + 6.0
            };
            self.discard.setFrame(rect(row_x, discard_y, row_w, 26.0));
            discard_y + 26.0
        };

        // Band 4 — Footer / History (divider_y = 166.0 when single-row controls, locked to Pomodoro).
        let divider_y = after_controls + 22.0;
        self.history_divider
            .setFrame(rect(0.0, divider_y, width, 1.0));
        let heading_y = divider_y + 12.0;
        self.history_title
            .setFrame(rect(0.0, heading_y, width, 18.0));
        let mut y = if self.clear.isHidden() {
            heading_y + 20.0
        } else {
            let clear_y = if width >= 152.0 {
                heading_y - 3.0
            } else {
                heading_y + 22.0
            };
            let clear_width = 96.0_f64.min(width);
            let clear_x = if width >= 152.0 {
                width - clear_width
            } else {
                0.0
            };
            self.clear
                .setFrame(rect(clear_x, clear_y, clear_width, 24.0));
            clear_y + 30.0
        };
        y = place_note(&self.empty, width, y);

        let pad_x = if width < 140.0 { 7.0 } else { 10.0 };
        let pad_y = 8.0;
        let inner_w = (width - 2.0 * pad_x).max(0.0);
        for group in &*self.groups.borrow() {
            let value_width = 62.0_f64.min(inner_w * 0.48);
            let text_width = (inner_w - value_width - 4.0).max(0.0);
            let date_needs_row = group
                .day
                .cell()
                .is_some_and(|cell| cell.cellSize().width > text_width);
            let duration_y = if date_needs_row {
                group.day.setFrame(rect(pad_x, pad_y, inner_w, 16.0));
                pad_y + 15.0
            } else {
                group.day.setFrame(rect(pad_x, pad_y, text_width, 16.0));
                pad_y
            };
            group.total.setFrame(rect(
                pad_x + inner_w - value_width,
                duration_y,
                value_width,
                16.0,
            ));
            let mut row_y = duration_y + 20.0;
            for row in &group.rows {
                if inner_w >= 148.0 {
                    row.range.setFrame(rect(pad_x, row_y, text_width, 16.0));
                    row.duration.setFrame(rect(
                        pad_x + inner_w - value_width,
                        row_y,
                        value_width,
                        16.0,
                    ));
                    row_y += 19.0;
                } else {
                    row.range.setFrame(rect(pad_x, row_y, inner_w, 15.0));
                    row.duration.setFrame(rect(
                        pad_x + inner_w - value_width,
                        row_y + 14.0,
                        value_width,
                        15.0,
                    ));
                    row_y += 31.0;
                }
            }
            let group_h = row_y + pad_y - 2.0;
            group.view.setFrame(rect(0.0, y, width, group_h));
            y += group_h + 8.0;
        }
        y + 4.0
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
