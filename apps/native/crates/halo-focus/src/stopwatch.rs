use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};

pub const MAX_STOPWATCH_HISTORY_ENTRIES: usize = 500;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TimerStatus {
    #[default]
    Idle,
    Running,
    Paused,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Stopwatch {
    pub status: TimerStatus,
    pub accumulated_ms: u64,
    pub running_since: Option<u64>,
    pub session_started_at: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StopwatchHistoryEntry {
    pub id: String,
    pub started_at: u64,
    pub ended_at: u64,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StopwatchHistoryDay<'a> {
    pub date: Option<NaiveDate>,
    pub total_ms: u64,
    pub entries: Vec<&'a StopwatchHistoryEntry>,
}

pub fn group_stopwatch_history(entries: &[StopwatchHistoryEntry]) -> Vec<StopwatchHistoryDay<'_>> {
    group_stopwatch_history_in(entries, &Local)
}

/// Group newest-first history in the specified time zone. Timestamps outside the
/// calendar's supported range are grouped together with no date.
pub fn group_stopwatch_history_in<'a>(
    entries: &'a [StopwatchHistoryEntry],
    timezone: &impl TimeZone,
) -> Vec<StopwatchHistoryDay<'a>> {
    let mut groups: Vec<StopwatchHistoryDay<'_>> = Vec::new();
    for entry in entries {
        let date = i64::try_from(entry.ended_at)
            .ok()
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .map(|time| time.with_timezone(timezone).date_naive());
        if let Some(group) = groups.iter_mut().find(|group| group.date == date) {
            group.total_ms = group.total_ms.saturating_add(entry.duration_ms);
            group.entries.push(entry);
        } else {
            groups.push(StopwatchHistoryDay {
                date,
                total_ms: entry.duration_ms,
                entries: vec![entry],
            });
        }
    }
    groups
}

impl Stopwatch {
    pub fn elapsed_at(&self, now: u64) -> u64 {
        let interval = self
            .running_since
            .map_or(0, |since| now.saturating_sub(since));
        self.accumulated_ms.saturating_add(interval)
    }

    pub fn elapsed_label_at(&self, now: u64) -> String {
        format_stopwatch_elapsed(self.elapsed_at(now))
    }

    pub fn compact_elapsed_at(&self, now: u64) -> String {
        let (hours, minutes, seconds) = split_duration(self.elapsed_at(now));
        match hours {
            0 => format!("{minutes:02}:{seconds:02}"),
            1..=99 => format!("{hours}:{minutes:02}:{seconds:02}"),
            _ => format!("{hours}h"),
        }
    }

    pub(crate) fn start(&mut self, now: u64) {
        if self.status != TimerStatus::Running {
            let start = *self.session_started_at.get_or_insert(now);
            self.running_since = Some(now.max(start));
            self.status = TimerStatus::Running;
        }
    }

    pub(crate) fn pause(&mut self, now: u64) {
        if self.status == TimerStatus::Running {
            self.accumulated_ms = self.elapsed_at(now);
            self.running_since = None;
            self.status = TimerStatus::Paused;
        }
    }

    pub(crate) fn finish(&mut self, now: u64) -> Option<StopwatchHistoryEntry> {
        let started_at = self.session_started_at?;
        let entry = StopwatchHistoryEntry {
            id: crate::new_id(),
            started_at,
            ended_at: now.max(started_at),
            duration_ms: self.elapsed_at(now),
        };
        *self = Self::default();
        Some(entry)
    }
}

pub fn format_stopwatch_elapsed(duration_ms: u64) -> String {
    let (hours, minutes, seconds) = split_duration(duration_ms);
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

fn split_duration(duration_ms: u64) -> (u64, u64, u64) {
    let seconds = duration_ms / 1_000;
    (seconds / 3_600, (seconds / 60) % 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    #[test]
    fn active_intervals_survive_pause() {
        let mut timer = super::Stopwatch::default();
        timer.start(1_000);
        timer.pause(1_325);
        assert_eq!(timer.elapsed_at(10_000), 325);
        timer.start(10_000);
        let entry = timer.finish(11_200).unwrap();
        assert_eq!(
            (entry.started_at, entry.ended_at, entry.duration_ms),
            (1_000, 11_200, 1_525)
        );
        assert!(timer.finish(11_200).is_none());
    }
}
