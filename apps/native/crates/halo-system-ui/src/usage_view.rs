use std::rc::Rc;

use halo_design::tokens;
use halo_system::ai_stats::{LocalAiStats, StatsRange};
use halo_system::usage::{UsageBarChartPoint, UsageMetricLine, UsageProvider};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSButtonType, NSCellImagePosition, NSControlStateValueOff,
    NSControlStateValueOn, NSFont, NSFontWeightBold, NSFontWeightRegular, NSFontWeightSemibold,
    NSImage, NSView,
};
use objc2_foundation::{
    NSData, NSDate, NSDateFormatter, NSDateFormatterStyle, NSISO8601DateFormatOptions,
    NSISO8601DateFormatter, NSSize, NSString,
};

use crate::controller::{Inner, State, UsageViewMode};
use crate::model::{
    Panel, PanelPreferences, QuotaMode, ResetMode, TimeFormat, USAGE_PROVIDERS, UsageRefresh,
    UsageSettings, widths,
};
use crate::native::{
    Canvas, Column, DividerRange, INK, MUTED, button, card, color, concentric_rings, divider,
    glass_well, pace_bar, paint, rect, segmented_led, symbol_button, template_icon, text,
    text_centered,
};

const CARD_GAP: f64 = 12.0;
const HEADER_TOP: f64 = 32.0;

const ACCENTS: [u32; 4] = [
    tokens::ACCENT_CODEX,
    tokens::ACCENT_ANTIGRAVITY,
    tokens::ACCENT_CLAUDE,
    tokens::ACCENT_CURSOR,
];
const NAMES: [&str; 4] = ["Codex", "Antigravity", "Claude Code", "Cursor"];
const PROVIDER_ICONS: [&[u8]; 4] = [
    include_bytes!("../../../resources/provider-icons/codex.png"),
    include_bytes!("../../../resources/provider-icons/antigravity.png"),
    include_bytes!("../../../resources/provider-icons/claude.png"),
    include_bytes!("../../../resources/provider-icons/cursor.png"),
];
const SCROLL_KEYS: [&str; 4] = ["codex", "agy", "claude", "cursor"];
const LINKS: [&[(&str, &str)]; 4] = [
    &[
        ("Status", "https://status.openai.com/"),
        ("Dashboard", "https://chatgpt.com/codex/settings/usage"),
    ],
    &[],
    &[
        ("Status", "https://status.anthropic.com/"),
        ("Console", "https://console.anthropic.com/"),
    ],
    &[
        ("Status", "https://status.cursor.com/"),
        ("Dashboard", "https://www.cursor.com/dashboard"),
    ],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaceStatus {
    OnPace,
    Ahead,
    BurningFast,
}

impl PaceStatus {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::OnPace => "On pace",
            Self::Ahead => "Ahead",
            Self::BurningFast => "Fast burn",
        }
    }

    pub(crate) fn color(self) -> u32 {
        match self {
            Self::OnPace => tokens::STATUS_HEALTHY,
            Self::Ahead => tokens::STATUS_WARNING,
            Self::BurningFast => tokens::STATUS_DANGER,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PaceReading {
    pub(crate) used_fraction: f64,
    pub(crate) elapsed_fraction: f64,
    pub(crate) delta: f64,
    pub(crate) status: PaceStatus,
}

impl PaceReading {
    fn caption(self) -> String {
        match self.status {
            PaceStatus::OnPace => "On pace".to_owned(),
            PaceStatus::Ahead => format!("Ahead +{:.0}%", (self.delta * 100.0).max(1.0)),
            PaceStatus::BurningFast => "Fast burn".to_owned(),
        }
    }
}

pub(crate) fn infer_period_secs(label: &str, explicit_ms: Option<u64>) -> Option<f64> {
    if let Some(ms) = explicit_ms.filter(|&ms| ms > 0) {
        return Some(ms as f64 / 1000.0);
    }
    let lower = label.to_ascii_lowercase();
    if lower.contains("5h")
        || lower.contains("5-hour")
        || lower.contains("five hour")
        || lower.contains("session")
    {
        Some(5.0 * 3600.0)
    } else if lower.contains("day") || lower.contains("daily") || lower.contains("24h") {
        Some(24.0 * 3600.0)
    } else if lower.contains("week") || lower.contains("7d") || lower.contains("7-day") {
        Some(7.0 * 24.0 * 3600.0)
    } else if lower.contains("month")
        || lower.contains("30d")
        || lower.contains("period")
        || lower.contains("billing")
    {
        Some(30.0 * 24.0 * 3600.0)
    } else {
        None
    }
}

pub(crate) fn compute_pace(
    used_fraction: f64,
    remaining_secs: f64,
    period_secs: f64,
) -> Option<PaceReading> {
    if !used_fraction.is_finite()
        || !remaining_secs.is_finite()
        || !period_secs.is_finite()
        || period_secs <= 0.0
    {
        return None;
    }
    let used = used_fraction.clamp(0.0, 1.0);
    let elapsed = (1.0 - (remaining_secs / period_secs)).clamp(0.0, 1.0);
    let delta = used - elapsed;
    let status = if delta <= 0.05 + 1e-9 {
        PaceStatus::OnPace
    } else if delta <= 0.20 + 1e-9 {
        PaceStatus::Ahead
    } else {
        PaceStatus::BurningFast
    };
    Some(PaceReading {
        used_fraction: used,
        elapsed_fraction: elapsed,
        delta,
        status,
    })
}

fn format_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000_000 {
        format!("{:.1}B", tokens as f64 / 1_000_000_000.0)
    } else if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

fn format_hour(hour: Option<u8>) -> String {
    match hour {
        Some(h) if h < 24 => format!("{h:02}:00"),
        _ => "—".to_owned(),
    }
}

struct Clock {
    parser: objc2::rc::Retained<NSISO8601DateFormatter>,
    formatter: objc2::rc::Retained<NSDateFormatter>,
}

impl Clock {
    fn new(time: TimeFormat) -> Self {
        let parser = NSISO8601DateFormatter::new();
        let formatter = NSDateFormatter::new();
        match time {
            TimeFormat::Auto => formatter.setTimeStyle(NSDateFormatterStyle::ShortStyle),
            TimeFormat::TwelveHour => {
                formatter.setDateFormat(Some(objc2_foundation::ns_string!("h:mm a")))
            }
            TimeFormat::TwentyFourHour => {
                formatter.setDateFormat(Some(objc2_foundation::ns_string!("HH:mm")))
            }
        }
        Self { parser, formatter }
    }

    fn parse(&self, value: &str) -> Option<objc2::rc::Retained<NSDate>> {
        let value = NSString::from_str(value);
        let base = NSISO8601DateFormatOptions::WithInternetDateTime;
        self.parser.setFormatOptions(base);
        self.parser.dateFromString(&value).or_else(|| {
            self.parser
                .setFormatOptions(base | NSISO8601DateFormatOptions::WithFractionalSeconds);
            self.parser.dateFromString(&value)
        })
    }

    fn time(&self, timestamp: &str) -> Option<String> {
        let date = self.parse(timestamp)?;
        Some(self.formatter.stringFromDate(&date).to_string())
    }

    fn remaining_secs(&self, timestamp: &str) -> Option<f64> {
        let date = self.parse(timestamp)?;
        let secs = date.timeIntervalSinceNow();
        secs.is_finite().then_some(secs.max(0.0))
    }

    fn reset(&self, timestamp: &str, mode: ResetMode) -> Option<String> {
        let date = self.parse(timestamp)?;
        if mode == ResetMode::Absolute {
            return Some(format!("Reset at {}", self.formatter.stringFromDate(&date)));
        }
        let seconds = date.timeIntervalSinceNow();
        if seconds <= 0.0 {
            return Some("Reset soon".into());
        }
        let minutes = (seconds / 60.0).round() as u64;
        Some(if minutes >= 1440 {
            format!("Resets in {}d {}h", minutes / 1440, minutes % 1440 / 60)
        } else if minutes >= 60 {
            format!("Resets in {}h {}m", minutes / 60, minutes % 60)
        } else {
            format!("Resets in {minutes}m")
        })
    }

    fn reset_short(&self, timestamp: &str, mode: ResetMode) -> Option<String> {
        let date = self.parse(timestamp)?;
        if mode == ResetMode::Absolute {
            return Some(self.formatter.stringFromDate(&date).to_string());
        }
        let seconds = date.timeIntervalSinceNow();
        if seconds <= 0.0 {
            return Some("soon".into());
        }
        let minutes = (seconds / 60.0).round() as u64;
        Some(if minutes >= 1440 {
            format!("{}d {}h", minutes / 1440, minutes % 1440 / 60)
        } else if minutes >= 60 {
            format!("{}h {}m", minutes / 60, minutes % 60)
        } else {
            format!("{minutes}m")
        })
    }
}

#[derive(Clone, Copy, Default)]
struct MeterPresentation {
    caption: Option<&'static str>,
    precise: bool,
    blocked: bool,
}

fn percent(value: f64, precise: bool) -> String {
    if precise {
        format!("{value:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    } else {
        format!("{value:.0}")
    }
}

fn progress_used(line: &UsageMetricLine) -> Option<f64> {
    let UsageMetricLine::Progress { used, limit, .. } = line else {
        return None;
    };
    (used.is_finite() && limit.is_finite() && *limit > 0.0).then(|| (used / limit).clamp(0.0, 1.0))
}

fn line_pace(clock: &Clock, line: &UsageMetricLine) -> Option<PaceReading> {
    let UsageMetricLine::Progress {
        label,
        resets_at,
        period_duration_ms,
        ..
    } = line
    else {
        return None;
    };
    let used = progress_used(line)?;
    let remaining = clock.remaining_secs(resets_at.as_deref()?)?;
    let period = infer_period_secs(label, *period_duration_ms)?;
    compute_pace(used, remaining, period)
}

fn meter(
    column: &mut Column,
    settings: UsageSettings,
    clock: &Clock,
    line: &UsageMetricLine,
    accent: u32,
    presentation: MeterPresentation,
) {
    let UsageMetricLine::Progress {
        label, resets_at, ..
    } = line
    else {
        return;
    };
    let mut inset = Column::new(column.view.mtm(), (column.width - 14.0).max(1.0), true);
    inset.title(presentation.caption.unwrap_or(label), 10.0);
    if let Some(used) = progress_used(line) {
        let left = 1.0 - used;
        let (amount, mode) = if settings.quota == QuotaMode::Used {
            (used, "used")
        } else {
            (left, "left")
        };
        let (status, bar_color) = if presentation.blocked {
            ("Blocked by weekly limit", tokens::STATUS_DANGER)
        } else if left <= 0.0 {
            ("Exhausted", tokens::STATUS_DANGER)
        } else if left <= 0.20 {
            ("Nearly exhausted", tokens::STATUS_DANGER)
        } else if left <= 0.45 {
            ("Running low", tokens::STATUS_WARNING)
        } else {
            ("Available", accent)
        };
        inset.mono_line(
            &format!("{}% {mode}", percent(amount * 100.0, presentation.precise)),
            13.0,
            inset.ink,
        );
        paint_meter_bar(&mut inset, amount, bar_color);
        inset.gap(10.0);
        if let Some(pace) = line_pace(clock, line) {
            pace_bar(
                &inset.view,
                rect(0.0, inset.y, inset.width, 8.0),
                pace.used_fraction,
                pace.elapsed_fraction,
                pace.status.color(),
            );
            inset.gap(11.0);
            let detail = if presentation.blocked {
                format!("Blocked by weekly limit · {}", pace.caption())
            } else {
                pace.caption()
            };
            inset.line(
                &detail,
                9.0,
                true,
                if presentation.blocked {
                    tokens::STATUS_DANGER
                } else {
                    pace.status.color()
                },
            );
        } else {
            inset.line(status, 9.0, true, bar_color);
        }
        if let Some(reset) = resets_at
            .as_deref()
            .and_then(|at| clock.reset(at, settings.reset))
        {
            inset.note(&reset);
        }
    } else {
        inset.note("Quota unavailable");
    }
    column.inset(inset, 0xffffff, 0.22, 7.0);
}

fn paint_meter_bar(inset: &mut Column, amount: f64, color: u32) {
    let segments = ((inset.width / 8.0).floor() as usize).clamp(8, 18);
    segmented_led(
        &inset.view,
        rect(0.0, inset.y, inset.width, 7.0),
        amount,
        segments,
        color,
    );
}

fn hero_metrics(
    progress: &[&UsageMetricLine],
    settings: UsageSettings,
    precise: bool,
) -> (Option<f64>, Option<f64>, Option<String>, Option<String>) {
    let mut vals = progress.iter().filter_map(|line| {
        let used = progress_used(line)?;
        let value = if settings.quota == QuotaMode::Used {
            used
        } else {
            1.0 - used
        };
        let reset = match line {
            UsageMetricLine::Progress { resets_at, .. } => resets_at.as_deref(),
            _ => None,
        };
        Some((value, reset))
    });
    let first = vals.next();
    let second = vals.next();
    let hero_text = first.map(|(val, _)| {
        let mode = if settings.quota == QuotaMode::Used {
            "used"
        } else {
            "left"
        };
        format!("{}% {mode}", percent(val * 100.0, precise))
    });
    let primary_reset = first.and_then(|(_, r)| r.map(str::to_owned));
    (
        first.map(|(v, _)| v),
        second.map(|(v, _)| v),
        hero_text,
        primary_reset,
    )
}

fn chart(
    column: &mut Column,
    label: &str,
    points: &[UsageBarChartPoint],
    note: Option<&str>,
    accent: u32,
) {
    let points: Vec<_> = points
        .iter()
        .filter(|point| point.value.is_finite() && point.value >= 0.0)
        .collect();
    if points.is_empty() {
        return;
    }
    column.title(label, 10.0);
    let max = points.iter().map(|point| point.value).fold(0.0, f64::max);
    let w = column.width / points.len() as f64;
    for (index, point) in points.iter().enumerate() {
        if max > 0.0 && point.value > 0.0 {
            let height = (point.value / max * 35.0).max(1.0);
            paint(
                &column.view,
                rect(
                    w * index as f64 + 1.0,
                    column.y + 35.0 - height,
                    w - 2.0,
                    height,
                ),
                accent,
                1.0,
                0.88,
            );
        }
    }
    column.gap(39.0);
    let first = points[0];
    let last = points[points.len() - 1];
    column.note(&format!(
        "{}–{} · latest {}",
        first.label, last.label, last.value_label
    ));
    if let Some(note) = note {
        column.note(note);
    }
}

fn group(label: &str) -> usize {
    let label = label.to_ascii_lowercase();
    if label.contains("gemini") {
        0
    } else if label.contains("claude") || label.contains("gpt") {
        1
    } else {
        2
    }
}

/// Compact overview card designed to fit cleanly inside ~159pt viewport (zero scroll).
fn provider_card(
    inner: &Rc<Inner>,
    state: &State,
    mtm: MainThreadMarker,
    slot: usize,
    width: f64,
    clock: &Clock,
) -> Column {
    let mut content = Column::new(mtm, (width - 20.0).max(1.0), false);
    let card = &state.usage[slot];
    let settings = state.preferences.usage;
    let progress: Vec<_> = card
        .snapshot
        .as_ref()
        .map(|snapshot| {
            snapshot
                .lines
                .iter()
                .filter(|line| matches!(line, UsageMetricLine::Progress { .. }))
                .collect()
        })
        .unwrap_or_default();
    let is_agy = USAGE_PROVIDERS[slot] == UsageProvider::Agy;
    let (outer, inner_ring, hero_pct, primary_reset) = hero_metrics(&progress, settings, is_agy);
    let primary_pace = progress.first().and_then(|line| line_pace(clock, line));

    let freshness_label = card.snapshot.as_ref().map(|snapshot| {
        let freshness = if card.stale { "Outdated" } else { "Updated" };
        clock
            .time(&snapshot.fetched_at)
            .map_or_else(|| freshness.to_owned(), |t| format!("{freshness} · {t}"))
    });

    // Subtle stale dot at top-right when displaying outdated cached metrics.
    if card.stale && card.snapshot.is_some() {
        let dot = Canvas::plain(mtm, rect((content.width - 7.0).max(0.0), 1.0, 6.0, 6.0));
        paint(
            &dot,
            rect(0.0, 0.0, 6.0, 6.0),
            tokens::STATUS_WARNING,
            3.0,
            0.95,
        );
        if let Some(tip) = &freshness_label {
            dot.setToolTip(Some(&NSString::from_str(tip)));
        }
        content.view.addSubview(&dot);
    }

    // Centered Concentric Dual Progress Rings Hero (60pt for balanced vertical rhythm).
    let ring_size = if width >= 140.0 {
        60.0
    } else {
        (width - 34.0).clamp(48.0, 56.0)
    };
    let ring_x = ((content.width - ring_size) / 2.0).max(0.0);
    concentric_rings(
        &content.view,
        rect(ring_x, 2.0, ring_size, ring_size),
        outer,
        inner_ring,
        ACCENTS[slot],
    );
    let icon_size = (ring_size * 0.24).clamp(13.0, 15.0);
    let icon_x = ring_x + (ring_size - icon_size) / 2.0;
    let icon_y = 2.0 + (ring_size - icon_size) / 2.0;
    template_icon(
        &content.view,
        rect(icon_x, icon_y, icon_size, icon_size),
        PROVIDER_ICONS[slot],
        ACCENTS[slot],
        0.96,
    );
    content.y = 66.0;

    // Provider Name (12pt bold, centered, generous 20pt clearance above Hero %).
    text_centered(
        &content.view,
        rect(0.0, content.y, content.width, 16.0),
        NAMES[slot],
        12.0,
        true,
        content.ink,
    );
    content.y = 86.0;

    // Hero % left / % used (13.5pt bold monospaced, centered).
    let (hero_line, hero_color) = if let Some(pct) = hero_pct {
        (pct, content.ink)
    } else if card.loading {
        ("Checking…".to_owned(), MUTED)
    } else if card.diagnostic.is_some() {
        ("Unavailable".to_owned(), MUTED)
    } else {
        ("Waiting…".to_owned(), MUTED)
    };
    let hero_field = text_centered(
        &content.view,
        rect(0.0, content.y, content.width, 17.0),
        &hero_line,
        13.5,
        true,
        hero_color,
    );
    if outer.is_some() {
        // SAFETY: AppKit exports an immutable process-lifetime font weight.
        let weight = unsafe { NSFontWeightBold };
        hero_field.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
            13.5, weight,
        )));
    }
    content.y = 104.0;

    // Compact Pace + Reset line (9.5pt, centered).
    let reset_short = primary_reset
        .as_deref()
        .and_then(|at| clock.reset_short(at, settings.reset));
    let reset_long = primary_reset
        .as_deref()
        .and_then(|at| clock.reset(at, settings.reset));
    let (pace_line, pace_color, pace_tip) = match (primary_pace, reset_short, reset_long) {
        (Some(pace), Some(short), Some(long)) => (
            format!("{} · {short}", pace.caption()),
            pace.status.color(),
            format!("{} · {long}", pace.status.label()),
        ),
        (Some(pace), Some(short), None) => (
            format!("{} · {short}", pace.caption()),
            pace.status.color(),
            format!("{} · {short}", pace.status.label()),
        ),
        (Some(pace), None, _) => (
            pace.caption(),
            pace.status.color(),
            pace.status.label().to_owned(),
        ),
        (None, _, Some(long)) => (long.clone(), MUTED, long),
        (None, _, None) => {
            let fallback = freshness_label.clone().unwrap_or_else(|| {
                if card.loading {
                    "Fetching latest usage".to_owned()
                } else if card.diagnostic.is_some() {
                    "Refresh unavailable".to_owned()
                } else {
                    "Click refresh to sync".to_owned()
                }
            });
            (fallback.clone(), MUTED, fallback)
        }
    };
    let pace_field = text_centered(
        &content.view,
        rect(0.0, content.y, content.width, 13.5),
        &pace_line,
        9.5,
        primary_pace.is_some(),
        pace_color,
    );
    pace_field.setToolTip(Some(&NSString::from_str(&pace_tip)));
    content.y = 118.0;

    // Exact plan NSTextField (required 1:1 by persistence_smoke "Smoke fixture" check)
    // OR compact single-line actionable error diagnostic when snapshot is absent.
    if let Some(snapshot) = &card.snapshot {
        if let Some(plan) = &snapshot.plan {
            text_centered(
                &content.view,
                rect(0.0, content.y, content.width, 13.5),
                plan,
                9.5,
                true,
                MUTED,
            );
        } else if let Some(error) = &card.diagnostic {
            let field = text_centered(
                &content.view,
                rect(0.0, content.y, content.width, 13.5),
                error,
                9.5,
                false,
                tokens::STATUS_WARNING,
            );
            field.setToolTip(Some(&NSString::from_str(error)));
        }
    } else if let Some(error) = &card.diagnostic {
        let field = text_centered(
            &content.view,
            rect(0.0, content.y, content.width, 13.5),
            error,
            9.5,
            false,
            tokens::STATUS_WARNING,
        );
        field.setToolTip(Some(&NSString::from_str(error)));
    } else if card.loading {
        text_centered(
            &content.view,
            rect(0.0, content.y, content.width, 13.5),
            "Loading…",
            9.5,
            false,
            MUTED,
        );
    }

    // Pinned micro-pill "Details ▸" on a single shared baseline across all 4 cards.
    {
        let pill_w = 68.0_f64.min(content.width);
        let pill_x = ((content.width - pill_w) / 2.0).max(0.0);
        let details = button(
            &content.view,
            rect(pill_x, 136.0, pill_w, 20.0),
            "Details ▸",
            true,
            inner.action(
                |inner, slot: usize| {
                    let mut state = inner.data.borrow_mut();
                    state.usage_detail_slot = Some(slot);
                    state.usage_settings_open = false;
                    drop(state);
                    inner.render(Panel::Usage);
                    halo_design::motion::animate_layer_reveal(
                        inner.root_view(Panel::Usage),
                        -4.0,
                        0.14,
                    );
                },
                slot,
            ),
        );
        details.card_link();
        details.setAccessibilityLabel(Some(&NSString::from_str(&format!(
            "{} details",
            NAMES[slot]
        ))));
        content.y = 158.0;
    }
    content
}

/// Master-Detail Provider View (`usage_detail_slot == Some(slot)`).
fn detail_view(inner: &Rc<Inner>, root: &NSView, state: &State, slot: usize, top: f64) {
    let bounds = root.bounds().size;
    let clock = Clock::new(state.preferences.usage.time);
    let card_state = &state.usage[slot];
    let settings = state.preferences.usage;
    let is_agy = USAGE_PROVIDERS[slot] == UsageProvider::Agy;

    // Header: [ <- Back ] + icon + name + plan pill on left, external links on right.
    let back = button(
        root,
        rect(0.0, 1.0, 62.0, 24.0),
        "← Back",
        true,
        inner.action(
            |inner, ()| {
                inner.data.borrow_mut().usage_detail_slot = None;
                inner.render(Panel::Usage);
                halo_design::motion::animate_layer_reveal(
                    inner.root_view(Panel::Usage),
                    -4.0,
                    0.14,
                );
            },
            (),
        ),
    );
    back.card_link();
    back.setAccessibilityIdentifier(Some(objc2_foundation::ns_string!("Back to overview")));
    back.setAccessibilityLabel(Some(objc2_foundation::ns_string!("Back to Usage overview")));

    template_icon(
        root,
        rect(70.0, 6.0, 14.0, 14.0),
        PROVIDER_ICONS[slot],
        ACCENTS[slot],
        0.96,
    );
    text(
        root,
        rect(90.0, 2.5, 130.0, 21.0),
        NAMES[slot],
        14.0,
        true,
        INK,
    );
    if let Some(plan) = card_state.snapshot.as_ref().and_then(|s| s.plan.as_deref()) {
        text(root, rect(192.0, 5.5, 140.0, 16.0), plan, 10.0, true, MUTED);
    }

    let links = LINKS[slot];
    if !links.is_empty() {
        let gap = 6.0;
        let mut x = bounds.width;
        for &(label, url) in links.iter().rev() {
            let link_w = match label {
                "Dashboard" => 74.0,
                "Console" => 62.0,
                _ => 54.0,
            };
            x -= link_w;
            let link = button(
                root,
                rect(x, 2.0, link_w, 22.0),
                label,
                true,
                inner.action(Inner::open_link, (Panel::Usage, url.to_owned())),
            );
            link.card_link();
            x -= gap;
        }
    }

    let body_h = (bounds.height - top).max(80.0);
    let left_w = ((bounds.width - CARD_GAP) * 0.54).max(160.0);
    let right_w = (bounds.width - CARD_GAP - left_w).max(120.0);

    // Left column: full segmented LED meters + pace bars.
    let mut left_col = Column::new(root.mtm(), (left_w - 20.0).max(1.0), false);
    if let Some(error) = &card_state.diagnostic {
        left_col.line(error, 9.5, true, tokens::STATUS_WARNING);
        left_col.gap(4.0);
    }
    if let Some(snapshot) = &card_state.snapshot {
        let progress: Vec<_> = snapshot
            .lines
            .iter()
            .filter(|line| matches!(line, UsageMetricLine::Progress { .. }))
            .collect();
        if progress.is_empty() {
            left_col.note("No quota data from current source");
        } else if is_agy {
            for (index, (title, models)) in [
                ("Gemini models", "Gemini Flash, Gemini Pro"),
                (
                    "Claude and GPT models",
                    "Claude Opus, Claude Sonnet, GPT-OSS",
                ),
            ]
            .into_iter()
            .enumerate()
            {
                left_col.title(title, 10.0);
                left_col.note(models);
                let metrics: Vec<_> = progress
                    .iter()
                    .copied()
                    .filter(|line| matches!(line, UsageMetricLine::Progress { label, .. } if group(label) == index))
                    .collect();
                if metrics.is_empty() {
                    left_col.note("No quota data from current source");
                }
                let weekly_exhausted = metrics.iter().any(|line| {
                    matches!(
                        line,
                        UsageMetricLine::Progress { label, .. }
                            if label.to_ascii_lowercase().contains("weekly")
                                && progress_used(line).is_some_and(|used| used >= 1.0)
                    )
                });
                for line in &metrics {
                    let UsageMetricLine::Progress { label, .. } = line else {
                        continue;
                    };
                    let name = label.to_ascii_lowercase();
                    let five_hour = name.contains("five") || name.contains("5h");
                    meter(
                        &mut left_col,
                        settings,
                        &clock,
                        line,
                        ACCENTS[slot],
                        MeterPresentation {
                            caption: Some(if five_hour {
                                "Five Hour Limit"
                            } else {
                                "Weekly Limit"
                            }),
                            precise: true,
                            blocked: five_hour && weekly_exhausted,
                        },
                    );
                }
            }
            for line in progress {
                if matches!(line, UsageMetricLine::Progress { label, .. } if group(label) == 2) {
                    meter(
                        &mut left_col,
                        settings,
                        &clock,
                        line,
                        ACCENTS[slot],
                        MeterPresentation::default(),
                    );
                }
            }
        } else {
            for line in progress {
                meter(
                    &mut left_col,
                    settings,
                    &clock,
                    line,
                    ACCENTS[slot],
                    MeterPresentation::default(),
                );
            }
        }
    } else if card_state.loading {
        left_col.note(&format!("Fetching {} usage…", NAMES[slot]));
    } else {
        left_col.note("No quota snapshot available yet. Click refresh to sync.");
    }

    let left_scroll = card(
        root,
        rect(0.0, top, left_w, body_h),
        Some(ACCENTS[slot]),
        None,
        left_col,
    );
    inner.remember_scroll(Panel::Usage, SCROLL_KEYS[slot], left_scroll);

    // Right column: model mix + compact bar chart + collapsible daily detail.
    let mut right_col = Column::new(root.mtm(), (right_w - 20.0).max(1.0), false);
    if let Some(snapshot) = &card_state.snapshot {
        let history = matches!(
            USAGE_PROVIDERS[slot],
            UsageProvider::Codex | UsageProvider::Cursor
        );
        let mut daily = Vec::new();
        let mut models = Vec::new();
        let mut history_start = false;
        let mut wrote_any = false;
        for line in &snapshot.lines {
            match line {
                UsageMetricLine::Text { label, value } if !label.eq_ignore_ascii_case("status") => {
                    let lower = label.to_ascii_lowercase();
                    if history && lower.starts_with("daily ") {
                        daily.push((&label[6..], value.as_str()));
                        continue;
                    }
                    let known = matches!(
                        lower.as_str(),
                        "rate limit resets"
                            | "credits"
                            | "today"
                            | "yesterday"
                            | "latest token log"
                            | "last 30 days"
                    );
                    if history && !known && value.trim_end().ends_with('%') {
                        models.push((label, value));
                        continue;
                    }
                    if history
                        && matches!(
                            lower.as_str(),
                            "today" | "yesterday" | "latest token log" | "last 30 days"
                        )
                    {
                        history_heading(&mut right_col, slot, &mut history_start);
                    }
                    right_col.title(label, 10.0);
                    right_col.note(value);
                    wrote_any = true;
                }
                UsageMetricLine::BarChart {
                    label,
                    points,
                    note,
                    ..
                } => {
                    if history {
                        history_heading(&mut right_col, slot, &mut history_start);
                    }
                    chart(
                        &mut right_col,
                        label,
                        points,
                        note.as_deref(),
                        ACCENTS[slot],
                    );
                    wrote_any = true;
                }
                _ => {}
            }
        }
        if !models.is_empty() {
            history_heading(&mut right_col, slot, &mut history_start);
            right_col.title("Model mix", 10.0);
            for (label, value) in models.into_iter().take(3) {
                right_col.row(label, value);
            }
            wrote_any = true;
        }
        if !daily.is_empty() {
            history_heading(&mut right_col, slot, &mut history_start);
            let expanded = state.usage_daily_open[slot];
            let disclosure = right_col.buttons(
                1,
                0,
                &format!(
                    "{} Daily detail · {} days",
                    if expanded { "▾" } else { "▸" },
                    daily.len()
                ),
                true,
                inner.action(
                    |inner, slot: usize| {
                        let mut state = inner.data.borrow_mut();
                        state.usage_daily_open[slot] = !state.usage_daily_open[slot];
                        drop(state);
                        inner.render(Panel::Usage);
                    },
                    slot,
                ),
            );
            disclosure.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                "{} daily detail",
                NAMES[slot]
            ))));
            disclosure.setAccessibilityExpanded(expanded);
            right_col.gap(26.0);
            if expanded {
                for (label, value) in daily {
                    right_col.row(label, value);
                }
            }
            wrote_any = true;
        }
        if !wrote_any {
            right_col.title("Source status", 10.0);
            let freshness = if card_state.stale {
                "Outdated cached snapshot"
            } else {
                "Live quota source"
            };
            right_col.note(freshness);
            if let Some(updated) = clock.time(&snapshot.fetched_at) {
                right_col.row("Updated", &updated);
            }
        }
    } else {
        right_col.title("History", 10.0);
        right_col.note("No history data yet.");
    }
    let right_scroll = card(
        root,
        rect(left_w + CARD_GAP, top, right_w, body_h),
        Some(ACCENTS[slot]),
        None,
        right_col,
    );
    inner.remember_scroll(Panel::Usage, "detail-right", right_scroll);
}

fn history_heading(column: &mut Column, slot: usize, shown: &mut bool) {
    if !*shown {
        column.gap(4.0);
        column.title(
            if USAGE_PROVIDERS[slot] == UsageProvider::Codex {
                "Local history"
            } else {
                "Usage history"
            },
            11.0,
        );
        *shown = true;
    }
}

fn settings_cell<T: Copy + PartialEq + 'static>(
    inner: &Rc<Inner>,
    column: &Column,
    x: f64,
    y: f64,
    cell_w: f64,
    title: &str,
    choices: &[(&str, T)],
    current: T,
    edit: fn(&mut UsageSettings, T),
) {
    text(
        &column.view,
        rect(x, y, cell_w, 14.0),
        title,
        10.5,
        true,
        column.ink,
    );
    let gap = 5.0;
    let btn_w = (cell_w - gap * (choices.len().saturating_sub(1)) as f64) / choices.len() as f64;
    for (index, &(label, value)) in choices.iter().enumerate() {
        let choice = button(
            &column.view,
            rect(x + index as f64 * (btn_w + gap), y + 18.0, btn_w, 24.0),
            label,
            true,
            inner.action(
                move |inner, selected| {
                    inner.preferences_changed(Panel::Usage, |prefs| {
                        edit(&mut prefs.usage, selected)
                    });
                },
                value,
            ),
        );
        choice.setButtonType(NSButtonType::PushOnPushOff);
        choice.setBordered(false);
        choice.sync_selected(value == current);
        choice.setAccessibilitySelected(value == current);
    }
}

fn provider_template_image(bytes: &[u8]) -> Option<objc2::rc::Retained<NSImage>> {
    let data = NSData::with_bytes(bytes);
    let image = NSImage::initWithData(objc2::AnyThread::alloc(), &data)?;
    image.setTemplate(true);
    image.setSize(NSSize::new(11.0, 11.0));
    Some(image)
}

/// Zero-scroll 2-column compact Usage Settings (generous spacing, zero cramping).
fn settings(inner: &Rc<Inner>, root: &NSView, state: &State, top: f64) {
    let bounds = root.bounds().size;
    let mut content = Column::new(root.mtm(), (bounds.width - 24.0).max(1.0), false);
    let usage_settings = state.preferences.usage;
    let col_gap = 20.0;
    let col_w = ((content.width - col_gap) / 2.0).max(100.0);
    let right_x = col_w + col_gap;

    // Row 1 (y = 2..44pt): Auto refresh | Usage mode
    settings_cell(
        inner,
        &content,
        0.0,
        2.0,
        col_w,
        "Auto refresh",
        &[
            ("5m", UsageRefresh::FiveMinutes),
            ("15m", UsageRefresh::FifteenMinutes),
            ("30m", UsageRefresh::ThirtyMinutes),
            ("1h", UsageRefresh::OneHour),
        ],
        usage_settings.refresh,
        |s, v| s.refresh = v,
    );
    settings_cell(
        inner,
        &content,
        right_x,
        2.0,
        col_w,
        "Usage mode",
        &[("Left", QuotaMode::Left), ("Used", QuotaMode::Used)],
        usage_settings.quota,
        |s, v| s.quota = v,
    );

    // Row 2 (y = 54..96pt): Reset timers | Time format
    settings_cell(
        inner,
        &content,
        0.0,
        54.0,
        col_w,
        "Reset timers",
        &[
            ("Relative", ResetMode::Relative),
            ("Absolute", ResetMode::Absolute),
        ],
        usage_settings.reset,
        |s, v| s.reset = v,
    );
    settings_cell(
        inner,
        &content,
        right_x,
        54.0,
        col_w,
        "Time format",
        &[
            ("Auto", TimeFormat::Auto),
            ("12h", TimeFormat::TwelveHour),
            ("24h", TimeFormat::TwentyFourHour),
        ],
        usage_settings.time,
        |s, v| s.time = v,
    );

    paint(
        &content.view,
        rect(0.0, 108.0, content.width, 1.0),
        tokens::BORDER_RGB,
        0.5,
        tokens::DIVIDER_ALPHA,
    );

    // Row 3: Visible providers — 4 side-by-side brand toggle pills when wide, 2×2 stack when narrow.
    let row_y = 117.0;
    let narrow_providers = content.width < 420.0;
    let label_w = if narrow_providers {
        content.width
    } else {
        (content.width * 0.24).clamp(112.0, 180.0)
    };
    text(
        &content.view,
        rect(0.0, row_y + 1.0, label_w, 14.0),
        "Visible providers",
        10.5,
        true,
        content.ink,
    );
    text(
        &content.view,
        rect(0.0, row_y + 15.5, label_w, 12.0),
        "Keep at least one active",
        9.0,
        false,
        MUTED,
    );
    let count = state
        .preferences
        .usage_visible
        .iter()
        .filter(|value| **value)
        .count();
    let gap = 6.0;
    let (ctrl_x, ctrl_y, btn_w, cols) = if narrow_providers {
        (0.0, row_y + 34.0, (content.width - gap) / 2.0, 2usize)
    } else {
        let ctrl_x = label_w + 12.0;
        let ctrl_w = (content.width - ctrl_x).max(0.0);
        (ctrl_x, row_y + 3.0, (ctrl_w - gap * 3.0) / 4.0, 4usize)
    };
    for (index, name) in NAMES.into_iter().enumerate() {
        let checked = state.preferences.usage_visible[index];
        let enabled = count > 1 || !checked;
        let col = index % cols;
        let row = index / cols;
        let choice = button(
            &content.view,
            rect(
                ctrl_x + col as f64 * (btn_w + gap),
                ctrl_y + row as f64 * 32.0,
                btn_w,
                26.0,
            ),
            name,
            enabled,
            inner.action(
                |inner, slot: usize| {
                    inner.preferences_changed(Panel::Usage, |prefs| {
                        prefs.usage_visible[slot] = !prefs.usage_visible[slot]
                    });
                },
                index,
            ),
        );
        choice.setButtonType(NSButtonType::PushOnPushOff);
        choice.setBordered(false);
        choice.setState(if checked {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        choice.sync_selected(checked);
        choice.setAccessibilityIdentifier(Some(&NSString::from_str(name)));
        choice.setAccessibilityLabel(Some(&NSString::from_str(name)));
        if let Some(image) = provider_template_image(PROVIDER_ICONS[index]) {
            choice.setImage(Some(&image));
            choice.setImagePosition(NSCellImagePosition::ImageLeading);
            choice.setImageHugsTitle(true);
            if objc2::available!(macos = 10.14) {
                let tint = if checked && enabled {
                    tokens::INK_PRIMARY
                } else {
                    tokens::INK_MUTED
                };
                choice.setContentTintColor(Some(&color(tint, 0.96)));
            }
        }
    }
    content.y = if narrow_providers { 214.0 } else { 152.0 };

    let scroll = card(
        root,
        rect(0.0, top, bounds.width, bounds.height - top),
        Some(tokens::ACCENT_CODEX),
        None,
        content,
    );
    inner.remember_scroll(Panel::Usage, "settings", scroll);
}

fn receipt_row(parent: &NSView, y: f64, width: f64, label: &str, value: &str, value_rgb: u32) {
    // SAFETY: AppKit exports immutable process-lifetime font weights.
    let (semibold, regular) = unsafe { (NSFontWeightSemibold, NSFontWeightRegular) };
    let val_w = 68.0_f64.min(width * 0.36);
    let key_w = (width - val_w - 10.0).max(40.0);
    let max_chars = ((key_w - 4.0) / 5.45).floor().max(0.0) as usize;
    let dot_count = max_chars
        .saturating_sub(label.chars().count() + 1)
        .clamp(3, 72);
    let dots = ".".repeat(dot_count);
    let line = text(
        parent,
        rect(0.0, y, key_w, 13.5),
        &format!("{label} {dots}"),
        9.0,
        false,
        tokens::INK_SECONDARY,
    );
    line.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByClipping);
    line.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(
        9.0, regular,
    )));
    let field = text(
        parent,
        rect(width - val_w, y, val_w, 13.5),
        value,
        9.5,
        true,
        value_rgb,
    );
    field.setAlignment(objc2_app_kit::NSTextAlignment::Right);
    field.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
        9.5, semibold,
    )));
}

/// Offline, read-only Local AI Receipt View (`usage_view_mode == Receipt`).
fn receipt_view(inner: &Rc<Inner>, root: &NSView, state: &State, top: f64) {
    let bounds = root.bounds().size;
    let body_h = (bounds.height - top).max(80.0);
    let left_w = ((bounds.width - CARD_GAP) * 0.54).max(200.0);
    let right_w = (bounds.width - CARD_GAP - left_w).max(150.0);

    // Left: Monospace dark receipt card.
    let mut left_col = Column::new(root.mtm(), (left_w - 20.0).max(1.0), false);
    let title_w = (left_col.width - 134.0).max(100.0);
    let header_title = text(
        &left_col.view,
        rect(0.0, 2.0, title_w, 16.0),
        "AGENT HALO · LOCAL RECEIPT",
        9.5,
        true,
        MUTED,
    );
    // SAFETY: AppKit exports an immutable process-lifetime font weight.
    let semibold = unsafe { NSFontWeightSemibold };
    header_title.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(
        9.0, semibold,
    )));

    // Range pills: [ Today | 7d | All ]
    let pill_group_x = (left_col.width - 128.0).max(0.0);
    glass_well(
        &left_col.view,
        rect(pill_group_x, 0.0, 128.0, 20.0),
        10.0,
        tokens::PILL_DARK_BG,
        0.72,
        0.08,
    );
    for (idx, range) in StatsRange::ALL.into_iter().enumerate() {
        let selected = state.stats_range == range;
        let pill = button(
            &left_col.view,
            rect(pill_group_x + 2.0 + idx as f64 * 41.5, 1.5, 41.0, 17.0),
            range.label(),
            true,
            inner.action(
                |inner, selected: StatsRange| {
                    inner.request_ai_stats(selected, false);
                    inner.render(Panel::Usage);
                },
                range,
            ),
        );
        pill.setButtonType(NSButtonType::PushOnPushOff);
        pill.setBordered(false);
        pill.sync_selected(selected);
        pill.setAccessibilitySelected(selected);
    }
    left_col.gap(25.0);

    paint(
        &left_col.view,
        rect(0.0, left_col.y, left_col.width, 1.0),
        tokens::BORDER_RGB,
        0.5,
        tokens::DIVIDER_ALPHA,
    );
    left_col.gap(10.0);

    let stats_ref = state.ai_stats.as_ref();
    let loading = state.ai_stats_loading();
    let (hours, sessions, tok, api_usd, streak, peak, truncated) = match stats_ref {
        Some(s) => (
            format!("{:.1}h", s.estimated_hours),
            s.total_sessions.to_string(),
            format_tokens(s.total_tokens),
            format!("${:.2}", s.estimated_api_usd),
            format!("{}d", s.streak_days),
            format_hour(s.busiest_hour),
            s.truncated,
        ),
        None => (
            if loading { "…" } else { "0.0h" }.to_owned(),
            if loading { "…" } else { "0" }.to_owned(),
            if loading { "…" } else { "0" }.to_owned(),
            if loading { "…" } else { "$0.00" }.to_owned(),
            if loading { "…" } else { "0d" }.to_owned(),
            "—".to_owned(),
            false,
        ),
    };
    let rows = [
        ("Hours with AI", hours.as_str(), INK),
        ("Sessions", sessions.as_str(), INK),
        ("Tokens", tok.as_str(), tokens::ACCENT_CODEX),
        ("Est. API value", api_usd.as_str(), tokens::STATUS_HEALTHY),
        ("Active streak", streak.as_str(), tokens::ACCENT_POMODORO),
        ("Peak hour", peak.as_str(), INK),
    ];
    for (idx, (k, v, rgb)) in rows.into_iter().enumerate() {
        receipt_row(
            &left_col.view,
            left_col.y + idx as f64 * 14.5,
            left_col.width,
            k,
            v,
            rgb,
        );
    }
    left_col.gap(rows.len() as f64 * 14.5 + 4.0);

    paint(
        &left_col.view,
        rect(0.0, left_col.y, left_col.width, 1.0),
        tokens::BORDER_RGB,
        0.5,
        tokens::DIVIDER_ALPHA,
    );
    left_col.gap(8.0);
    text(
        &left_col.view,
        rect(0.0, left_col.y, left_col.width * 0.65, 14.0),
        if loading && stats_ref.is_some() {
            "100% local · refreshing…"
        } else {
            "100% local · read-only"
        },
        9.0,
        false,
        MUTED,
    );
    if truncated {
        let warn = text(
            &left_col.view,
            rect(
                left_col.width * 0.65,
                left_col.y,
                left_col.width * 0.35,
                14.0,
            ),
            "Partial scan",
            9.0,
            true,
            tokens::STATUS_WARNING,
        );
        warn.setAlignment(objc2_app_kit::NSTextAlignment::Right);
    }
    left_col.gap(16.0);

    let left_scroll = card(
        root,
        rect(0.0, top, left_w, body_h),
        Some(tokens::ACCENT_CODEX),
        None,
        left_col,
    );
    inner.remember_scroll(Panel::Usage, "receipt-left", left_scroll);

    // Right: Per-provider activity breakdown with segmented_led bars.
    let mut right_col = Column::new(root.mtm(), (right_w - 20.0).max(1.0), false);
    text(
        &right_col.view,
        rect(0.0, 2.0, right_col.width, 15.0),
        "ACTIVITY BY PROVIDER",
        9.5,
        true,
        MUTED,
    );
    right_col.gap(24.0);

    let fallback = LocalAiStats::default();
    let stats = stats_ref.unwrap_or(&fallback);
    let ids = ["codex", "agy", "claude", "cursor"];
    let max_sessions = stats
        .by_provider
        .iter()
        .map(|p| p.sessions)
        .max()
        .unwrap_or(0)
        .max(1);

    for (slot, id) in ids.into_iter().enumerate() {
        let prov = stats.by_provider.iter().find(|p| p.id == id);
        let (sess, hrs) = prov.map_or((0, 0.0), |p| (p.sessions, p.estimated_hours));
        let fraction = sess as f64 / max_sessions as f64;
        let row_y = right_col.y;
        template_icon(
            &right_col.view,
            rect(0.0, row_y + 1.5, 12.0, 12.0),
            PROVIDER_ICONS[slot],
            ACCENTS[slot],
            if sess > 0 { 0.96 } else { 0.45 },
        );
        text(
            &right_col.view,
            rect(18.0, row_y, right_col.width * 0.45, 14.0),
            NAMES[slot],
            10.5,
            true,
            if sess > 0 { INK } else { MUTED },
        );
        let readout = text(
            &right_col.view,
            rect(right_col.width * 0.50, row_y, right_col.width * 0.50, 14.0),
            &format!("{sess} sess · {hrs:.1}h"),
            9.5,
            false,
            MUTED,
        );
        readout.setAlignment(objc2_app_kit::NSTextAlignment::Right);
        // SAFETY: AppKit exports an immutable process-lifetime font weight.
        let semibold = unsafe { NSFontWeightSemibold };
        readout.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
            9.5, semibold,
        )));

        let segments = ((right_col.width / 10.0).floor() as usize).clamp(10, 22);
        segmented_led(
            &right_col.view,
            rect(0.0, row_y + 16.5, right_col.width, 5.5),
            fraction,
            segments,
            ACCENTS[slot],
        );
        right_col.gap(28.0);
    }

    text(
        &right_col.view,
        rect(0.0, right_col.y + 2.0, right_col.width, 13.0),
        "Metadata only · zero prompts read",
        9.0,
        false,
        tokens::INK_MUTED,
    );
    right_col.gap(16.0);

    let right_scroll = card(
        root,
        rect(left_w + CARD_GAP, top, right_w, body_h),
        Some(tokens::ACCENT_CODEX),
        None,
        right_col,
    );
    inner.remember_scroll(Panel::Usage, "receipt-right", right_scroll);
}

fn mode_switcher(inner: &Rc<Inner>, root: &NSView, x: f64, mode: UsageViewMode) {
    glass_well(
        root,
        rect(x, 1.0, 122.0, 24.0),
        12.0,
        tokens::PILL_DARK_BG,
        0.72,
        0.08,
    );
    for (idx, (label, target)) in [
        ("Quota", UsageViewMode::Quota),
        ("Receipt", UsageViewMode::Receipt),
    ]
    .into_iter()
    .enumerate()
    {
        let selected = mode == target;
        let pill = button(
            root,
            rect(x + 2.0 + idx as f64 * 60.0, 3.0, 58.0, 20.0),
            label,
            true,
            inner.action(
                |inner, next_mode: UsageViewMode| {
                    let (changed, range) = {
                        let mut state = inner.data.borrow_mut();
                        let changed = state.usage_view_mode != next_mode;
                        state.usage_view_mode = next_mode;
                        state.usage_detail_slot = None;
                        (changed, state.stats_range)
                    };
                    if next_mode == UsageViewMode::Receipt {
                        inner.request_ai_stats(range, false);
                    }
                    inner.render(Panel::Usage);
                    if changed {
                        halo_design::motion::animate_layer_reveal(
                            inner.root_view(Panel::Usage),
                            -4.0,
                            0.14,
                        );
                    }
                },
                target,
            ),
        );
        pill.setButtonType(NSButtonType::PushOnPushOff);
        pill.setBordered(false);
        pill.sync_selected(selected);
        pill.setAccessibilitySelected(selected);
    }
}

pub(crate) fn render(inner: &Rc<Inner>, root: &NSView, state: &State) {
    let bounds = root.bounds().size;
    let stack = bounds.width <= 600.0;
    let visible: Vec<_> = (0..4)
        .filter(|&slot| state.preferences.usage_visible[slot])
        .collect();
    let top = HEADER_TOP;

    if state.usage_settings_open {
        text(
            root,
            rect(2.0, 3.0, (bounds.width - 40.0).max(60.0), 20.0),
            "Usage settings",
            14.5,
            true,
            INK,
        );
        let close = symbol_button(
            root,
            rect((bounds.width - 26.0).max(0.0), 0.0, 26.0, 26.0),
            "slider.horizontal.3",
            "Back to Usage",
            true,
            inner.action(
                |inner, ()| {
                    inner.data.borrow_mut().usage_settings_open = false;
                    inner.render(Panel::Usage);
                    halo_design::motion::animate_layer_reveal(
                        inner.root_view(Panel::Usage),
                        -4.0,
                        0.14,
                    );
                },
                (),
            ),
        );
        close.circular(true);
        close.setAccessibilityIdentifier(Some(objc2_foundation::ns_string!("Back to Usage")));
        close.setAccessibilityLabel(Some(objc2_foundation::ns_string!("Back to Usage")));
        close.setToolTip(Some(objc2_foundation::ns_string!("Back to Usage")));
        settings(inner, root, state, top);
        return;
    }

    if let Some(slot) = state.usage_detail_slot {
        detail_view(inner, root, state, slot, top);
        return;
    }

    // Overview & Receipt Header.
    let _refresh = symbol_button(
        root,
        rect(0.0, 0.0, 26.0, 26.0),
        "arrow.clockwise",
        "Refresh usage",
        true,
        inner.action(
            |inner, ()| {
                let (mode, range) = {
                    let state = inner.data.borrow();
                    (state.usage_view_mode, state.stats_range)
                };
                if mode == UsageViewMode::Receipt {
                    inner.request_ai_stats(range, true);
                } else {
                    inner.start(Panel::Usage, true);
                }
                inner.render(Panel::Usage);
            },
            (),
        ),
    );
    text(root, rect(33.0, 2.0, 56.0, 22.0), "Usage", 14.5, true, INK);

    let customized = state.usage_view_mode == UsageViewMode::Quota
        && state.preferences.usage_widths != PanelPreferences::default().usage_widths;
    let right_edge = if customized {
        bounds.width - 26.0 - 6.0 - 74.0
    } else {
        bounds.width - 26.0
    };
    let mode_x = (right_edge - 6.0 - 122.0).max(94.0);
    if bounds.width >= 300.0 {
        mode_switcher(inner, root, mode_x, state.usage_view_mode);
    }

    if let Some(notice) = &state.usage_notice {
        let notice_x = 92.0;
        let notice_w = mode_x - 8.0 - notice_x;
        if notice_w > 60.0 {
            text(
                root,
                rect(notice_x, 6.0, notice_w, 15.0),
                notice,
                9.5,
                false,
                MUTED,
            );
        }
    }
    if customized {
        button(
            root,
            rect((bounds.width - 106.0).max(0.0), 1.0, 74.0, 24.0),
            "Reset layout",
            true,
            inner.action(
                |inner, ()| {
                    inner.preferences_changed(Panel::Usage, |prefs| {
                        prefs.usage_widths = PanelPreferences::default().usage_widths
                    });
                },
                (),
            ),
        );
    }
    let gear = symbol_button(
        root,
        rect((bounds.width - 26.0).max(0.0), 0.0, 26.0, 26.0),
        "slider.horizontal.3",
        "Usage settings",
        true,
        inner.action(
            |inner, ()| {
                let mut state = inner.data.borrow_mut();
                state.usage_detail_slot = None;
                state.usage_settings_open = true;
                drop(state);
                inner.render(Panel::Usage);
                halo_design::motion::animate_layer_reveal(
                    inner.root_view(Panel::Usage),
                    -4.0,
                    0.14,
                );
            },
            (),
        ),
    );
    gear.circular(false);
    gear.setAccessibilityIdentifier(Some(objc2_foundation::ns_string!("Settings")));
    gear.setAccessibilityLabel(Some(objc2_foundation::ns_string!("Usage settings")));
    gear.setToolTip(Some(objc2_foundation::ns_string!("Usage settings")));

    if state.usage_view_mode == UsageViewMode::Receipt {
        receipt_view(inner, root, state, top);
        return;
    }

    let clock = Clock::new(state.preferences.usage.time);
    if stack {
        let tray =
            crate::native::usage_tray(root, rect(0.0, top, bounds.width, bounds.height - top));
        let width = bounds.width;
        let doc = Canvas::plain(root.mtm(), objc2_foundation::NSRect::ZERO);
        let min_height = if visible.len() == 1 {
            (bounds.height - top).max(154.0)
        } else {
            154.0
        };
        let mut y = 0.0;
        for slot in visible {
            let content = provider_card(inner, state, root.mtm(), slot, width, &clock);
            let height = (content.y + 21.0).max(min_height);
            crate::native::stack_card(
                &doc,
                rect(0.0, y, width, height),
                Some(ACCENTS[slot]),
                None,
                content,
            );
            y += height + CARD_GAP;
        }
        doc.setFrame(rect(0.0, 0.0, width, y - CARD_GAP));
        tray.setDocumentView(Some(&doc));
        inner.remember_scroll(Panel::Usage, "stack", tray);
        return;
    }

    let available = bounds.width - CARD_GAP * visible.len().saturating_sub(1) as f64;
    let minimum = 113.0_f64.min(available / visible.len() as f64);
    let slots: Vec<_> = visible
        .iter()
        .map(|&slot| state.preferences.usage_widths[slot])
        .collect();
    let sizes = widths(&slots, available, minimum);
    let mut x = 0.0;
    for (index, (&slot, &width)) in visible.iter().zip(&sizes).enumerate() {
        let content = provider_card(inner, state, root.mtm(), slot, width, &clock);
        let scroll = card(
            root,
            rect(x, top, width, bounds.height - top),
            Some(ACCENTS[slot]),
            None,
            content,
        );
        inner.remember_scroll(Panel::Usage, SCROLL_KEYS[slot], scroll);
        x += width;
        if let Some(&right) = visible.get(index + 1) {
            let weak = Rc::downgrade(inner);
            let indices = visible.clone();
            let sizes = sizes.clone();
            let pair = sizes[index] + sizes[index + 1];
            divider(
                root,
                rect(x, top, CARD_GAP, bounds.height - top),
                &format!("Resize {} and {} cards", NAMES[slot], NAMES[right]),
                DividerRange {
                    value: width,
                    minimum,
                    maximum: (pair - minimum).max(minimum),
                },
                move |delta| {
                    if delta == 0.0 || pair <= 2.0 * minimum {
                        return;
                    }
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    let left = (sizes[index] + delta).clamp(minimum, pair - minimum);
                    inner.preferences_changed(Panel::Usage, |prefs| {
                        let visible_weight =
                            indices.iter().map(|&i| prefs.usage_widths[i]).sum::<f64>();
                        for (i, &provider) in indices.iter().enumerate() {
                            let pixels = if i == index {
                                left
                            } else if i == index + 1 {
                                pair - left
                            } else {
                                sizes[i]
                            };
                            prefs.usage_widths[provider] = pixels / available * visible_weight;
                        }
                    });
                },
            );
            x += CARD_GAP;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_pace_classifies_thresholds_and_clamps() {
        let on_pace = compute_pace(0.55, 50.0, 100.0).unwrap();
        assert_eq!(on_pace.status, PaceStatus::OnPace);
        assert!((on_pace.elapsed_fraction - 0.5).abs() < 1e-9);
        assert!((on_pace.delta - 0.05).abs() < 1e-9);

        let ahead = compute_pace(0.65, 50.0, 100.0).unwrap();
        assert_eq!(ahead.status, PaceStatus::Ahead);
        assert_eq!(ahead.caption(), "Ahead +15%");

        let ahead_edge = compute_pace(0.70, 50.0, 100.0).unwrap();
        assert_eq!(ahead_edge.status, PaceStatus::Ahead);

        let fast = compute_pace(0.75, 50.0, 100.0).unwrap();
        assert_eq!(fast.status, PaceStatus::BurningFast);
        assert_eq!(fast.caption(), "Fast burn");

        let clamped = compute_pace(1.4, -10.0, 100.0).unwrap();
        assert!((clamped.used_fraction - 1.0).abs() < 1e-9);
        assert!((clamped.elapsed_fraction - 1.0).abs() < 1e-9);
        assert_eq!(clamped.status, PaceStatus::OnPace);

        assert!(compute_pace(0.5, 10.0, 0.0).is_none());
        assert!(compute_pace(f64::NAN, 10.0, 100.0).is_none());
        assert!(compute_pace(0.5, f64::INFINITY, 100.0).is_none());
    }

    #[test]
    fn infer_period_secs_prefers_explicit_ms_then_label() {
        assert_eq!(infer_period_secs("Weekly", Some(3_600_000)), Some(3600.0));
        assert_eq!(infer_period_secs("5-hour limit", None), Some(18_000.0));
        assert_eq!(infer_period_secs("Five Hour Limit", None), Some(18_000.0));
        assert_eq!(infer_period_secs("Daily quota", None), Some(86_400.0));
        assert_eq!(infer_period_secs("Weekly Limit", None), Some(604_800.0));
        assert_eq!(infer_period_secs("Current period", None), Some(2_592_000.0));
        assert_eq!(infer_period_secs("Credits", None), None);
        assert_eq!(infer_period_secs("Credits", Some(0)), None);
    }

    #[test]
    fn receipt_format_helpers_stay_compact() {
        assert_eq!(format_tokens(0), "0");
        assert_eq!(format_tokens(842), "842");
        assert_eq!(format_tokens(1_250), "1.2K");
        assert_eq!(format_tokens(2_400_000), "2.4M");
        assert_eq!(format_tokens(1_500_000_000), "1.5B");
        assert_eq!(format_hour(Some(9)), "09:00");
        assert_eq!(format_hour(Some(23)), "23:00");
        assert_eq!(format_hour(None), "—");
    }
}
