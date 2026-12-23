use std::rc::Rc;

use halo_design::tokens;
use halo_system::usage::{UsageBarChartPoint, UsageMetricLine, UsageProvider};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSAccessibility, NSButtonType, NSView};
use objc2_foundation::{
    NSDate, NSDateFormatter, NSDateFormatterStyle, NSISO8601DateFormatOptions,
    NSISO8601DateFormatter, NSString,
};

use crate::controller::{Inner, State};
use crate::model::{
    Panel, PanelPreferences, QuotaMode, ResetMode, TimeFormat, USAGE_PROVIDERS, UsageRefresh,
    UsageSettings, widths,
};
use crate::native::{
    Canvas, Column, DividerRange, INK, MUTED, button, card, concentric_rings, divider, rect,
    segmented_led, symbol_button, template_icon, text, text_centered,
};

const CARD_GAP: f64 = 12.0;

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
        let (status, color) = if presentation.blocked {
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
        paint_meter_bar(&mut inset, amount, color);
        inset.gap(11.0);
        inset.line(status, 9.0, true, color);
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
            crate::native::paint(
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

    // Centered Droppy Concentric Dual Progress Rings Hero.
    let ring_size = if width >= 145.0 {
        82.0
    } else {
        (width - 36.0).clamp(60.0, 76.0)
    };
    let ring_x = ((content.width - ring_size) / 2.0).max(0.0);
    concentric_rings(
        &content.view,
        rect(ring_x, content.y + 2.0, ring_size, ring_size),
        outer,
        inner_ring,
        ACCENTS[slot],
    );
    let icon_size = (ring_size * 0.22).clamp(14.0, 18.0);
    let icon_x = ring_x + (ring_size - icon_size) / 2.0;
    let icon_y = content.y + 2.0 + (ring_size - icon_size) / 2.0;
    template_icon(
        &content.view,
        rect(icon_x, icon_y, icon_size, icon_size),
        PROVIDER_ICONS[slot],
        ACCENTS[slot],
        0.96,
    );
    // Ring starts at content.y + 2.0 (14pt from card top); leave 10pt below ring.
    content.gap(ring_size + 12.0);

    // Centered 3-Line Droppy Stack: Name / Hero % / Reset or Freshness caption.
    text_centered(
        &content.view,
        rect(0.0, content.y, content.width, 18.0),
        NAMES[slot],
        13.5,
        true,
        content.ink,
    );
    content.gap(20.0);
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
        rect(0.0, content.y, content.width, 19.0),
        &hero_line,
        14.0,
        true,
        hero_color,
    );
    if outer.is_some() {
        // SAFETY: AppKit exports an immutable process-lifetime font weight.
        let weight = unsafe { objc2_app_kit::NSFontWeightBold };
        hero_field.setFont(Some(
            &objc2_app_kit::NSFont::monospacedDigitSystemFontOfSize_weight(14.0, weight),
        ));
    }
    content.gap(22.0);

    let freshness_label = card.snapshot.as_ref().map(|snapshot| {
        let freshness = if card.stale { "Outdated" } else { "Updated" };
        clock
            .time(&snapshot.fetched_at)
            .map_or_else(|| freshness.to_owned(), |t| format!("{freshness} · {t}"))
    });
    let reset_caption = primary_reset
        .as_deref()
        .and_then(|at| clock.reset(at, settings.reset));
    let used_reset_as_caption = reset_caption.is_some();
    let line3 = reset_caption
        .or_else(|| freshness_label.clone())
        .unwrap_or_else(|| {
            if card.loading {
                "Fetching latest usage".to_owned()
            } else if card.diagnostic.is_some() {
                "Refresh unavailable".to_owned()
            } else {
                "Click refresh to sync".to_owned()
            }
        });
    text_centered(
        &content.view,
        rect(0.0, content.y, content.width, 15.0),
        &line3,
        10.0,
        false,
        MUTED,
    );
    content.gap(25.0);

    // Subtle borderless dark micro-pills centered below the hero summary.
    let links = LINKS[slot];
    if !links.is_empty() {
        let gap = 6.0;
        let max_link_width = (content.width - gap * (links.len().saturating_sub(1)) as f64)
            / links.len().max(1) as f64;
        let widths: Vec<f64> = links
            .iter()
            .map(|&(label, _)| {
                match label {
                    "Dashboard" => 72.0_f64,
                    "Console" => 60.0,
                    _ => 52.0,
                }
                .min(max_link_width)
            })
            .collect();
        let total_w: f64 =
            widths.iter().sum::<f64>() + gap * (links.len().saturating_sub(1)) as f64;
        let mut x = ((content.width - total_w) / 2.0).max(0.0);
        for (&(label, url), &link_w) in links.iter().zip(&widths) {
            let link = button(
                &content.view,
                rect(x, content.y, link_w, 22.0),
                label,
                true,
                inner.action(Inner::open_link, (Panel::Usage, url.to_owned())),
            );
            link.card_link();
            x += link_w + gap;
        }
        content.gap(34.0);
    }

    // Plan label (must remain exact NSTextField for persistence_smoke "Smoke fixture" check).
    if let Some(snapshot) = &card.snapshot {
        if let Some(plan) = &snapshot.plan {
            text_centered(
                &content.view,
                rect(0.0, content.y, content.width, 15.0),
                plan,
                10.0,
                true,
                MUTED,
            );
            content.gap(16.0);
        }
        if used_reset_as_caption
            && let Some(freshness) = &freshness_label
            && card.stale
        {
            text_centered(
                &content.view,
                rect(0.0, content.y, content.width, 14.0),
                freshness,
                9.5,
                false,
                tokens::STATUS_WARNING,
            );
            content.gap(15.0);
        }
    }
    if card.loading && card.snapshot.is_some() {
        content.note(&format!("Refreshing {}…", NAMES[slot]));
    }
    if let Some(error) = &card.diagnostic {
        content.note(error);
    }
    let Some(snapshot) = &card.snapshot else {
        return content;
    };
    content.gap(12.0);
    if progress.is_empty() {
        content.note("No quota data from current source");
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
            content.title(title, 10.0);
            content.note(models);
            let metrics: Vec<_> = progress.iter().copied().filter(|line| {
                matches!(line, UsageMetricLine::Progress { label, .. } if group(label) == index)
            }).collect();
            if metrics.is_empty() {
                content.note("No quota data from current source");
            }
            let weekly_exhausted = metrics.iter().any(|line| matches!(
                line, UsageMetricLine::Progress { label, .. } if label.to_ascii_lowercase().contains("weekly")
                    && progress_used(line).is_some_and(|used| used >= 1.0)
            ));
            for line in &metrics {
                let UsageMetricLine::Progress { label, .. } = line else {
                    continue;
                };
                let name = label.to_ascii_lowercase();
                let five_hour = name.contains("five") || name.contains("5h");
                meter(
                    &mut content,
                    settings,
                    clock,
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
                    &mut content,
                    settings,
                    clock,
                    line,
                    ACCENTS[slot],
                    MeterPresentation::default(),
                );
            }
        }
    } else {
        for line in progress {
            meter(
                &mut content,
                settings,
                clock,
                line,
                ACCENTS[slot],
                MeterPresentation::default(),
            );
        }
    }
    let history = matches!(
        USAGE_PROVIDERS[slot],
        UsageProvider::Codex | UsageProvider::Cursor
    );
    let mut daily = Vec::new();
    let mut models = Vec::new();
    let mut history_start = false;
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
                    history_heading(&mut content, slot, &mut history_start);
                }
                content.title(label, 10.0);
                content.note(value);
            }
            UsageMetricLine::BarChart {
                label,
                points,
                note,
                ..
            } => {
                if history {
                    history_heading(&mut content, slot, &mut history_start);
                }
                chart(&mut content, label, points, note.as_deref(), ACCENTS[slot]);
            }
            _ => {}
        }
    }
    if !models.is_empty() {
        history_heading(&mut content, slot, &mut history_start);
        content.title("Model mix", 10.0);
        for (label, value) in models.into_iter().take(3) {
            content.row(label, value);
        }
    }
    if !daily.is_empty() {
        history_heading(&mut content, slot, &mut history_start);
        let expanded = state.usage_daily_open[slot];
        let disclosure = content.buttons(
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
        content.gap(26.0);
        if expanded {
            for (label, value) in daily {
                content.row(label, value);
            }
        }
    }
    content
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

fn option_row<T: Copy + PartialEq + 'static>(
    inner: &Rc<Inner>,
    column: &mut Column,
    choices: &[(&str, T)],
    current: T,
    edit: fn(&mut UsageSettings, T),
) {
    for (index, &(label, value)) in choices.iter().enumerate() {
        let width = column.width / choices.len() as f64;
        let choice = button(
            &column.view,
            rect(index as f64 * width, column.y, width - 3.0, 23.0),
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
    column.gap(29.0);
}

fn settings(inner: &Rc<Inner>, root: &NSView, state: &State, top: f64) {
    let bounds = root.bounds().size;
    let mut content = Column::new(root.mtm(), (bounds.width - 20.0).max(1.0), false);
    let settings = state.preferences.usage;
    content.title("Auto refresh", 11.0);
    content.note("How often provider usage is refreshed");
    option_row(
        inner,
        &mut content,
        &[
            ("5 min", UsageRefresh::FiveMinutes),
            ("15 min", UsageRefresh::FifteenMinutes),
            ("30 min", UsageRefresh::ThirtyMinutes),
            ("1 hour", UsageRefresh::OneHour),
        ],
        settings.refresh,
        |settings, value| settings.refresh = value,
    );
    content.title("Usage mode", 11.0);
    content.note("Whether bars show remaining or consumed quota");
    option_row(
        inner,
        &mut content,
        &[("Left", QuotaMode::Left), ("Used", QuotaMode::Used)],
        settings.quota,
        |settings, value| settings.quota = value,
    );
    content.title("Reset timers", 11.0);
    option_row(
        inner,
        &mut content,
        &[
            ("Relative", ResetMode::Relative),
            ("Absolute", ResetMode::Absolute),
        ],
        settings.reset,
        |settings, value| settings.reset = value,
    );
    content.title("Time format", 11.0);
    option_row(
        inner,
        &mut content,
        &[
            ("Auto", TimeFormat::Auto),
            ("12-hour", TimeFormat::TwelveHour),
            ("24-hour", TimeFormat::TwentyFourHour),
        ],
        settings.time,
        |settings, value| settings.time = value,
    );
    content.title("Visible providers", 11.0);
    let count = state
        .preferences
        .usage_visible
        .iter()
        .filter(|value| **value)
        .count();
    for (index, name) in NAMES.into_iter().enumerate() {
        let checked = state.preferences.usage_visible[index];
        template_icon(
            &content.view,
            rect(0.0, content.y + 4.5, 13.0, 13.0),
            PROVIDER_ICONS[index],
            ACCENTS[index],
            if checked { 0.92 } else { 0.45 },
        );
        let choice = button(
            &content.view,
            rect(20.0, content.y, (content.width - 20.0).max(60.0), 22.0),
            name,
            count > 1 || !checked,
            inner.action(
                |inner, slot: usize| {
                    inner.preferences_changed(Panel::Usage, |prefs| {
                        prefs.usage_visible[slot] = !prefs.usage_visible[slot]
                    });
                },
                index,
            ),
        );
        choice.checkbox(checked, name);
        content.gap(22.0);
    }
    let scroll = card(
        root,
        rect(0.0, top, bounds.width, bounds.height - top),
        Some(tokens::ACCENT_CODEX),
        None,
        content,
    );
    inner.remember_scroll(Panel::Usage, "settings", scroll);
}

pub(crate) fn render(inner: &Rc<Inner>, root: &NSView, state: &State) {
    let bounds = root.bounds().size;
    let stack = bounds.width <= 600.0;
    let visible: Vec<_> = (0..4)
        .filter(|&slot| state.preferences.usage_visible[slot])
        .collect();
    let top = 42.0;
    if state.usage_settings_open {
        text(
            root,
            rect(2.0, 5.0, (bounds.width - 42.0).max(60.0), 22.0),
            "Usage settings",
            15.5,
            true,
            INK,
        );
        let close = symbol_button(
            root,
            rect((bounds.width - 28.0).max(0.0), 1.0, 28.0, 28.0),
            "slider.horizontal.3",
            "Back to Usage",
            true,
            inner.action(
                |inner, ()| {
                    inner.data.borrow_mut().usage_settings_open = false;
                    inner.render(Panel::Usage);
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
    let _refresh = symbol_button(
        root,
        rect(0.0, 1.0, 28.0, 28.0),
        "arrow.clockwise",
        "Refresh usage",
        true,
        inner.action(
            |inner, ()| {
                inner.start(Panel::Usage, true);
                inner.render(Panel::Usage);
            },
            (),
        ),
    );
    text(root, rect(36.0, 4.0, 62.0, 22.0), "Usage", 15.5, true, INK);
    let customized = state.preferences.usage_widths != PanelPreferences::default().usage_widths;
    let right_reserved = if customized { 114.0 } else { 36.0 };
    if let Some(notice) = &state.usage_notice {
        let notice_x = 100.0;
        let notice_w = bounds.width - right_reserved - notice_x;
        if notice_w > 60.0 {
            text(
                root,
                rect(notice_x, 8.0, notice_w, 15.0),
                notice,
                10.0,
                false,
                MUTED,
            );
        }
    }
    if customized {
        button(
            root,
            rect((bounds.width - 110.0).max(0.0), 3.0, 76.0, 24.0),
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
        rect((bounds.width - 28.0).max(0.0), 1.0, 28.0, 28.0),
        "slider.horizontal.3",
        "Usage settings",
        true,
        inner.action(
            |inner, ()| {
                inner.data.borrow_mut().usage_settings_open = true;
                inner.render(Panel::Usage);
            },
            (),
        ),
    );
    gear.circular(false);
    gear.setAccessibilityIdentifier(Some(objc2_foundation::ns_string!("Settings")));
    gear.setAccessibilityLabel(Some(objc2_foundation::ns_string!("Usage settings")));
    gear.setToolTip(Some(objc2_foundation::ns_string!("Usage settings")));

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
            let height = (content.y + 25.0).max(min_height);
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
