use std::rc::Rc;
use std::time::Duration;

use halo_design::{icons, tokens};
use halo_pet::{Presence, SpriteFrame, SpriteRenderer, SpriteSurface};
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSFontWeightSemibold, NSImageView,
    NSPopUpButton, NSResponder, NSTextField, NSView,
};
use objc2_foundation::{NSObject, NSRect};

use super::controls::{ButtonStyle, Control, FlippedView, LabelKind, label, line_height, rect};
use super::paint::Mark;
use super::{Confirmation, Inner};
use crate::{
    AssertionStatus, AwakeMode, AwakeTarget, BatteryPreference, ClosedLidStatus, DisplayStatus,
    MOTION_STATES, Motion, MotionMap, PartCategory, Permission, PermissionStatus, PetIdentity,
    PetPreviewStatus, PetSize, PreferenceEdit, SetupAction, SetupSection, SetupSettings,
    SetupStatus, ShellFinish,
};

pub(super) const THRESHOLD_ID: &str = "setup-battery-threshold";
const GAP: f64 = 8.0;
const PAGE_PAD_X: f64 = 16.0;
const PAGE_TOP_PAD: f64 = 14.0;
const PAGE_BOTTOM_PAD: f64 = 16.0;
const HEADING_AFTER_GAP: f64 = 14.0;
const SETTING_ROW_GAP: f64 = 12.0;
const SUBHEADING_BEFORE_GAP: f64 = 18.0;
const CONTROL_HEIGHT: f64 = 28.0;
const THUMBNAIL: f64 = 42.0;
const ICON_SIZE: f64 = 15.0;

struct Sprite {
    renderer: Rc<SpriteRenderer>,
    frame: SpriteFrame,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupThumbnail"]
    #[ivars = Sprite]
    struct Thumbnail;

    impl Thumbnail {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            self.ivars().renderer.draw(&self.ivars().frame, self.bounds(), None);
        }
    }
);

struct Row {
    title: Retained<NSTextField>,
    detail: Option<Retained<NSTextField>>,
    controls: Vec<Control>,
    thumbnail: Option<Retained<Thumbnail>>,
    icon: Option<Retained<NSImageView>>,
    style: RowStyle,
}

#[derive(Clone, Copy)]
enum RowStyle {
    Heading,
    Setting,
    Confirmation,
}

pub(super) struct Page {
    pub(super) view: Retained<FlippedView>,
    rows: Vec<Row>,
}

impl Page {
    pub(super) fn build(inner: &Inner, section: SetupSection) -> Self {
        let mut page = Self {
            view: FlippedView::new(inner.mtm),
            rows: Vec::new(),
        };
        let status = inner.status.borrow();
        let settings = inner.settings.borrow();
        let default = SetupSettings::from_snapshot(&Default::default());
        let settings = settings.as_ref().unwrap_or(&default);
        let mut builder = Builder {
            page: &mut page,
            inner,
            editable: inner.settings.borrow().is_some(),
        };
        let (name, detail) = match section {
            SetupSection::Permissions => (
                "Permissions",
                "Camera and notification access for Focus and Movement Break",
            ),
            SetupSection::Pet => ("Pet", "Companion identity and completion preview"),
            SetupSection::Display => ("Display", "Screen placement and power behavior"),
        };
        builder.heading(name, detail);
        if let Some(error) = inner.store_error.borrow().as_ref() {
            builder.row(
                "Settings",
                error,
                vec![builder.button(
                    "setup-reload-settings",
                    "Reload",
                    "Reload settings",
                    true,
                    |inner| {
                        let _ = inner.read_settings();
                        inner.render(false);
                    },
                )],
            );
        }
        match section {
            SetupSection::Permissions => builder.permissions(&status),
            SetupSection::Pet => builder.pet(settings, &status),
            SetupSection::Display => builder.display(settings, &status),
        }
        page
    }

    pub(super) fn controls(&self) -> impl Iterator<Item = &Control> {
        self.rows.iter().flat_map(|row| &row.controls)
    }

    pub(super) fn layout(&self, width: f64) {
        let content = (width - 2.0 * PAGE_PAD_X).max(0.0);
        let mut y = PAGE_TOP_PAD;
        let mut marks = Vec::with_capacity(self.rows.len());
        for (index, row) in self.rows.iter().enumerate() {
            let next_style = self.rows.get(index + 1).map(|next| next.style);
            let top = y;
            let padding = if matches!(row.style, RowStyle::Confirmation) {
                10.0
            } else {
                0.0
            };
            let left = PAGE_PAD_X + padding;
            let row_width = (content - 2.0 * padding).max(0.0);
            y += padding;
            let start = y;
            let group_width = row
                .controls
                .iter()
                .map(|control| control.width + GAP)
                .sum::<f64>();
            let minimum_copy = if row.detail.is_none() { 94.0 } else { 168.0 };
            let beside = !row.controls.is_empty() && row_width - group_width >= minimum_copy;
            let copy_width = if beside {
                row_width - group_width
            } else {
                row_width
            };
            let inset = if let Some(thumbnail) = &row.thumbnail {
                thumbnail.setFrame(rect(left, start, THUMBNAIL, THUMBNAIL));
                THUMBNAIL + GAP
            } else if let Some(icon) = &row.icon {
                icon.setFrame(rect(left, start + 1.5, ICON_SIZE, ICON_SIZE));
                ICON_SIZE + 6.0
            } else {
                0.0
            };
            y += position_label(&row.title, left + inset, y, copy_width - inset);
            if let Some(detail) = &row.detail {
                y += 3.0;
                y += position_label(detail, left + inset, y, copy_width - inset);
            }
            if row.thumbnail.is_some() {
                y = y.max(start + THUMBNAIL);
            }
            let mut x = if beside {
                left + copy_width + GAP
            } else {
                left
            };
            let mut control_y = if beside {
                start + ((y - start - CONTROL_HEIGHT) / 2.0).max(0.0)
            } else {
                y + 6.0
            };
            for control in &row.controls {
                let width = control.width.min(row_width);
                if x > left && x + width > left + row_width + 0.5 {
                    x = left;
                    control_y += CONTROL_HEIGHT + 4.0;
                }
                control
                    .view
                    .setFrame(rect(x, control_y, width, CONTROL_HEIGHT));
                x += width + GAP;
                y = y.max(control_y + CONTROL_HEIGHT);
            }
            y += padding;
            match row.style {
                RowStyle::Heading => y += HEADING_AFTER_GAP,
                RowStyle::Setting => match next_style {
                    Some(RowStyle::Setting) => {
                        marks.push(Mark::Separator(rect(
                            left,
                            y + SETTING_ROW_GAP / 2.0,
                            row_width,
                            0.5,
                        )));
                        y += SETTING_ROW_GAP;
                    }
                    Some(RowStyle::Heading) => y += SUBHEADING_BEFORE_GAP,
                    Some(RowStyle::Confirmation) => y += SETTING_ROW_GAP,
                    None => {}
                },
                RowStyle::Confirmation => {
                    marks.push(Mark::Confirmation(rect(PAGE_PAD_X, top, content, y - top)));
                    if next_style.is_some() {
                        y += SETTING_ROW_GAP;
                    }
                }
            }
        }
        self.view
            .setFrame(rect(0.0, 0.0, width, y + PAGE_BOTTOM_PAD));
        self.view.set_marks(marks);
    }
}

fn position_label(label: &NSTextField, x: f64, y: f64, width: f64) -> f64 {
    let height = line_height(label, width.max(1.0));
    label.setFrame(rect(x, y, width, height));
    height
}

struct Builder<'a> {
    page: &'a mut Page,
    inner: &'a Inner,
    editable: bool,
}

impl Builder<'_> {
    fn mtm(&self) -> MainThreadMarker {
        self.inner.mtm
    }

    fn row(&mut self, title: &str, detail: &str, controls: Vec<Control>) {
        self.append(title, detail, controls, None, RowStyle::Setting);
    }

    fn icon_row(&mut self, symbol: &str, title: &str, detail: &str, controls: Vec<Control>) {
        self.append(title, detail, controls, Some(symbol), RowStyle::Setting);
    }

    fn heading(&mut self, title: &str, detail: &str) {
        self.append(title, detail, Vec::new(), None, RowStyle::Heading);
    }

    fn append(
        &mut self,
        title: &str,
        detail: &str,
        controls: Vec<Control>,
        symbol: Option<&str>,
        style: RowStyle,
    ) {
        let kind = if matches!(style, RowStyle::Heading) {
            LabelKind::Heading
        } else {
            LabelKind::Title
        };
        let title = label(self.mtm(), title, kind);
        self.page.view.addSubview(&title);
        let detail = (!detail.is_empty()).then(|| {
            let field = label(self.mtm(), detail, LabelKind::Detail);
            self.page.view.addSubview(&field);
            field
        });
        let icon = symbol.and_then(|name| {
            // SAFETY: AppKit font weights are process-lifetime constants.
            let weight = unsafe { NSFontWeightSemibold };
            icons::sf_symbol_view(
                &self.page.view,
                NSRect::ZERO,
                name,
                12.5,
                weight,
                tokens::INK_PRIMARY,
                0.88,
            )
        });
        for control in &controls {
            self.page.view.addSubview(&control.view);
        }
        self.page.rows.push(Row {
            title,
            detail,
            controls,
            thumbnail: None,
            icon,
            style,
        });
    }

    fn button(
        &self,
        id: &'static str,
        title: &str,
        label: &str,
        enabled: bool,
        invoke: impl Fn(&Inner) + 'static,
    ) -> Control {
        let weak = self.inner.weak.clone();
        Control::button(self.mtm(), id, title, label, enabled, move || {
            if let Some(inner) = weak.upgrade() {
                invoke(&inner);
            }
        })
    }

    fn action(
        &self,
        id: &'static str,
        title: &str,
        label: &str,
        action: impl Fn() -> SetupAction + 'static,
        enabled: bool,
    ) -> Control {
        self.button(id, title, label, enabled, move |inner| {
            (inner.on_action)(action())
        })
    }

    fn edit_popup(
        &self,
        id: &'static str,
        choices: &[impl AsRef<str>],
        selected: usize,
        label: &str,
        edit: impl Fn(usize) -> Option<PreferenceEdit> + 'static,
    ) -> Control {
        let weak = self.inner.weak.clone();
        Control::popup(
            self.mtm(),
            id,
            label,
            choices,
            selected,
            self.editable,
            move |index| {
                if let (Some(inner), Some(edit)) = (weak.upgrade(), edit(index)) {
                    inner.save(edit);
                }
            },
        )
    }

    fn edit_segments(
        &self,
        id: &'static str,
        choices: &[&str],
        selected: usize,
        label: &str,
        edit: impl Fn(usize) -> Option<PreferenceEdit> + 'static,
    ) -> Control {
        let weak = self.inner.weak.clone();
        let control = Control::segments(self.mtm(), id, label, choices, selected, move |index| {
            if let (Some(inner), Some(edit)) = (weak.upgrade(), edit(index)) {
                inner.save(edit);
            }
        });
        control.view.setEnabled(self.editable);
        control
    }

    fn edit_check(
        &self,
        id: &'static str,
        label: &str,
        checked: bool,
        edit: fn(bool) -> PreferenceEdit,
    ) -> Control {
        let weak = self.inner.weak.clone();
        Control::checkbox(
            self.mtm(),
            id,
            "On",
            label,
            self.editable,
            checked,
            move |enabled| {
                if let Some(inner) = weak.upgrade() {
                    inner.save(edit(enabled));
                }
            },
        )
    }

    fn permissions(&mut self, status: &SetupStatus) {
        self.permission(Permission::Camera, &status.camera);
        self.permission(Permission::Notifications, &status.notifications);
    }

    fn permission(&mut self, permission: Permission, status: &PermissionStatus) {
        let (symbol, title, id, hint) = match permission {
            Permission::Camera => (
                "camera.fill",
                "Camera",
                "setup-camera-settings",
                "Movement uses the camera only after you choose a specific exercise.",
            ),
            Permission::Notifications => (
                "bell.fill",
                "Notifications",
                "setup-notification-settings",
                "Notifications can deliver Focus completion alerts.",
            ),
        };
        let (state, enabled) = match status {
            PermissionStatus::Unavailable => ("Unavailable".into(), false),
            PermissionStatus::NotDetermined => ("Not requested".into(), true),
            PermissionStatus::Allowed => ("Allowed".into(), true),
            PermissionStatus::Denied => ("Denied".into(), true),
            PermissionStatus::Restricted => ("Restricted".into(), true),
            PermissionStatus::Failed(error) => {
                (detail_with("Could not read permission", error), true)
            }
        };
        self.icon_row(
            symbol,
            title,
            &format!("{state}. {hint}"),
            vec![self.action(
                id,
                "System Settings…",
                &format!("Open {title} settings"),
                move || SetupAction::OpenPermissionSettings(permission),
                enabled,
            )],
        );
    }

    fn confirmation(&mut self, title: &str, detail: &str, action: &str, id: &'static str) {
        let weak = self.inner.weak.clone();
        let cancel = Control::styled_button(
            self.mtm(),
            "setup-cancel-confirmation",
            "Cancel",
            "Cancel confirmation",
            ButtonStyle::Cancel,
            move || {
                if let Some(inner) = weak.upgrade() {
                    inner.cancel_confirmation();
                }
            },
        );
        let weak = self.inner.weak.clone();
        let confirm = Control::styled_button(
            self.mtm(),
            id,
            action,
            title,
            ButtonStyle::Confirm,
            move || {
                if let Some(inner) = weak.upgrade() {
                    inner.confirm();
                }
            },
        );
        self.append(
            title,
            detail,
            vec![cancel, confirm],
            None,
            RowStyle::Confirmation,
        );
    }

    fn pet(&mut self, settings: &SetupSettings, status: &SetupStatus) {
        let pets = [PetIdentity::HaloBot, PetIdentity::Haloform];
        let (preview, detail, enabled) = match &status.pet_preview {
            PetPreviewStatus::Unavailable => ("Preview", "Preview unavailable".into(), false),
            PetPreviewStatus::Ready => ("Preview", "Used across Agent Halo".into(), true),
            PetPreviewStatus::Showing => ("Showing", "Preview is open".into(), false),
            PetPreviewStatus::Stale => (
                "Update preview",
                "Preview is showing the previous Pet choices".into(),
                true,
            ),
            PetPreviewStatus::Failed(error) => {
                ("Retry preview", detail_with("Preview failed", error), true)
            }
        };
        self.row(
            match settings.pet {
                PetIdentity::HaloBot => "Halo Bot",
                PetIdentity::Haloform => "Haloform",
            },
            &detail,
            vec![
                self.edit_popup(
                    "setup-pet-picker",
                    &["Halo Bot", "Haloform"],
                    usize::from(settings.pet == PetIdentity::Haloform),
                    "Pet identity",
                    move |index| pets.get(index).copied().map(PreferenceEdit::Pet),
                ),
                self.action(
                    "setup-preview-pet",
                    preview,
                    "Preview floating Pet",
                    || SetupAction::PreviewPet,
                    enabled,
                ),
            ],
        );
        match self
            .inner
            .pet_art
            .get_or_init(|| SpriteRenderer::new(self.mtm()).map(Rc::new))
        {
            Ok(renderer) => {
                let frame = SpriteFrame::sample(
                    settings.pet,
                    settings.loadout,
                    SpriteSurface::Session,
                    Presence::default(),
                    MotionMap::default(),
                    Duration::ZERO,
                    true,
                );
                let view = Thumbnail::alloc(self.mtm()).set_ivars(Sprite {
                    renderer: renderer.clone(),
                    frame,
                });
                // SAFETY: NSView's designated frame initializer.
                let view: Retained<Thumbnail> =
                    unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] };
                self.page.view.addSubview(&view);
                self.page.rows.last_mut().unwrap().thumbnail = Some(view);
            }
            Err(error) => self.row("Pet artwork", &error.to_string(), vec![]),
        }
        if settings.pet == PetIdentity::HaloBot {
            self.heading(
                "Halo Bot loadout",
                &format!(
                    "{} · used across Agent Halo",
                    settings.loadout.to_string().to_uppercase()
                ),
            );
            let titles = ["Eyes", "Head", "Body", "Top"];
            let ids = [
                "setup-pet-eyes",
                "setup-pet-head",
                "setup-pet-body",
                "setup-pet-top",
            ];
            for ((part, name), id) in PartCategory::ALL.into_iter().zip(titles).zip(ids) {
                let choices: Vec<_> = part
                    .names()
                    .iter()
                    .map(|name| name.replace('-', " "))
                    .collect();
                self.row(
                    name,
                    "",
                    vec![self.edit_popup(
                        id,
                        &choices,
                        settings.loadout.part(part),
                        &format!("Halo Bot {name}"),
                        move |index| Some(PreferenceEdit::PetPart(part, index)),
                    )],
                );
            }
        }
        let sizes = [PetSize::Small, PetSize::Medium, PetSize::Large];
        self.icon_row(
            "arrow.up.left.and.arrow.down.right",
            "Completion Pet size",
            "Changes only the floating Pet",
            vec![
                self.edit_segments(
                    "setup-pet-size",
                    &["1×", "1.5×", "2×"],
                    sizes
                        .iter()
                        .position(|&size| size == settings.pet_size)
                        .unwrap(),
                    "Completion Pet size",
                    move |index| sizes.get(index).copied().map(PreferenceEdit::PetSize),
                ),
            ],
        );
        self.icon_row(
            "sparkles",
            "Completion Pet",
            if settings.completion_pet {
                "Show the floating Pet after a Focus session"
            } else {
                "Use the completion notification when available"
            },
            vec![self.edit_check(
                "setup-completion-pet",
                "Completion Pet",
                settings.completion_pet,
                PreferenceEdit::CompletionPet,
            )],
        );
        self.icon_row(
            "figure.walk",
            "Offer movement after Focus",
            "The camera opens only after you choose an exercise. Pose analysis stays on this Mac. The app saves neither video nor audio.",
            vec![self.edit_check(
                "setup-movement-offer",
                "Offer movement after Focus",
                settings.movement_offer,
                PreferenceEdit::MovementOffer,
            )],
        );
        self.icon_row(
            "waveform.path",
            "Pet motion mapping",
            "Choose body motion per state. Status and Signal stay the same.",
            vec![self.button(
                "setup-reset-motion",
                "Reset",
                "Reset Pet motion mapping",
                self.editable && settings.motion != MotionMap::default(),
                |inner| inner.save(PreferenceEdit::ResetPetMotion),
            )],
        );
        let ids = [
            "setup-motion-idle",
            "setup-motion-working",
            "setup-motion-attention",
            "setup-motion-done",
            "setup-motion-error",
        ];
        let names = ["Idle", "Working", "Needs input", "Done", "Error"];
        for ((state, name), id) in MOTION_STATES.into_iter().zip(names).zip(ids) {
            let selected = Motion::ALL
                .iter()
                .position(|&motion| motion == settings.motion.get(state))
                .unwrap();
            self.row(
                name,
                "",
                vec![self.edit_popup(
                    id,
                    &names,
                    selected,
                    &format!("{name} Pet state motion"),
                    move |index| {
                        Motion::ALL
                            .get(index)
                            .copied()
                            .map(|motion| PreferenceEdit::PetMotion(state, motion))
                    },
                )],
            );
        }
    }

    fn display(&mut self, settings: &SetupSettings, status: &SetupStatus) {
        let finish_button = |finish: ShellFinish, id: &'static str, title: &str| {
            let weak = self.inner.weak.clone();
            Control::toggle_button(
                self.mtm(),
                id,
                title,
                &format!("Shell finish: {title}"),
                self.editable,
                settings.shell_finish == finish,
                move || {
                    if let Some(inner) = weak.upgrade() {
                        inner.save(PreferenceEdit::ShellFinish(finish));
                    }
                },
            )
        };
        self.icon_row(
            "circle.lefthalf.filled",
            "Shell finish",
            "OLED Black (Leanest · lowest GPU/battery) or Dynamic Glass (Auto-switches to OLED Black in Low Power Mode)",
            vec![
                finish_button(
                    ShellFinish::OledBlack,
                    "setup-finish-oled-black",
                    "OLED Black",
                ),
                finish_button(
                    ShellFinish::DynamicGlass,
                    "setup-finish-dynamic-glass",
                    "Dynamic Glass",
                ),
            ],
        );
        let refresh = self.action(
            "setup-refresh-displays",
            "Refresh",
            "Refresh displays",
            || SetupAction::RefreshDisplays,
            !matches!(
                status.display,
                DisplayStatus::Unavailable | DisplayStatus::Loading
            ),
        );
        let mut controls = Vec::new();
        let detail = match &status.display {
            DisplayStatus::Unavailable => "Display controls unavailable".into(),
            DisplayStatus::Loading => "Reading connected displays…".into(),
            DisplayStatus::Failed(error) => detail_with("Could not read displays", error),
            DisplayStatus::Ready {
                displays,
                active_id,
                fallback,
            } => {
                let active = displays
                    .iter()
                    .find(|display| Some(&display.preference.id) == active_id.as_ref());
                let mut choices = vec!["Automatic (Primary)".into()];
                let mut targets = vec![Some(PreferenceEdit::Display(None))];
                let mut selected = 0;
                let exact = settings.display.as_ref().and_then(|saved| {
                    displays
                        .iter()
                        .position(|display| display.preference.id == saved.id)
                });
                for (index, display) in displays.iter().enumerate() {
                    let preference = &display.preference;
                    let heading = if display.primary {
                        format!("{} (Primary)", preference.name)
                    } else {
                        preference.name.clone()
                    };
                    let choice = detail_with(&heading, &display.resolution);
                    // NSPopUpButton ignores duplicate titles. Keep each physical output selectable.
                    let choice = if choices.contains(&choice) {
                        format!("{choice} · {}", preference.id)
                    } else {
                        choice
                    };
                    choices.push(choice);
                    let fingerprint_match = exact.is_none()
                        && !fallback
                        && Some(&preference.id) == active_id.as_ref()
                        && settings
                            .display
                            .as_ref()
                            .is_some_and(|saved| preference.fingerprint == saved.fingerprint);
                    if exact == Some(index) || fingerprint_match {
                        selected = choices.len() - 1;
                    }
                    targets.push(Some(PreferenceEdit::Display(Some(preference.clone()))));
                }
                let missing = settings.display.as_ref().filter(|_| selected == 0);
                if let Some(saved) = missing {
                    choices.push(format!("Unavailable: {}", display_name(&saved.name)));
                    targets.push(None);
                    selected = choices.len() - 1;
                }
                let mut popup = self.edit_popup(
                    "setup-display-picker",
                    &choices,
                    selected,
                    "Target display",
                    move |index| targets.get(index).cloned().flatten(),
                );
                popup.width = 220.0;
                popup.view.setEnabled(
                    self.editable && (!displays.is_empty() || settings.display.is_some()),
                );
                if missing.is_some() {
                    let popup = popup.view.downcast_ref::<NSPopUpButton>().unwrap();
                    if let Some(item) = popup.itemAtIndex(selected as isize) {
                        item.setEnabled(false);
                    }
                    popup.setAutoenablesItems(false);
                }
                controls.push(popup);
                match (missing, active) {
                    (Some(saved), Some(active)) => format!(
                        "{} unavailable · using {}",
                        display_name(&saved.name),
                        active.preference.name
                    ),
                    (Some(saved), None) => format!(
                        "{} unavailable · no connected display",
                        display_name(&saved.name)
                    ),
                    (None, Some(active)) => {
                        detail_with(&active.preference.name, &active.resolution)
                    }
                    _ => "No connected display found".into(),
                }
            }
        };
        controls.push(refresh);
        self.icon_row("display", "Target display", &detail, controls);
        self.awake(
            AwakeTarget::Display,
            settings.display_awake,
            &status.display_awake,
        );
        self.awake(
            AwakeTarget::System,
            settings.system_awake,
            &status.system_awake,
        );
        self.timed_awake(status.timed_awake_remaining_secs);
        self.battery(settings, status);
        self.closed_lid(&status.closed_lid);
        self.icon_row(
            "tray.and.arrow.down",
            "Notch File Tray",
            "Drag files to the notch to stage, copy paths, zip to Desktop, or drag into agent chats. Off uses zero overhead.",
            vec![self.edit_check(
                "setup-file-tray",
                "Enable Notch File Tray",
                settings.file_tray_enabled,
                PreferenceEdit::FileTrayEnabled,
            )],
        );
    }

    fn timed_awake(&mut self, remaining_secs: Option<u64>) {
        let detail = if let Some(secs) = remaining_secs {
            let mins = secs.div_ceil(60).max(1);
            if mins >= 60 {
                format!(
                    "Active · {}h {}m left (overrides On/Agent/Off until timer ends)",
                    mins / 60,
                    mins % 60
                )
            } else {
                format!("Active · {mins}m left (overrides On/Agent/Off until timer ends)")
            }
        } else {
            "Temporarily keep display and system awake without changing saved modes.".into()
        };
        let mut controls = vec![
            self.action(
                "setup-timed-awake-30",
                "30m",
                "Stay awake for 30 minutes",
                || SetupAction::StartTimedAwake(30),
                true,
            ),
            self.action(
                "setup-timed-awake-60",
                "1h",
                "Stay awake for 1 hour",
                || SetupAction::StartTimedAwake(60),
                true,
            ),
            self.action(
                "setup-timed-awake-120",
                "2h",
                "Stay awake for 2 hours",
                || SetupAction::StartTimedAwake(120),
                true,
            ),
        ];
        if remaining_secs.is_some() {
            controls.push(self.action(
                "setup-timed-awake-cancel",
                "Cancel",
                "Cancel timed stay awake",
                || SetupAction::CancelTimedAwake,
                true,
            ));
        }
        self.icon_row(
            "clock.badge.checkmark",
            "Timed stay awake",
            &detail,
            controls,
        );
    }

    fn awake(&mut self, target: AwakeTarget, mode: AwakeMode, status: &AssertionStatus) {
        let (symbol, name, id) = match target {
            AwakeTarget::Display => ("cup.and.saucer.fill", "display", "setup-display-awake"),
            AwakeTarget::System => ("bolt.fill", "system", "setup-system-awake"),
        };
        let title = format!("Keep {name} awake");
        let state = match status {
            AssertionStatus::Unavailable => "Native status unavailable".into(),
            AssertionStatus::Applying => "Applying…".into(),
            AssertionStatus::Failed(error) => detail_with("Unavailable", error),
            AssertionStatus::Active => "Active".into(),
            AssertionStatus::Standby if mode == AwakeMode::Off => "Off".into(),
            AssertionStatus::Standby => "Standby".into(),
        };
        let policy = match mode {
            AwakeMode::On => format!("Prevent {name} idle sleep while Agent Halo is running."),
            AwakeMode::Agent => {
                format!("Prevent {name} idle sleep while an agent session is working.")
            }
            AwakeMode::Off => format!("The {name} follows macOS idle settings."),
        };
        let selected = AwakeMode::ALL
            .iter()
            .position(|&item| item == mode)
            .unwrap();
        self.icon_row(
            symbol,
            &title,
            &format!("{state} · {policy}"),
            vec![self.edit_segments(
                id,
                &["On", "Agent", "Off"],
                selected,
                &title,
                move |index| {
                    AwakeMode::ALL
                        .get(index)
                        .copied()
                        .map(|mode| PreferenceEdit::Awake(target, mode))
                },
            )],
        );
    }

    fn battery(&mut self, settings: &SetupSettings, status: &SetupStatus) {
        let battery = &status.battery;
        self.icon_row(
            "battery.25percent",
            "Critical battery sleep",
            "Halo requests system sleep at 15% or less on battery, even when a keep-awake mode is on.",
            vec![],
        );
        let preference = battery.preference.unwrap_or(BatteryPreference {
            armed: false,
            ..settings.battery
        });
        let pending = battery.pending || self.inner.battery_pending.get();
        let draft = self.inner.battery_draft.borrow();
        let enabled = battery.preference.is_some()
            && !pending
            && (preference.armed
                || (self.editable
                    && battery.supported
                    && battery.can_arm
                    && draft.as_ref().is_none_or(|draft| {
                        parse_percent(draft) == Some(preference.threshold_percent)
                    })));
        let edited = draft
            .clone()
            .unwrap_or_else(|| preference.threshold_percent.to_string());
        let threshold = Control::input(
            self.mtm(),
            THRESHOLD_ID,
            "Optional sleep threshold percent",
            &edited,
            self.editable
                && battery.supported
                && battery.can_edit_threshold
                && !preference.armed
                && !pending,
            {
                let weak = self.inner.weak.clone();
                move |value| {
                    if let Some(inner) = weak.upgrade() {
                        inner.save_threshold(value);
                    }
                }
            },
        );
        let armed = Control::checkbox(
            self.mtm(),
            "setup-battery-armed",
            "On",
            "Arm optional one-shot sleep",
            enabled,
            preference.armed,
            {
                let weak = self.inner.weak.clone();
                move |enabled| {
                    if let Some(inner) = weak.upgrade() {
                        inner.set_battery_armed(enabled);
                    }
                }
            },
        );
        let recharge = "Armed · waits for recharge above 15%";
        let detail = if let Some(error) = &battery.error {
            detail_with(
                if battery.waiting_for_recharge {
                    recharge
                } else {
                    "Power status"
                },
                error,
            )
        } else if pending {
            "Applying…".into()
        } else if battery.waiting_for_recharge {
            recharge.into()
        } else if preference.armed {
            "Armed".into()
        } else if !battery.supported {
            "Battery status unavailable".into()
        } else {
            "Off".into()
        };
        let arm_hint = if battery.waiting_for_recharge {
            ""
        } else {
            " Arming may sleep immediately."
        };
        self.row(
            "Optional low-battery sleep",
            &format!(
                "{detail}. Requests sleep once below {}% on battery. Choose 17% or higher to sleep earlier. Edit while Off.{arm_hint}",
                preference.threshold_percent,
            ),
            vec![threshold, armed],
        );
        if let Some(notice) = self.inner.battery_notice.borrow().as_ref() {
            self.row("Low-battery sleep", notice, vec![]);
        }
    }

    fn closed_lid(&mut self, status: &ClosedLidStatus) {
        let (detail, title, enabled, stop) = match status {
            ClosedLidStatus::Unavailable => (
                "Closed-lid controls unavailable".into(),
                "Turn On…",
                false,
                false,
            ),
            ClosedLidStatus::Off => (
                "Off · follows normal macOS sleep".into(),
                "Turn On…",
                true,
                false,
            ),
            ClosedLidStatus::Authorizing => (
                "Awaiting administrator approval".into(),
                "Cancel",
                true,
                true,
            ),
            ClosedLidStatus::Active => (
                "On · restore normal sleep before storing your Mac".into(),
                "Turn Off",
                true,
                true,
            ),
            ClosedLidStatus::Restoring => {
                ("Restoring normal sleep…".into(), "Restoring…", false, true)
            }
            ClosedLidStatus::StartFailed(error) => (
                detail_with("Could not turn on", error),
                "Retry…",
                true,
                false,
            ),
            ClosedLidStatus::RestoreFailed(error) => (
                detail_with("Could not confirm restoration", error),
                "Retry restore",
                true,
                true,
            ),
        };
        self.icon_row(
            "laptopcomputer",
            "Keep awake with lid closed",
            &detail,
            vec![self.button(
                "setup-closed-lid",
                title,
                "Keep awake with lid closed",
                enabled,
                move |inner| {
                    if stop {
                        (inner.on_action)(SetupAction::StopClosedLid);
                    } else {
                        inner.confirmation.replace(Some(Confirmation::ClosedLid));
                        inner.render(false);
                    }
                },
            )],
        );
        if matches!(
            *self.inner.confirmation.borrow(),
            Some(Confirmation::ClosedLid)
        ) {
            self.confirmation("Confirm closed-lid keep awake", "This temporarily overrides system sleep and requires administrator approval. Keep the lid open for authorization and restoration. Battery sleep still takes priority.", "Continue", "setup-confirm-closed-lid");
        }
    }
}

impl Inner {
    pub(super) fn reconcile_battery(&self, status: &crate::BatteryStatus) {
        if status.pending {
            return;
        }
        self.battery_pending.set(false);
        if let Some(preference) = status.preference
            && (preference.armed
                || (status.error.is_none()
                    && self
                        .battery_draft
                        .borrow()
                        .as_deref()
                        .and_then(parse_percent)
                        == Some(preference.threshold_percent)))
        {
            self.battery_draft.take();
        }
    }

    pub(super) fn save_threshold(&self, value: String) {
        if self.rendering.get() || self.battery_pending.get() {
            return;
        }
        let battery = self.status.borrow().battery.clone();
        let Some(preference) = battery.preference else {
            return;
        };
        if preference.armed || !battery.supported || !battery.can_edit_threshold || battery.pending
        {
            return;
        }
        let Some(percent) = parse_percent(&value) else {
            self.battery_draft.replace(Some(value));
            self.battery_notice.replace(Some(
                "Enter a whole percentage from 1 to 100 before arming.".into(),
            ));
            self.render(false);
            return;
        };
        self.battery_notice.take();
        if percent != preference.threshold_percent || !battery.can_arm {
            self.battery_draft.replace(Some(percent.to_string()));
            self.battery_pending.set(true);
            self.render(false);
            (self.on_action)(SetupAction::SetBatterySleepThreshold(percent));
        } else {
            if self.battery_draft.take().is_some() {
                self.render(false);
            }
        }
    }

    fn set_battery_armed(&self, armed: bool) {
        if self.rendering.get() || self.battery_pending.get() {
            return;
        }
        let battery = self.status.borrow().battery.clone();
        let Some(preference) = battery.preference else {
            return;
        };
        if battery.pending || armed == preference.armed {
            return;
        }
        if armed {
            if !battery.supported || !battery.can_arm {
                return;
            }
            let field_value = self.page.borrow().as_ref().and_then(|page| {
                page.controls()
                    .find(|control| control.id == THRESHOLD_ID)
                    .map(|control| {
                        control.view.currentEditor().map_or_else(
                            || control.view.stringValue().to_string(),
                            |editor| editor.string().to_string(),
                        )
                    })
            });
            if field_value.as_deref().and_then(parse_percent) != Some(preference.threshold_percent)
            {
                self.battery_notice.replace(Some(
                    "Save a valid threshold while Off, then arm optional low-battery sleep.".into(),
                ));
                if let Some(armed_control) = self.page.borrow().as_ref().and_then(|page| {
                    page.controls()
                        .find(|control| control.id == "setup-battery-armed")
                        .map(|control| control.view.clone())
                }) {
                    use objc2_app_kit::NSButton;
                    armed_control.downcast_ref::<NSButton>().unwrap().setState(
                        if preference.armed {
                            NSControlStateValueOn
                        } else {
                            NSControlStateValueOff
                        },
                    );
                }
                self.render(false);
                return;
            }
        }
        self.battery_notice.take();
        self.battery_pending.set(true);
        self.render(false);
        (self.on_action)(SetupAction::SetBatterySleepArmed(armed));
    }
}

fn parse_percent(value: &str) -> Option<u8> {
    let value = value.trim();
    value
        .parse()
        .ok()
        .filter(|p| (1..=100).contains(p) && value.bytes().all(|byte| byte.is_ascii_digit()))
}

fn detail_with(state: &str, detail: &str) -> String {
    if detail.is_empty() {
        state.into()
    } else {
        format!("{state} · {detail}")
    }
}

fn display_name(name: &str) -> &str {
    if name.is_empty() {
        "Saved display"
    } else {
        name
    }
}
