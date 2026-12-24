//! 100% offline, read-only Local AI Stats / Daily Receipt scanner.
//!
//! Scans bounded local metadata from Claude Code, Codex, and Antigravity
//! session directories without network calls, symlink traversal, or retention
//! of any prompt/response message content.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{Date, OffsetDateTime, UtcOffset};

const MAX_SCAN_DURATION: Duration = Duration::from_millis(500);
const MAX_FILES_SCANNED: usize = 400;
const MAX_FILES_PER_PROVIDER: usize = 160;
const MAX_LINES_PER_FILE: usize = 2_000;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_SESSION_MINUTES_ESTIMATE: f64 = 8.0;
const MAX_SESSION_MINUTES_CAP: f64 = 180.0;
const BLENDED_USD_PER_1K_TOKENS: f64 = 0.008;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatsRange {
    Today,
    #[default]
    Week,
    AllTime,
}

impl StatsRange {
    pub const ALL: [Self; 3] = [Self::Today, Self::Week, Self::AllTime];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Week => "7d",
            Self::AllTime => "All",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderStats {
    pub id: String,
    pub label: String,
    pub sessions: u64,
    pub tokens: u64,
    pub estimated_hours: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalAiStats {
    pub range: StatsRange,
    pub total_sessions: u64,
    pub estimated_hours: f64,
    pub total_tokens: u64,
    pub estimated_api_usd: f64,
    pub streak_days: u64,
    pub busiest_hour: Option<u8>,
    pub by_provider: Vec<ProviderStats>,
    pub truncated: bool,
}

#[derive(Clone, Default)]
struct Accumulator {
    sessions: u64,
    tokens: u64,
    minutes: f64,
}

/// Scans the current user's home directory with strict time/file/symlink bounds.
pub fn read_local_ai_stats(range: StatsRange) -> LocalAiStats {
    let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
    else {
        return LocalAiStats {
            range,
            ..LocalAiStats::default()
        };
    };
    let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
    read_local_ai_stats_from_home(&home, range, now)
}

/// Testable entry point scanning a specific root directory and reference timestamp.
pub fn read_local_ai_stats_from_home(
    home: &Path,
    range: StatsRange,
    now: OffsetDateTime,
) -> LocalAiStats {
    let deadline = Instant::now() + MAX_SCAN_DURATION;
    let offset = now.offset();
    let today = now.date();
    let cutoff = match range {
        StatsRange::Today => Some(today.midnight().assume_offset(offset).unix_timestamp()),
        StatsRange::Week => Some(
            (today - time::Duration::days(6))
                .midnight()
                .assume_offset(offset)
                .unix_timestamp(),
        ),
        StatsRange::AllTime => None,
    };

    let mut files_scanned = 0usize;
    let mut truncated = false;
    let mut active_days = BTreeSet::<Date>::new();
    let mut hourly_counts = [0u64; 24];
    let mut providers: BTreeMap<&'static str, Accumulator> = BTreeMap::new();
    for id in ["codex", "agy", "claude", "cursor"] {
        providers.insert(id, Accumulator::default());
    }

    // 1. Claude Code: ~/.claude/projects/**/*.jsonl (per-provider budget + cutoff pre-filter)
    let claude_root = home.join(".claude").join("projects");
    let mut claude_files = Vec::new();
    let mut claude_scanned = 0usize;
    collect_files(
        &claude_root,
        "jsonl",
        4,
        cutoff,
        deadline,
        &mut claude_scanned,
        MAX_FILES_PER_PROVIDER,
        &mut truncated,
        &mut claude_files,
    );
    files_scanned += claude_scanned;
    for path in claude_files {
        if Instant::now() >= deadline {
            truncated = true;
            break;
        }
        scan_jsonl_session(
            &path,
            "claude",
            cutoff,
            offset,
            &mut providers,
            &mut active_days,
            &mut hourly_counts,
        );
    }

    // 2. Codex: ~/.codex/sessions/**/*.jsonl (per-provider budget + cutoff pre-filter)
    let codex_root = home.join(".codex").join("sessions");
    let mut codex_files = Vec::new();
    let mut codex_scanned = 0usize;
    collect_files(
        &codex_root,
        "jsonl",
        5,
        cutoff,
        deadline,
        &mut codex_scanned,
        MAX_FILES_PER_PROVIDER.min(MAX_FILES_SCANNED.saturating_sub(files_scanned)),
        &mut truncated,
        &mut codex_files,
    );
    files_scanned += codex_scanned;
    for path in codex_files {
        if Instant::now() >= deadline {
            truncated = true;
            break;
        }
        scan_jsonl_session(
            &path,
            "codex",
            cutoff,
            offset,
            &mut providers,
            &mut active_days,
            &mut hourly_counts,
        );
    }

    // 3. Antigravity: ~/.gemini/antigravity/brain/* and ~/.t3/userdata/providers/antigravity/*/antigravity-acp/brain/*
    scan_agy_brain_dir(
        &home.join(".gemini").join("antigravity").join("brain"),
        cutoff,
        offset,
        deadline,
        &mut files_scanned,
        &mut truncated,
        &mut providers,
        &mut active_days,
        &mut hourly_counts,
    );
    let t3_agy = home
        .join(".t3")
        .join("userdata")
        .join("providers")
        .join("antigravity");
    if let Ok(entries) = non_symlink_read_dir(&t3_agy) {
        for entry in entries.flatten() {
            if files_scanned >= MAX_FILES_SCANNED || Instant::now() >= deadline {
                truncated = true;
                break;
            }
            let brain = entry.path().join("antigravity-acp").join("brain");
            scan_agy_brain_dir(
                &brain,
                cutoff,
                offset,
                deadline,
                &mut files_scanned,
                &mut truncated,
                &mut providers,
                &mut active_days,
                &mut hourly_counts,
            );
        }
    }

    let labels = [
        ("codex", "Codex"),
        ("agy", "Antigravity"),
        ("claude", "Claude Code"),
        ("cursor", "Cursor"),
    ];
    let mut total_sessions = 0u64;
    let mut total_tokens = 0u64;
    let mut total_minutes = 0.0f64;
    let by_provider = labels
        .into_iter()
        .map(|(id, label)| {
            let acc = providers.get(id).cloned().unwrap_or_default();
            total_sessions = total_sessions.saturating_add(acc.sessions);
            total_tokens = total_tokens.saturating_add(acc.tokens);
            total_minutes += acc.minutes;
            ProviderStats {
                id: id.to_owned(),
                label: label.to_owned(),
                sessions: acc.sessions,
                tokens: acc.tokens,
                estimated_hours: (acc.minutes / 60.0 * 10.0).round() / 10.0,
            }
        })
        .collect();

    let streak_days = compute_streak(&active_days, today);
    let busiest_hour = hourly_counts
        .iter()
        .enumerate()
        .filter(|(_, &count)| count > 0)
        .max_by_key(|(_, &count)| count)
        .map(|(hour, _)| hour as u8);

    let estimated_hours = (total_minutes / 60.0 * 10.0).round() / 10.0;
    let estimated_api_usd = (total_tokens as f64 / 1000.0) * BLENDED_USD_PER_1K_TOKENS;

    LocalAiStats {
        range,
        total_sessions,
        estimated_hours,
        total_tokens,
        estimated_api_usd,
        streak_days,
        busiest_hour,
        by_provider,
        truncated,
    }
}

fn non_symlink_read_dir(path: &Path) -> std::io::Result<fs::ReadDir> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a real directory",
        ));
    }
    fs::read_dir(path)
}

#[allow(clippy::too_many_arguments)]
fn collect_files(
    dir: &Path,
    ext: &str,
    depth_left: u8,
    cutoff: Option<i64>,
    deadline: Instant,
    scanned: &mut usize,
    budget: usize,
    truncated: &mut bool,
    out: &mut Vec<PathBuf>,
) {
    if depth_left == 0 || *scanned >= budget || Instant::now() >= deadline {
        if *scanned >= budget || Instant::now() >= deadline {
            *truncated = true;
        }
        return;
    }
    let Ok(entries) = non_symlink_read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *scanned >= budget || Instant::now() >= deadline {
            *truncated = true;
            return;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files(
                &path,
                ext,
                depth_left - 1,
                cutoff,
                deadline,
                scanned,
                budget,
                truncated,
                out,
            );
        } else if meta.is_file()
            && meta.len() <= MAX_FILE_BYTES
            && path.extension().and_then(|s| s.to_str()) == Some(ext)
        {
            if let Some(min_ts) = cutoff {
                if let Ok(modified) = meta.modified() {
                    if let Ok(elapsed) = modified.duration_since(UNIX_EPOCH) {
                        if (elapsed.as_secs() as i64) < min_ts {
                            continue;
                        }
                    }
                }
            }
            *scanned += 1;
            out.push(path);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_agy_brain_dir(
    brain_dir: &Path,
    cutoff: Option<i64>,
    offset: UtcOffset,
    deadline: Instant,
    scanned: &mut usize,
    truncated: &mut bool,
    providers: &mut BTreeMap<&'static str, Accumulator>,
    active_days: &mut BTreeSet<Date>,
    hourly_counts: &mut [u64; 24],
) {
    let Ok(entries) = non_symlink_read_dir(brain_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *scanned >= MAX_FILES_SCANNED || Instant::now() >= deadline {
            *truncated = true;
            return;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        *scanned += 1;
        let Some(mtime_secs) = meta.modified().ok().and_then(system_time_to_epoch_secs) else {
            continue;
        };
        let created_secs = meta
            .created()
            .ok()
            .and_then(system_time_to_epoch_secs)
            .unwrap_or(mtime_secs);
        let dt = epoch_to_offset(mtime_secs, offset);
        if let Some(day) = dt {
            active_days.insert(day.date());
        }
        if let Some(cutoff_secs) = cutoff {
            if mtime_secs < cutoff_secs {
                continue;
            }
        }
        let duration_min = ((mtime_secs.saturating_sub(created_secs)) as f64 / 60.0)
            .clamp(DEFAULT_SESSION_MINUTES_ESTIMATE, MAX_SESSION_MINUTES_CAP);
        if let Some(dt) = dt {
            hourly_counts[usize::from(dt.hour())] += 1;
        }
        if let Some(acc) = providers.get_mut("agy") {
            acc.sessions += 1;
            acc.minutes += duration_min;
        }
    }
}

fn scan_jsonl_session(
    path: &Path,
    provider_id: &'static str,
    cutoff: Option<i64>,
    offset: UtcOffset,
    providers: &mut BTreeMap<&'static str, Accumulator>,
    active_days: &mut BTreeSet<Date>,
    hourly_counts: &mut [u64; 24],
) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return;
    }
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(system_time_to_epoch_secs)
        .unwrap_or(0);
    if let Some(dt) = epoch_to_offset(mtime_secs, offset) {
        active_days.insert(dt.date());
    }
    if let Some(cutoff_secs) = cutoff {
        if mtime_secs > 0 && mtime_secs < cutoff_secs {
            return;
        }
    }
    let Ok(file) = File::open(path) else {
        return;
    };
    let reader = BufReader::new(file);
    let mut tokens = 0u64;
    let mut first_ts: Option<i64> = None;
    let mut last_ts: Option<i64> = None;

    // Parse only numeric usage and timestamp fields; never retain message text.
    for line in reader.lines().take(MAX_LINES_PER_FILE).flatten() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !trimmed.contains("usage")
            && !trimmed.contains("token")
            && !trimmed.contains("timestamp")
        {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(ts) = parse_timestamp_secs(&value) {
            first_ts = Some(first_ts.map_or(ts, |prev| prev.min(ts)));
            last_ts = Some(last_ts.map_or(ts, |prev| prev.max(ts)));
            if let Some(dt) = epoch_to_offset(ts, offset) {
                active_days.insert(dt.date());
            }
        }
        tokens = tokens.saturating_add(extract_token_count(&value));
    }

    let ref_ts = last_ts.unwrap_or(mtime_secs);
    if let Some(cutoff_secs) = cutoff {
        if ref_ts > 0 && ref_ts < cutoff_secs {
            return;
        }
    }
    let duration_min = match (first_ts, last_ts) {
        (Some(start), Some(end)) if end > start => {
            ((end - start) as f64 / 60.0).clamp(1.0, MAX_SESSION_MINUTES_CAP)
        }
        _ => DEFAULT_SESSION_MINUTES_ESTIMATE,
    };
    if let Some(dt) = epoch_to_offset(ref_ts, offset) {
        hourly_counts[usize::from(dt.hour())] += 1;
    }
    if let Some(acc) = providers.get_mut(provider_id) {
        acc.sessions += 1;
        acc.tokens = acc.tokens.saturating_add(tokens);
        acc.minutes += duration_min;
    }
}

fn extract_token_count(value: &Value) -> u64 {
    let usage = value
        .pointer("/message/usage")
        .or_else(|| value.get("usage"))
        .or_else(|| value.pointer("/payload/info/last_token_usage"))
        .or_else(|| value.pointer("/payload/usage"));
    let Some(obj) = usage.and_then(Value::as_object) else {
        return 0;
    };
    if let Some(total) = obj.get("total_tokens").and_then(Value::as_u64) {
        return total;
    }
    let input = obj.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output = obj
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = obj
        .get("cache_read_input_tokens")
        .or_else(|| obj.get("cached_input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_create = obj
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    input
        .saturating_add(output)
        .saturating_add(cache_read)
        .saturating_add(cache_create)
}

fn parse_timestamp_secs(value: &Value) -> Option<i64> {
    let raw = value.get("timestamp")?;
    if let Some(s) = raw.as_str() {
        OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
            .ok()
            .map(|dt| dt.unix_timestamp())
    } else {
        raw.as_i64()
            .map(|n| if n > 10_000_000_000 { n / 1000 } else { n })
    }
}

fn compute_streak(active_days: &BTreeSet<Date>, today: Date) -> u64 {
    let start = if active_days.contains(&today) {
        today
    } else if let Some(yesterday) = today.previous_day() {
        if active_days.contains(&yesterday) {
            yesterday
        } else {
            return 0;
        }
    } else {
        return 0;
    };
    let mut streak = 0u64;
    let mut cursor = Some(start);
    while let Some(day) = cursor {
        if active_days.contains(&day) {
            streak += 1;
            cursor = day.previous_day();
        } else {
            break;
        }
    }
    streak
}

fn system_time_to_epoch_secs(time: SystemTime) -> Option<i64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

fn epoch_to_offset(epoch_secs: i64, offset: UtcOffset) -> Option<OffsetDateTime> {
    if epoch_secs <= 0 {
        return None;
    }
    OffsetDateTime::from_unix_timestamp(epoch_secs)
        .ok()
        .map(|dt| dt.to_offset(offset))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn unique_temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("agent-halo-ai-stats-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn scans_claude_codex_and_agy_offline_without_following_symlinks() {
        let root = unique_temp_dir("offline");
        let claude_dir = root.join(".claude/projects/demo");
        let codex_dir = root.join(".codex/sessions/2026/12/24");
        let agy_brain = root.join(".gemini/antigravity/brain/conv-1");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();
        fs::create_dir_all(&agy_brain).unwrap();

        let claude_file = claude_dir.join("session.jsonl");
        fs::write(
            &claude_file,
            concat!(
                r#"{"timestamp":"2026-12-24T08:00:00Z","message":{"content":"secret prompt","usage":{"input_tokens":1000,"output_tokens":500,"cache_read_input_tokens":200}}}"#,
                "\n",
                r#"{"timestamp":"2026-12-24T08:30:00Z","message":{"content":"secret reply","usage":{"input_tokens":800,"output_tokens":300}}}"#,
                "\n"
            ),
        )
        .unwrap();

        let codex_file = codex_dir.join("rollout.jsonl");
        fs::write(
            &codex_file,
            r#"{"timestamp":"2026-12-24T09:00:00Z","payload":{"info":{"last_token_usage":{"total_tokens":4200}}}}"#,
        )
        .unwrap();

        // Symlinked file must be skipped.
        let outside = root.join("outside.jsonl");
        fs::write(
            &outside,
            r#"{"timestamp":"2026-12-24T09:00:00Z","usage":{"total_tokens":999999}}"#,
        )
        .unwrap();
        let _ = symlink(&outside, claude_dir.join("linked.jsonl"));

        let now = OffsetDateTime::parse(
            "2026-12-24T10:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let stats = read_local_ai_stats_from_home(&root, StatsRange::Today, now);

        assert_eq!(stats.total_sessions, 3);
        assert_eq!(stats.total_tokens, 7_000);
        assert!(stats.estimated_api_usd > 0.05 && stats.estimated_api_usd < 0.06);
        assert_eq!(stats.streak_days, 1);
        assert!(stats.busiest_hour.is_some());
        let claude = stats.by_provider.iter().find(|p| p.id == "claude").unwrap();
        assert_eq!(claude.sessions, 1);
        assert_eq!(claude.tokens, 2_800);
        assert!((claude.estimated_hours - 0.5).abs() < 0.01);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn streak_counts_consecutive_days_ending_today_or_yesterday() {
        let today = Date::from_calendar_date(2026, time::Month::December, 24).unwrap();
        let mut days = BTreeSet::new();
        days.insert(today);
        days.insert(today.previous_day().unwrap());
        days.insert(today.previous_day().unwrap().previous_day().unwrap());
        days.insert(today - time::Duration::days(5));
        assert_eq!(compute_streak(&days, today), 3);

        days.remove(&today);
        assert_eq!(compute_streak(&days, today), 2);
    }
}
