use std::collections::HashSet;
use std::time::Duration;

use halo_system::runtime_usage::{RuntimeUsageSnapshot, RuntimeUsageStatus, RuntimeUsageTarget};
use halo_system::usage::{UsageMetricLine, UsageProvider, UsageSnapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Runtime,
    Services,
    Usage,
}

impl Panel {
    pub(crate) const ALL: [Self; 3] = [Self::Runtime, Self::Services, Self::Usage];

    pub(crate) fn index(self) -> usize {
        match self {
            Self::Runtime => 0,
            Self::Services => 1,
            Self::Usage => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentHost {
    Letta,
    Antigravity,
    Cursor,
    Codex,
    Pi,
}

impl AgentHost {
    pub(crate) fn wire_kind(self) -> &'static str {
        match self {
            Self::Letta => "lettaHost",
            Self::Antigravity => "agyHost",
            Self::Cursor => "cursorHost",
            Self::Codex => "codexHost",
            Self::Pi => "piHost",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Letta => "Letta",
            Self::Antigravity => "AGY",
            Self::Cursor => "Cursor",
            Self::Codex => "Codex",
            Self::Pi => "Pi Main",
        }
    }

    pub(crate) fn label_for(kind: Option<&str>) -> &'static str {
        [
            Self::Letta,
            Self::Antigravity,
            Self::Cursor,
            Self::Codex,
            Self::Pi,
        ]
        .into_iter()
        .find(|host| Some(host.wire_kind()) == kind)
        .map_or("Unknown agent", Self::label)
    }
}

/// Construct from trusted bridge event metadata. Supply at most one record per
/// conversation, retaining its most recent trusted host identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTarget {
    pub conversation_id: String,
    pub event_id: String,
    pub process_id: i32,
    pub started_at_ms: u64,
    pub cwd: Option<String>,
    pub project: String,
    pub host: AgentHost,
    pub herdr_pane_id: Option<String>,
    pub last_activity_ms: u64,
    pub quiet: bool,
}

impl SessionTarget {
    pub(crate) fn runtime(&self) -> RuntimeUsageTarget {
        RuntimeUsageTarget {
            conversation_id: self.conversation_id.clone(),
            event_id: self.event_id.clone(),
            process_id: self.process_id,
            expected_start_time_ms: Some(self.started_at_ms),
            cwd: self.cwd.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UsageRefresh {
    FiveMinutes,
    #[default]
    FifteenMinutes,
    ThirtyMinutes,
    OneHour,
}

impl UsageRefresh {
    pub fn interval(self) -> Duration {
        Duration::from_secs(match self {
            Self::FiveMinutes => 300,
            Self::FifteenMinutes => 900,
            Self::ThirtyMinutes => 1800,
            Self::OneHour => 3600,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QuotaMode {
    #[default]
    Left,
    Used,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResetMode {
    #[default]
    Relative,
    Absolute,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TimeFormat {
    #[default]
    Auto,
    TwelveHour,
    TwentyFourHour,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageSettings {
    pub refresh: UsageRefresh,
    pub quota: QuotaMode,
    pub reset: ResetMode,
    pub time: TimeFormat,
}

pub const USAGE_PROVIDERS: [UsageProvider; 4] = [
    UsageProvider::Codex,
    UsageProvider::Agy,
    UsageProvider::Claude,
    UsageProvider::Cursor,
];

pub(crate) fn provider_index(provider: UsageProvider) -> usize {
    match provider {
        UsageProvider::Codex => 0,
        UsageProvider::Agy => 1,
        UsageProvider::Claude => 2,
        UsageProvider::Cursor => 3,
    }
}

/// The host can persist this value when it receives `PanelEvent::PreferencesChanged`.
/// Usage arrays follow `USAGE_PROVIDERS` order, including hidden providers.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelPreferences {
    pub runtime_widths: [f64; 2],
    pub services_widths: [f64; 2],
    pub usage_widths: [f64; 4],
    pub usage_visible: [bool; 4],
    pub usage: UsageSettings,
}

impl Default for PanelPreferences {
    fn default() -> Self {
        Self {
            runtime_widths: [0.3, 0.7],
            services_widths: [0.3, 0.7],
            usage_widths: [0.25; 4],
            usage_visible: [true; 4],
            usage: UsageSettings::default(),
        }
    }
}

impl PanelPreferences {
    pub(crate) fn normalize(&mut self) {
        normalize(&mut self.runtime_widths, [0.3, 0.7]);
        normalize(&mut self.services_widths, [0.3, 0.7]);
        normalize(&mut self.usage_widths, [0.25; 4]);
        if !self.usage_visible.iter().any(|visible| *visible) {
            self.usage_visible = [true; 4];
        }
    }
}

fn normalize<const N: usize>(ratios: &mut [f64; N], defaults: [f64; N]) {
    let total = ratios.iter().sum::<f64>();
    if !total.is_finite()
        || ratios
            .iter()
            .any(|ratio| !ratio.is_finite() || *ratio <= 0.0)
    {
        *ratios = defaults;
        return;
    }
    for ratio in ratios {
        *ratio = (*ratio / total).max(f64::EPSILON);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ProcessKey(pub(crate) i32, pub(crate) u64);

#[derive(Debug, Clone)]
pub(crate) struct HostGroup {
    pub(crate) key: ProcessKey,
    pub(crate) primary: SessionTarget,
    pub(crate) runtime: Option<RuntimeUsageTarget>,
    pub(crate) count: usize,
    pub(crate) common_host: Option<AgentHost>,
}

pub(crate) fn group_targets(mut targets: Vec<SessionTarget>) -> Vec<HostGroup> {
    targets.sort_by_key(|target| std::cmp::Reverse(target.last_activity_ms));
    let mut groups = Vec::<HostGroup>::new();
    let mut indices = std::collections::HashMap::new();
    let mut conversations = HashSet::new();
    for target in targets {
        if target.process_id <= 1
            || target.started_at_ms == 0
            || target.conversation_id.is_empty()
            || target.event_id.is_empty()
            || !conversations.insert(target.conversation_id.clone())
        {
            continue;
        }
        let key = ProcessKey(target.process_id, target.started_at_ms);
        let runtime = target
            .cwd
            .as_deref()
            .is_some_and(|cwd| !cwd.trim().is_empty())
            .then(|| target.runtime());
        if let Some(&index) = indices.get(&key) {
            let group: &mut HostGroup = &mut groups[index];
            group.count += 1;
            if group.runtime.is_none() {
                group.runtime = runtime;
            }
            if group.common_host != Some(target.host) {
                group.common_host = None;
            }
        } else {
            indices.insert(key.clone(), groups.len());
            groups.push(HostGroup {
                key,
                count: 1,
                runtime,
                common_host: Some(target.host),
                primary: target,
            });
        }
    }
    groups.truncate(512);
    groups
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Pressure {
    Unavailable,
    Normal,
    Elevated,
    High,
    Critical,
}

impl Pressure {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Unavailable => "Unavailable",
            Self::Normal => "Normal",
            Self::Elevated => "Elevated",
            Self::High => "High",
            Self::Critical => "Critical",
        }
    }

    pub(crate) fn color(self) -> u32 {
        match self {
            Self::Unavailable => 0xc6ced4,
            Self::Normal => 0xa8dfb8,
            Self::Elevated => 0xf0d49a,
            Self::High => 0xffba83,
            Self::Critical => 0xffa6ad,
        }
    }
}

pub(crate) fn pressure(snapshot: Option<&RuntimeUsageSnapshot>, quiet: bool) -> (Pressure, &str) {
    const GIB: u64 = 1024 * 1024 * 1024;
    let Some(snapshot) = snapshot else {
        return (Pressure::Unavailable, "Waiting for a native runtime sample");
    };
    let (Some(host), Some(children)) = (&snapshot.host, &snapshot.children) else {
        return (
            Pressure::Unavailable,
            snapshot
                .error
                .as_deref()
                .unwrap_or("Process metrics unavailable"),
        );
    };
    if snapshot.status != RuntimeUsageStatus::Ok {
        return (
            Pressure::Unavailable,
            snapshot
                .error
                .as_deref()
                .unwrap_or("Process identity unavailable"),
        );
    }
    let memory = host.physical_footprint_bytes;
    let child_memory = children.physical_footprint_bytes;
    let cpu = children.cpu_percent.unwrap_or(0.0);
    let count = children.process_count;
    if memory >= 3 * GIB {
        (Pressure::Critical, "Host above 3 GiB")
    } else if child_memory >= 3 * GIB || cpu >= 250.0 {
        (
            Pressure::Critical,
            "Child workload is using several cores or over 3 GiB",
        )
    } else if memory >= GIB * 3 / 2 {
        (
            Pressure::High,
            if quiet {
                "High memory while quiet"
            } else {
                "Host above 1.5 GiB"
            },
        )
    } else if child_memory >= GIB * 3 / 2 || cpu >= 150.0 || count >= 20 {
        (Pressure::High, "Heavy descendant workload")
    } else if memory >= GIB * 6 / 5
        || child_memory >= 768 * 1024 * 1024
        || cpu >= 80.0
        || count >= 10
    {
        (
            Pressure::Elevated,
            "Resource use is above the quiet baseline",
        )
    } else {
        (Pressure::Normal, "Within the observed local baseline")
    }
}

pub(crate) fn bytes(value: Option<u64>) -> String {
    let Some(value) = value else {
        return "—".into();
    };
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let size = value as f64 / GIB;
    if size >= 10.0 {
        format!("{size:.0} GiB")
    } else if size >= 1.0 {
        format!("{size:.1} GiB")
    } else {
        format!("{:.0} MiB", size * 1024.0)
    }
}

pub(crate) fn cpu(value: Option<f64>) -> String {
    value
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map_or_else(|| "—".into(), |v| format!("{v:.0}%"))
}

#[derive(Default)]
pub(crate) struct UsageCard {
    pub(crate) snapshot: Option<UsageSnapshot>,
    pub(crate) diagnostic: Option<String>,
    pub(crate) stale: bool,
    pub(crate) loading: bool,
}

impl UsageCard {
    pub(crate) fn receive(
        &mut self,
        provider: UsageProvider,
        result: Result<UsageSnapshot, String>,
    ) -> Option<UsageSnapshot> {
        self.loading = false;
        match result {
            Ok(snapshot) if snapshot.provider_id == provider => {
                let message = usage_diagnostic(&snapshot);
                if message.is_none() {
                    self.stale = false;
                    self.diagnostic = None;
                    self.snapshot = Some(snapshot.clone());
                    return Some(snapshot);
                }
                self.diagnostic = message;
                let has_returned_metrics = snapshot.lines.iter().any(|line| !matches!(
                    line, UsageMetricLine::Text { label, .. } if label.eq_ignore_ascii_case("status")
                ));
                if self.snapshot.is_none() && has_returned_metrics {
                    self.snapshot = Some(snapshot);
                }
            }
            Ok(_) => self.diagnostic = Some("Provider returned data for a different card".into()),
            Err(error) => self.diagnostic = Some(error),
        }
        self.stale = self.snapshot.is_some();
        None
    }
}

pub(crate) fn usage_diagnostic(snapshot: &UsageSnapshot) -> Option<String> {
    snapshot.lines.iter().find_map(|line| match line {
        UsageMetricLine::Text { label, value } if label.eq_ignore_ascii_case("status") => {
            let message = value.trim();
            (!message.is_empty()).then(|| message.to_owned())
        }
        _ => None,
    })
}

pub(crate) fn widths(weights: &[f64], total: f64, floor: f64) -> Vec<f64> {
    let floor = floor.min(total / weights.len() as f64);
    let mut widths = vec![0.0; weights.len()];
    let mut remaining = total;
    loop {
        let weight = weights
            .iter()
            .enumerate()
            .filter(|(index, _)| widths[*index] == 0.0)
            .map(|(_, weight)| weight)
            .sum::<f64>();
        if remaining <= 0.0 || weight <= 0.0 {
            return widths;
        }
        let mut clamped = false;
        for (index, ratio) in weights.iter().enumerate() {
            if widths[index] == 0.0 && (*ratio / weight) * remaining < floor {
                widths[index] = floor;
                remaining -= floor;
                clamped = true;
                break;
            }
        }
        if !clamped {
            for (index, ratio) in weights.iter().enumerate() {
                if widths[index] == 0.0 {
                    widths[index] = (*ratio / weight) * remaining;
                }
            }
            return widths;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_hosts_keep_cwd_validation_for_runtime_and_keep_service_owners() {
        let target = |pid, conversation: &str, activity, cwd: Option<&str>| SessionTarget {
            conversation_id: conversation.into(),
            event_id: conversation.into(),
            process_id: pid,
            started_at_ms: 10,
            cwd: cwd.map(str::to_owned),
            project: "fixture".into(),
            host: AgentHost::Pi,
            herdr_pane_id: None,
            last_activity_ms: activity,
            quiet: false,
        };
        let groups = group_targets(vec![
            target(40, "older", 1, Some("/fixture")),
            target(40, "newer", 5, None),
            target(41, "services-only", 3, None),
            target(1, "invalid", 7, Some("/fixture")),
        ]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].primary.conversation_id, "newer");
        assert_eq!(groups[0].count, 2);
        assert_eq!(groups[0].runtime.as_ref().unwrap().conversation_id, "older");
        assert!(groups[1].runtime.is_none());
    }

    #[test]
    fn degraded_provider_results_keep_the_last_good_snapshot() {
        let mut card = UsageCard::default();
        let good = UsageSnapshot {
            provider_id: UsageProvider::Cursor,
            display_name: "Cursor".into(),
            plan: None,
            lines: vec![UsageMetricLine::Progress {
                label: "Current period".into(),
                used: 38.0,
                limit: 100.0,
                format: halo_system::usage::UsageProgressFormat::Percent,
                resets_at: None,
                period_duration_ms: None,
            }],
            fetched_at: "fixture-fetched".into(),
        };
        assert!(
            card.receive(UsageProvider::Cursor, Ok(good.clone()))
                .is_some()
        );
        let degraded = UsageSnapshot {
            fetched_at: "fixture-degraded".into(),
            lines: vec![UsageMetricLine::Text {
                label: "Status".into(),
                value: "  Offline  ".into(),
            }],
            ..good
        };
        assert!(card.receive(UsageProvider::Cursor, Ok(degraded)).is_none());
        assert!(card.stale);
        assert_eq!(card.diagnostic.as_deref(), Some("Offline"));
        assert_eq!(
            card.snapshot.as_ref().unwrap().fetched_at,
            "fixture-fetched"
        );
        assert!(matches!(
            &card.snapshot.unwrap().lines[0],
            UsageMetricLine::Progress { .. }
        ));
    }
}
