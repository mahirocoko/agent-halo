use std::rc::Rc;

use halo_system::usage::{UsageBarChartPoint, UsageMetricLine, UsageProvider};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSButtonType, NSControlStateValueOff, NSControlStateValueOn, NSView,
};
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
    Canvas, Column, DividerRange, GAP, INK, MUTED, button, card, divider, paint, rect,
    template_icon, text,
};

const TONES: [u32; 4] = [0x7fba8f, 0xb59ae0, 0xd6a37a, 0xf0d49a];
const ACCENTS: [u32; 4] = [0x1a604d, 0x57418e, 0x914528, 0x694c20];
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
            ("Blocked by weekly limit", 0x833331)
        } else if left <= 0.0 {
            ("Exhausted", 0x833331)
        } else if left <= 0.20 {
            ("Nearly exhausted", 0x833331)
        } else if left <= 0.45 {
            ("Running low", 0x69401c)
        } else {
            ("Available", accent)
        };
        inset.line(
            &format!("{}% {mode}", percent(amount * 100.0, presentation.precise)),
            11.0,
            true,
            inset.ink,
        );
        paint(
            &inset.view,
            rect(0.0, inset.y, inset.width, 5.0),
            0x000000,
            2.5,
            0.13,
        );
        if amount > 0.0 {
            paint(
                &inset.view,
                rect(0.0, inset.y, inset.width * amount, 5.0),
                color,
                2.5,
                1.0,
            );
        }
        inset.gap(9.0);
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

fn provider_card(
    inner: &Rc<Inner>,
    state: &State,
    mtm: MainThreadMarker,
    slot: usize,
    width: f64,
    clock: &Clock,
) -> Column {
    let mut content = Column::new(mtm, (width - 18.0).max(1.0), true);
    let card = &state.usage[slot];
    template_icon(
        &content.view,
        rect(0.0, content.y + 1.5, 15.0, 15.0),
        PROVIDER_ICONS[slot],
        ACCENTS[slot],
        0.95,
    );
    text(
        &content.view,
        rect(20.0, content.y, (content.width - 20.0).max(1.0), 19.0),
        NAMES[slot],
        13.0,
        true,
        content.ink,
    );
    content.gap(21.0);
    let links = LINKS[slot];
    let max_link_width = (content.width - 5.0) / links.len().max(1) as f64;
    let mut x = 0.0;
    for &(label, url) in links {
        let width = match label {
            "Dashboard" => 65.0_f64,
            "Console" => 56.0,
            _ => 49.0,
        }
        .min(max_link_width);
        let link = button(
            &content.view,
            rect(x, content.y, width, 23.0),
            label,
            true,
            inner.action(Inner::open_link, (Panel::Usage, url.to_owned())),
        );
        link.card_link();
        x += width + 5.0;
    }
    if !links.is_empty() {
        content.gap(28.0);
    }
    if let Some(snapshot) = &card.snapshot {
        if let Some(plan) = &snapshot.plan {
            content.line(plan, 10.0, true, content.ink);
        }
        let freshness = if card.stale { "Outdated" } else { "Updated" };
        let time = clock.time(&snapshot.fetched_at);
        content.note(&time.map_or_else(
            || freshness.to_owned(),
            |time| format!("{freshness} · {time}"),
        ));
    }
    if card.loading {
        content.note(&format!(
            "{} {}…",
            if card.snapshot.is_some() {
                "Refreshing"
            } else {
                "Checking"
            },
            NAMES[slot]
        ));
    }
    if let Some(error) = &card.diagnostic {
        content.note(error);
    }
    let Some(snapshot) = &card.snapshot else {
        if !card.loading && card.diagnostic.is_none() {
            content.note("Waiting for provider refresh");
        }
        return content;
    };
    let settings = state.preferences.usage;
    let progress: Vec<_> = snapshot
        .lines
        .iter()
        .filter(|line| matches!(line, UsageMetricLine::Progress { .. }))
        .collect();
    if progress.is_empty() {
        content.note("No quota data from current source");
    } else if USAGE_PROVIDERS[slot] == UsageProvider::Agy {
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
        choice.setState(if value == current {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        choice.setAccessibilitySelected(value == current);
    }
    column.gap(29.0);
}

fn settings(inner: &Rc<Inner>, root: &NSView, state: &State, top: f64) {
    let bounds = root.bounds().size;
    let mut content = Column::new(root.mtm(), (bounds.width - 18.0).max(1.0), true);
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
        TONES[3],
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
    let top = if stack { 41.0 } else { 34.0 };
    if state.usage_settings_open {
        text(
            root,
            rect(2.0, 3.0, bounds.width - 108.0, 22.0),
            "Usage settings",
            13.0,
            true,
            INK,
        );
        button(
            root,
            rect(bounds.width - 103.0, 0.0, 103.0, 26.0),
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
        settings(inner, root, state, top);
        return;
    }
    let title_width = if stack { 58.0 } else { 54.0 };
    let toolbar_width = 179.0;
    let toolbar_x = (bounds.width - toolbar_width).max(2.0);
    text(
        root,
        rect(2.0, 3.0, title_width, 20.0),
        "Usage",
        13.0,
        true,
        INK,
    );
    let description = state.usage_notice.clone().unwrap_or_else(|| {
        if stack {
            format!("{} providers", visible.len())
        } else {
            format!(
                "{} providers · resize cards to fit your view",
                visible.len()
            )
        }
    });
    let (desc_x, desc_y) = if stack {
        (2.0, 23.0)
    } else {
        (title_width + 2.0, 5.0)
    };
    text(
        root,
        rect(
            desc_x,
            desc_y,
            if stack {
                bounds.width - 4.0
            } else {
                toolbar_x - desc_x
            },
            16.0,
        ),
        &description,
        10.0,
        false,
        MUTED,
    );
    button(
        root,
        rect(toolbar_x, 0.0, 78.0, 26.0),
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
    button(
        root,
        rect(toolbar_x + 80.0, 0.0, 69.0, 26.0),
        "Settings",
        true,
        inner.action(
            |inner, ()| {
                inner.data.borrow_mut().usage_settings_open = true;
                inner.render(Panel::Usage);
            },
            (),
        ),
    )
    .setAccessibilityLabel(Some(objc2_foundation::ns_string!("Usage settings")));
    let refresh = button(
        root,
        rect(toolbar_x + 151.0, 0.0, 28.0, 26.0),
        "↻",
        true,
        inner.action(
            |inner, ()| {
                inner.start(Panel::Usage, true);
                inner.render(Panel::Usage);
            },
            (),
        ),
    );
    refresh.setAccessibilityLabel(Some(objc2_foundation::ns_string!("Refresh usage")));
    refresh.setAccessibilityIdentifier(Some(objc2_foundation::ns_string!("Refresh usage")));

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
                TONES[slot],
                None,
                content,
            );
            y += height + GAP;
        }
        doc.setFrame(rect(0.0, 0.0, width, y - GAP));
        tray.setDocumentView(Some(&doc));
        inner.remember_scroll(Panel::Usage, "stack", tray);
        return;
    }

    let available = bounds.width - GAP * visible.len().saturating_sub(1) as f64;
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
            TONES[slot],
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
                rect(x, top, GAP, bounds.height - top),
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
            x += GAP;
        }
    }
}
