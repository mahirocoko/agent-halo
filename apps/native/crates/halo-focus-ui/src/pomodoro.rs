use std::cell::Cell;
use std::rc::Rc;

use halo_design::tokens;
use halo_focus::{FocusAction, FocusController, PomodoroPhase, PomodoroSettings, TimerStatus};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityProgressIndicatorRole, NSButton, NSControl,
    NSControlTextEditingDelegate, NSEvent, NSFont, NSFontWeightSemibold, NSLineBreakMode,
    NSTextAlignment, NSTextField, NSTextFieldDelegate, NSView,
};
use objc2_foundation::{NSNotification, NSNumber, NSString};

use crate::FocusIntent;
use crate::chrome::{ErrorNotice, PhaseBadge, StatusBadge};
use crate::native::{
    ButtonTone, Callback, Canvas, Card, DANGER, INK, LAVENDER, MINT, MUTED, aligned_label, button,
    caption, clock, color, destructive, fit_clock_max, label, note, place_note, primary,
    primary_tinted, rect, scroll_to, separator, set_button_icon_mode, set_button_leading_symbol,
    set_button_tint, value,
};

pub(crate) type SettingsRelayout = Rc<dyn Fn(Option<&NSView>)>;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloFocusSettingsObserver"]
    #[ivars = Box<dyn Fn()>]
    struct EditObserver;

    unsafe impl NSObjectProtocol for EditObserver {}

    unsafe impl NSControlTextEditingDelegate for EditObserver {
        #[allow(non_snake_case)]
        #[unsafe(method(controlTextDidChange:))]
        fn controlTextDidChange(&self, _notification: &NSNotification) {
            (self.ivars())();
        }
    }

    unsafe impl NSTextFieldDelegate for EditObserver {}
);

define_class!(
    #[unsafe(super(NSTextField))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloFocusSettingField"]
    struct InputField;

    impl InputField {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool { true }

        #[unsafe(method(needsPanelToBecomeKey))]
        fn needs_panel_to_become_key(&self) -> bool { true }
    }
);

#[derive(Clone, Copy)]
struct FieldSpec {
    id: &'static str,
    title: &'static str,
    accessible: &'static str,
    unit: &'static str,
    min: u16,
    max: u16,
}

const FIELDS: [FieldSpec; 4] = [
    FieldSpec {
        id: "focus-minutes",
        title: "Focus",
        accessible: "Focus minutes",
        unit: "min",
        min: 1,
        max: 120,
    },
    FieldSpec {
        id: "short-break-minutes",
        title: "Short break",
        accessible: "Short break minutes",
        unit: "min",
        min: 1,
        max: 60,
    },
    FieldSpec {
        id: "long-break-minutes",
        title: "Long break",
        accessible: "Long break minutes",
        unit: "min",
        min: 1,
        max: 120,
    },
    FieldSpec {
        id: "long-break-every",
        title: "Long break every",
        accessible: "Focus sessions before long break",
        unit: "sessions",
        min: 2,
        max: 12,
    },
];

fn parse_field(text: &str, spec: FieldSpec) -> Result<u16, String> {
    let text = text.trim();
    let digits = text.trim_start_matches(['-', '+']);
    if digits.is_empty()
        || text.len() > digits.len() + 1
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err("Whole number required".into());
    }
    text.parse::<u16>()
        .ok()
        .filter(|number| (spec.min..=spec.max).contains(number))
        .ok_or_else(|| format!("{}–{}", spec.min, spec.max))
}

struct SettingField {
    spec: FieldSpec,
    name: Retained<NSTextField>,
    input: Retained<NSTextField>,
    unit: Retained<NSTextField>,
    error: Retained<NSTextField>,
}

impl SettingField {
    fn new(parent: &NSView, spec: FieldSpec, observer: &EditObserver) -> Self {
        let name =
            NSTextField::wrappingLabelWithString(&NSString::from_str(spec.title), parent.mtm());
        // SAFETY: AppKit's font weights are process-lifetime constants.
        name.setFont(Some(&NSFont::systemFontOfSize_weight(10.0, unsafe {
            NSFontWeightSemibold
        })));
        name.setTextColor(Some(&color(INK, 1.0)));
        name.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        name.setAccessibilityElement(false);
        parent.addSubview(&name);
        // SAFETY: NSTextField's designated NSView initializer.
        let input: Retained<InputField> = unsafe {
            msg_send![InputField::alloc(parent.mtm()), initWithFrame: objc2_foundation::NSRect::ZERO]
        };
        input.setBezeled(true);
        input.setEditable(true);
        input.setSelectable(true);
        input.setUsesSingleLineMode(true);
        input.setAccessibilityIdentifier(Some(&NSString::from_str(spec.id)));
        input.setAccessibilityLabel(Some(&NSString::from_str(spec.accessible)));
        // SAFETY: Settings retains the delegate for the lifetime of the text fields.
        unsafe { input.setDelegate(Some(ProtocolObject::from_ref(observer))) };
        parent.addSubview(&input);
        let unit = label(parent, spec.unit, 10.0, false, MUTED);
        unit.setAccessibilityElement(false);
        let error = note(parent);
        error.setTextColor(Some(&color(DANGER, 1.0)));
        error.setFont(Some(&NSFont::systemFontOfSize(9.5)));
        Self {
            spec,
            name,
            input: Retained::into_super(input),
            unit,
            error,
        }
    }

    fn read(&self) -> Result<u16, String> {
        let text = self
            .input
            .currentEditor()
            .map_or_else(|| self.input.stringValue(), |editor| editor.string());
        let result = parse_field(&text.to_string(), self.spec);
        let error = result.as_ref().err().map_or("", String::as_str);
        value(&self.error, error);
        self.error.setHidden(error.is_empty());
        let help = if error.is_empty() {
            format!("{}–{} {}", self.spec.min, self.spec.max, self.spec.unit)
        } else {
            error.to_owned()
        };
        self.input
            .setAccessibilityHelp(Some(&NSString::from_str(&help)));
        result
    }

    fn write(&self, number: u16) {
        let new_value = NSString::from_str(&number.to_string());
        if let Some(editor) = self.input.currentEditor() {
            editor.setString(&new_value);
        }
        self.input.setStringValue(&new_value);
    }

    fn caption_height(&self, width: f64) -> f64 {
        self.name.cell().map_or(15.0, |cell| {
            cell.cellSizeForBounds(rect(0.0, 0.0, width, 1_000.0))
                .height
                .ceil()
                .max(15.0)
        })
    }

    fn layout(&self, x: f64, y: f64, width: f64, caption_height: f64, row_caption_height: f64) {
        self.name.setFrame(rect(x, y, width, caption_height));
        let y = y + row_caption_height;
        let unit_width = self.unit.cell().map_or(0.0, |cell| cell.cellSize().width);
        let input_width = (width - unit_width - 5.0).clamp(29.0, 46.0);
        self.input.setFrame(rect(x, y, input_width, 21.0));
        self.unit.setFrame(rect(
            x + input_width + 3.0,
            y + 3.0,
            width - input_width - 3.0,
            16.0,
        ));
        self.error.setFrame(rect(x, y + 23.0, width, 24.0));
    }
}

struct Settings {
    panel: Retained<Canvas>,
    fields: [SettingField; 4],
    note: Retained<NSTextField>,
    defaults: Retained<NSButton>,
    apply: Retained<NSButton>,
    _observer: Retained<EditObserver>,
}

impl Settings {
    fn new(parent: &NSView, owner: &std::rc::Weak<PomodoroCard>) -> Self {
        let panel = Canvas::new(parent.mtm(), None, 0.0);
        parent.addSubview(&panel);
        panel.setHidden(true);
        let observer = EditObserver::alloc(parent.mtm()).set_ivars(Box::new({
            let owner = owner.clone();
            move || {
                if let Some(owner) = owner.upgrade() {
                    owner.settings.read();
                }
            }
        }));
        // SAFETY: NSObject has no further initialization requirements.
        let observer: Retained<EditObserver> = unsafe { msg_send![super(observer), init] };
        let fields = FIELDS.map(|spec| SettingField::new(&panel, spec, &observer));
        let note = note(&panel);
        let defaults = button(&panel, "focus-settings-defaults", "Defaults", {
            let owner = owner.clone();
            move || {
                if let Some(owner) = owner.upgrade() {
                    owner.settings.write(PomodoroSettings::default());
                }
            }
        });
        let apply = button(&panel, "focus-settings-apply", "Apply", {
            let owner = owner.clone();
            move || {
                if let Some(owner) = owner.upgrade()
                    && let Some(settings) = owner.settings.read()
                {
                    owner.show_settings(false);
                    (owner.action)(FocusIntent::Timer(FocusAction::SetPomodoroSettings(
                        settings,
                    )));
                }
            }
        });
        primary(&apply);
        Self {
            panel,
            fields,
            note,
            defaults,
            apply,
            _observer: observer,
        }
    }

    fn read(&self) -> Option<PomodoroSettings> {
        let [focus, short, long, cadence] = self.fields.each_ref().map(SettingField::read);
        let settings = match (focus, short, long, cadence) {
            (Ok(focus), Ok(short), Ok(long), Ok(cadence)) => Some(PomodoroSettings {
                focus_minutes: focus,
                short_break_minutes: short,
                long_break_minutes: long,
                long_break_every: cadence,
            }),
            _ => None,
        };
        self.apply.setEnabled(settings.is_some());
        settings
    }

    fn write(&self, settings: PomodoroSettings) {
        let numbers = [
            settings.focus_minutes,
            settings.short_break_minutes,
            settings.long_break_minutes,
            settings.long_break_every,
        ];
        for (field, number) in self.fields.iter().zip(numbers) {
            field.write(number);
        }
        self.read();
    }

    fn layout(&self, width: f64, y: f64) -> f64 {
        if self.panel.isHidden() {
            return y;
        }
        let columns = if width >= 370.0 { 4 } else { 2 };
        let field_width = (width - 7.0 * (columns - 1) as f64) / columns as f64;
        let heights = self
            .fields
            .each_ref()
            .map(|field| field.caption_height(field_width));
        let mut after_fields = 0.0;
        for (row, heights) in self.fields.chunks(columns).zip(heights.chunks(columns)) {
            let row_caption_height = heights.iter().copied().fold(0.0, f64::max);
            for (column, (field, &caption_height)) in row.iter().zip(heights).enumerate() {
                field.layout(
                    column as f64 * (field_width + 7.0),
                    after_fields,
                    field_width,
                    caption_height,
                    row_caption_height,
                );
            }
            after_fields += row_caption_height + 46.0;
        }
        let buttons_y = place_note(&self.note, width, after_fields) + 3.0;
        self.defaults.setFrame(rect(0.0, buttons_y, 70.0, 26.0));
        self.apply.setFrame(rect(75.0, buttons_y, 56.0, 26.0));
        let height = buttons_y + 28.0;
        self.panel.setFrame(rect(0.0, y, width, height));
        y + height
    }
}

pub(crate) struct PomodoroCard {
    pub(crate) card: Card,
    phase: PhaseBadge,
    status: StatusBadge,
    countdown: Retained<NSTextField>,
    next: Retained<NSTextField>,
    progress: Retained<Canvas>,
    progress_percent: Cell<Option<u32>>,
    start: Retained<NSButton>,
    restart: Retained<NSButton>,
    skip: Retained<NSButton>,
    reset: Retained<NSButton>,
    cycle: Retained<NSTextField>,
    divider: Retained<Canvas>,
    dots: [Retained<Canvas>; 12],
    cycle_total: Retained<NSTextField>,
    settings_toggle: Retained<NSButton>,
    settings: Settings,
    notification: ErrorNotice,
    timer_status: Cell<TimerStatus>,
    phase_id: Cell<PomodoroPhase>,
    reset_armed: Cell<bool>,
    committed: Cell<PomodoroSettings>,
    action: Callback,
    relayout: SettingsRelayout,
}

impl PomodoroCard {
    pub(crate) fn new(
        mtm: MainThreadMarker,
        action: Callback,
        relayout: SettingsRelayout,
    ) -> Rc<Self> {
        Rc::new_cyclic(|owner: &std::rc::Weak<Self>| {
            let card = Card::new(mtm, "Pomodoro", LAVENDER);
            let parent = &card.body;
            let phase = PhaseBadge::new(parent, "focus-pomodoro-phase");
            let progress = Canvas::dial_ruler(mtm, LAVENDER);
            // SAFETY: The role is an AppKit constant and AX min/max are numeric objects.
            unsafe {
                progress.setAccessibilityRole(Some(NSAccessibilityProgressIndicatorRole));
                progress.setAccessibilityMinValue(Some(&NSNumber::new_u32(0)));
                progress.setAccessibilityMaxValue(Some(&NSNumber::new_u32(100)));
            }
            progress.setAccessibilityElement(true);
            parent.addSubview(&progress);
            let countdown = clock(parent, "focus-pomodoro-countdown");
            countdown.setTextColor(Some(&color(LAVENDER, 1.0)));
            let status = StatusBadge::new(parent, "focus-pomodoro-status");
            let next = label(parent, "", 10.0, false, MUTED);
            next.setAlignment(NSTextAlignment::Center);
            let start = button(parent, "focus-pomodoro-start", "Start", {
                let owner = owner.clone();
                move || {
                    if let Some(owner) = owner.upgrade() {
                        let action = if owner.timer_status.get() == TimerStatus::Running {
                            FocusAction::PausePomodoro
                        } else {
                            FocusAction::StartPomodoro
                        };
                        (owner.action)(FocusIntent::Timer(action));
                    }
                }
            });
            primary_tinted(&start, ButtonTone::Amber);
            let timer_button = |id, title, intent: FocusAction| {
                let action = action.clone();
                button(parent, id, title, move || {
                    action(FocusIntent::Timer(intent.clone()))
                })
            };
            let restart = timer_button(
                "focus-pomodoro-restart",
                "Restart",
                FocusAction::RestartPhase,
            );
            restart.setAccessibilityLabel(Some(&NSString::from_str("Restart phase")));
            let skip = timer_button("focus-pomodoro-skip", "Skip", FocusAction::SkipPhase);
            skip.setAccessibilityLabel(Some(&NSString::from_str("Skip phase")));
            let reset = button(parent, "focus-pomodoro-reset", "Reset progress", {
                let owner = owner.clone();
                move || {
                    if let Some(owner) = owner.upgrade() {
                        let armed = owner.reset_armed.get();
                        owner.arm_reset(!armed);
                        if armed {
                            (owner.action)(FocusIntent::Timer(FocusAction::ResetPomodoro));
                        }
                    }
                }
            });
            let cycle = label(parent, "Focus cycle", 10.5, true, INK);
            let divider = separator(parent);
            let dots = std::array::from_fn(|_| {
                let dot = Canvas::dot(mtm, LAVENDER);
                dot.setAccessibilityElement(false);
                parent.addSubview(&dot);
                dot
            });
            let cycle_total = aligned_label(parent, 10.0, true);
            let settings_toggle = button(parent, "focus-settings-toggle", "Settings", {
                let owner = owner.clone();
                move || {
                    if let Some(owner) = owner.upgrade() {
                        owner.show_settings(owner.settings.panel.isHidden());
                    }
                }
            });
            set_button_leading_symbol(&settings_toggle, "gearshape.fill", "slider.horizontal.3");
            caption(&settings_toggle, "Settings", "Timer settings");
            settings_toggle.setAccessibilityExpanded(false);
            let settings = Settings::new(parent, owner);
            let notification = ErrorNotice::new(parent);
            for control in [&start, &restart, &skip, &reset, &settings_toggle] {
                control.setEnabled(false);
            }
            Self {
                card,
                phase,
                status,
                countdown,
                next,
                progress,
                progress_percent: Cell::new(None),
                start,
                restart,
                skip,
                reset,
                cycle,
                divider,
                dots,
                cycle_total,
                settings_toggle,
                settings,
                notification,
                timer_status: Cell::new(TimerStatus::Idle),
                phase_id: Cell::new(PomodoroPhase::Focus),
                reset_armed: Cell::new(false),
                committed: Cell::new(PomodoroSettings::default()),
                action,
                relayout,
            }
        })
    }

    fn show_settings(&self, open: bool) {
        if open {
            self.settings.write(self.committed.get());
        } else if let Some(window) = self.settings.panel.window() {
            for field in &self.settings.fields {
                if field.input.currentEditor().is_some() {
                    // Ending the field editor leaves the disclosure a reachable keyboard target.
                    // SAFETY: The field owns the current field editor in this window.
                    unsafe { window.endEditingFor(Some(&field.input)) };
                    window.makeFirstResponder(Some(&self.settings_toggle));
                    break;
                }
            }
        }
        self.settings.panel.setHidden(!open);
        self.settings_toggle.setAccessibilityExpanded(open);
        if !open {
            scroll_to(&self.card.scroll, 0.0);
        }
        let accent = if self.phase_id.get() == PomodoroPhase::Focus {
            LAVENDER
        } else {
            MINT
        };
        set_button_tint(
            &self.settings_toggle,
            if open { accent } else { tokens::INK_PRIMARY },
            if open { 0.98 } else { 0.86 },
        );
        let first_input: &NSView = &self.settings.fields[0].input;
        (self.relayout)(open.then_some(first_input));
    }

    fn arm_reset(&self, armed: bool) {
        if self.reset_armed.replace(armed) != armed {
            destructive(&self.reset, armed);
        }
        let (title, name) = if armed {
            ("Confirm reset", "Confirm reset all Pomodoro progress")
        } else {
            ("Reset progress", "Reset all Pomodoro progress")
        };
        caption(&self.reset, title, name);
    }

    pub(crate) fn disarm_confirmation(&self) {
        self.arm_reset(false);
    }

    pub(crate) fn update(&self, controller: &FocusController, now: u64) -> bool {
        let timer = controller.pomodoro();
        let settings = controller.pomodoro_settings();
        self.committed.set(settings);
        let status_changed = self.timer_status.replace(timer.status) != timer.status;
        let phase_changed = self.phase_id.replace(timer.phase) != timer.phase;
        let fresh = timer.status == TimerStatus::Idle
            && timer.remaining_ms == timer.phase_duration_ms
            && timer.last_completion.is_none();
        let reset_available =
            !fresh || timer.phase != PomodoroPhase::Focus || timer.completed_focus_sessions > 0;
        if status_changed || phase_changed || !reset_available {
            self.arm_reset(false);
        } else {
            self.arm_reset(self.reset_armed.get());
        }
        let is_break = timer.phase != PomodoroPhase::Focus;
        let accent = if is_break { MINT } else { LAVENDER };
        primary_tinted(
            &self.start,
            if is_break {
                ButtonTone::Mint
            } else {
                ButtonTone::Amber
            },
        );
        self.countdown.setTextColor(Some(&color(accent, 1.0)));
        self.progress.set_accent(accent);
        if !self.settings.panel.isHidden() {
            set_button_tint(&self.settings_toggle, accent, 0.98);
        }

        let start_label = match timer.status {
            TimerStatus::Running => "Pause",
            TimerStatus::Paused => "Resume",
            TimerStatus::Idle => "Start",
        };
        let completion = timer
            .last_completion
            .as_ref()
            .filter(|_| timer.completion_visible_at(now))
            .map(|entry| format!("{} complete", entry.completed_phase.label()));
        caption(&self.start, start_label, start_label);
        self.start.setEnabled(true);
        self.restart.setEnabled(!fresh);
        self.skip.setEnabled(true);
        self.reset.setEnabled(reset_available);
        self.settings_toggle.setEnabled(true);
        let phase_changed_badge = self.phase.update(timer.phase, timer.status);
        let badge_changed = self.status.update(timer.status, completion.as_deref());
        let countdown = timer.countdown_at(now);
        value(&self.countdown, &countdown);
        fit_clock_max(&self.countdown, self.countdown.frame().size.width, 34.0);
        self.countdown
            .setAccessibilityLabel(Some(&NSString::from_str(&format!(
                "{} remaining",
                timer.phase.label()
            ))));
        value(
            &self.next,
            &format!("Next · {}", timer.next_phase(settings).label()),
        );
        let progress = timer.progress_at(now);
        let percent = (progress * 100.0).round() as u32;
        self.progress.set_fraction(progress);
        if self.progress_percent.replace(Some(percent)) != Some(percent) {
            // SAFETY: An NSNumber is the standard progress indicator AX value.
            unsafe {
                self.progress
                    .setAccessibilityValue(Some(&NSNumber::new_u32(percent)))
            };
        }
        self.progress
            .setAccessibilityLabel(Some(&NSString::from_str(&format!(
                "{} progress",
                timer.phase.label()
            ))));
        let cycle = timer.cycle_position(settings);
        value(
            &self.cycle_total,
            &format!(
                "{cycle} / {} · {}/{}/{}",
                settings.long_break_every,
                settings.focus_minutes,
                settings.short_break_minutes,
                settings.long_break_minutes,
            ),
        );
        self.cycle_total
            .setAccessibilityLabel(Some(&NSString::from_str(&format!(
                "{cycle} of {} focus sessions before long break, {} / {} / {} minutes",
                settings.long_break_every,
                settings.focus_minutes,
                settings.short_break_minutes,
                settings.long_break_minutes,
            ))));
        for (index, dot) in self.dots.iter().enumerate() {
            dot.setHidden(index >= usize::from(settings.long_break_every));
            dot.set_fraction(f64::from((index as u64) < cycle));
        }
        value(
            &self.settings.note,
            if timer.status == TimerStatus::Idle {
                "Applies before the next Start"
            } else {
                "Current timer keeps its duration"
            },
        );
        let feedback_changed = self.notification.update(controller.notification_error());
        status_changed || phase_changed || phase_changed_badge || badge_changed || feedback_changed
    }

    pub(crate) fn layout(&self, width: f64) -> f64 {
        // Top row: warm amber Focus pill (mint in break) on left, compact Settings pill on right.
        let icon_only = width < 172.0;
        let toggle_w = if icon_only { 28.0 } else { 78.0 };
        set_button_icon_mode(&self.settings_toggle, icon_only);
        self.settings_toggle.setFrame(rect(
            (width - toggle_w).max(0.0).round(),
            4.0,
            toggle_w,
            24.0,
        ));
        self.phase
            .place(0.0, 5.0, (width - toggle_w - 6.0).max(40.0));

        // Middle hero: 10pt gap → horizontal tick-ruler dial (32pt) → 8pt gap → 34pt tabular countdown.
        let dial_y = 38.0;
        let dial_h = 32.0;
        self.progress.setFrame(rect(0.0, dial_y, width, dial_h));
        let count_y = dial_y + dial_h + 8.0;
        self.countdown.setFrame(rect(0.0, count_y, width, 38.0));
        fit_clock_max(&self.countdown, width, 34.0);

        // Compact inline StatusBadge + "Next · Short break" (gracefully stacks with 4pt gap when narrow).
        let status_w = self.status.measured_width(width);
        let next_w = self
            .next
            .cell()
            .map_or(0.0, |cell| cell.cellSize().width.ceil())
            .min(width);
        let inline_gap = 6.0;
        let after_status = if status_w + inline_gap + next_w <= width {
            let row_y = count_y + 40.0;
            let total_w = status_w + inline_gap + next_w;
            let start_x = ((width - total_w) / 2.0).max(0.0).round();
            let placed_w = self.status.place_leading(start_x, row_y, status_w);
            self.next.setAlignment(NSTextAlignment::Left);
            self.next.setFrame(rect(
                start_x + placed_w + inline_gap,
                row_y + 3.0,
                (width - (start_x + placed_w + inline_gap)).max(0.0),
                14.0,
            ));
            row_y + 20.0
        } else {
            let status_y = count_y + 38.0;
            self.status
                .place_centered((width / 2.0).round(), status_y, width);
            let next_y = status_y + 20.0 + 4.0;
            self.next.setAlignment(NSTextAlignment::Center);
            self.next.setFrame(rect(0.0, next_y, width, 14.0));
            next_y + 14.0
        };

        // Action hierarchy: 12pt gap → Start/Pause (34pt) → 8pt → Restart/Skip (28pt) → 8pt → Reset (25pt).
        let actions_y = after_status + 12.0;
        let pill_w = width.min(240.0).round();
        let pill_x = ((width - pill_w) / 2.0).round();
        self.start.setFrame(rect(pill_x, actions_y, pill_w, 34.0));
        let half = ((pill_w - 8.0) / 2.0).floor();
        let secondary_y = actions_y + 34.0 + 8.0;
        self.restart.setFrame(rect(pill_x, secondary_y, half, 28.0));
        self.skip
            .setFrame(rect(pill_x + pill_w - half, secondary_y, half, 28.0));
        let reset_y = secondary_y + 28.0 + 8.0;
        self.reset.setFrame(rect(pill_x, reset_y, pill_w, 25.0));

        // Bottom Focus cycle row: 12pt above hairline divider, 7pt glowing dots (6pt spacing),
        // crisp right-aligned "0 / 4 · 25/5/15" summary.
        let divider_y = reset_y + 25.0 + 12.0;
        self.divider.setFrame(rect(0.0, divider_y, width, 1.0));
        let y = divider_y + 7.0;
        let label_w = self
            .cycle
            .cell()
            .map_or(62.0, |cell| cell.cellSize().width.ceil())
            .min(width);
        let summary_w = self
            .cycle_total
            .cell()
            .map_or(82.0, |cell| cell.cellSize().width.ceil())
            .min(width);
        let summary_inline = width >= label_w + 8.0 + summary_w;
        let dot_y = if summary_inline {
            self.cycle.setFrame(rect(0.0, y, label_w, 15.0));
            self.cycle_total.setAlignment(NSTextAlignment::Right);
            self.cycle_total.setFrame(rect(
                label_w + 4.0,
                y,
                (width - label_w - 4.0).max(0.0),
                15.0,
            ));
            y + 17.0
        } else {
            self.cycle.setFrame(rect(0.0, y, width, 15.0));
            self.cycle_total.setAlignment(NSTextAlignment::Left);
            self.cycle_total.setFrame(rect(0.0, y + 15.0, width, 14.0));
            y + 31.0
        };
        let count = usize::from(self.committed.get().long_break_every).max(1);
        let max_step = if count > 1 {
            ((width - 7.0) / (count - 1) as f64).clamp(8.5, 13.0)
        } else {
            13.0
        };
        for (index, dot) in self.dots.iter().enumerate() {
            // 9×9 frame wraps a 7×7 core dot with a 1pt soft amber glow halo.
            dot.setFrame(rect(index as f64 * max_step - 1.0, dot_y, 9.0, 9.0));
        }
        let after_cycle = dot_y + 9.0 + 2.0;
        let settings_y = if self.settings.panel.isHidden() {
            after_cycle
        } else {
            after_cycle + 10.0
        };
        let after_settings = self.settings.layout(width, settings_y);
        self.notification.layout(width, after_settings + 4.0) + 4.0
    }

    pub(crate) fn controls(&self) -> impl Iterator<Item = &NSControl> {
        let buttons: [&NSControl; 5] = [
            &self.start,
            &self.restart,
            &self.skip,
            &self.reset,
            &self.settings_toggle,
        ];
        let actions: [&NSControl; 2] = [&self.settings.defaults, &self.settings.apply];
        buttons
            .into_iter()
            .chain(
                self.settings
                    .fields
                    .iter()
                    .map(|field| &**field.input as &NSControl),
            )
            .chain(actions)
    }
}

#[cfg(test)]
mod tests {
    use super::{FIELDS, parse_field};

    #[test]
    fn setting_ranges_and_required_whole_numbers() {
        assert_eq!(parse_field(" 120 ", FIELDS[0]), Ok(120));
        assert_eq!(parse_field("61", FIELDS[1]).unwrap_err(), "1–60");
        assert_eq!(parse_field("9999999", FIELDS[2]).unwrap_err(), "1–120");
        assert_eq!(parse_field("1", FIELDS[3]).unwrap_err(), "2–12");
        assert_eq!(parse_field("-5", FIELDS[0]).unwrap_err(), "1–120");
        for invalid in ["", "1.5", "2e1", "--5"] {
            assert_eq!(
                parse_field(invalid, FIELDS[0]).unwrap_err(),
                "Whole number required"
            );
        }
    }
}
