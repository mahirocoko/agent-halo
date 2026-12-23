mod controls;
mod page;
mod paint;

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

use halo_pet::{AssetError, SpriteRenderer};
use halo_store::Error;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua,
    NSAutoresizingMaskOptions, NSButton, NSClipView, NSControlStateValueOff, NSControlStateValueOn,
    NSEvent, NSResponder, NSScrollView, NSScrollerStyle, NSSegmentedControl, NSSplitView,
    NSSplitViewDividerStyle, NSView,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString};

use self::controls::{ButtonStyle, Control, FlippedView, rect};
use self::page::{Page, THRESHOLD_ID};
use self::paint::{Mark, ScrollFade};
use crate::{
    BatteryStatus, ClosedLidStatus, LegacyImport, PreferenceEdit, SettingsChange, SetupAction,
    SetupSection, SetupSettings, SetupStatus, Store,
};

const SECTIONS: [SetupSection; 3] = [
    SetupSection::Connection,
    SetupSection::Pet,
    SetupSection::Display,
];
const TITLES: [&str; 3] = ["Connection", "Pet", "Display"];
const NAV_IDS: [&str; 3] = ["setup-connection", "setup-pet", "setup-display"];
const WIDE: f64 = 640.0;

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupRoot"]
    #[ivars = Weak<Inner>]
    struct Root;

    impl Root {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(resizeSubviewsWithOldSize:))]
        fn resize(&self, _old_size: NSSize) {
            if let Some(inner) = self.ivars().upgrade() {
                inner.layout();
            }
        }
    }
);

define_class!(
    #[unsafe(super(NSSplitView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupSplitView"]
    #[ivars = Weak<Inner>]
    struct SplitView;

    impl SplitView {
        #[unsafe(method(resizeSubviewsWithOldSize:))]
        fn resize(&self, old_size: NSSize) {
            // SAFETY: NSSplitView lays out its two existing subviews first.
            unsafe { let _: () = msg_send![super(self), resizeSubviewsWithOldSize: old_size]; }
            if let Some(inner) = self.ivars().upgrade() {
                inner.layout_contents();
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let Some(inner) = self.ivars().upgrade() else { return; };
            let width = inner.navigation.frame().size.width;
            // SAFETY: AppKit's native split view tracks the divider drag until mouse-up.
            unsafe { let _: () = msg_send![super(self), mouseDown: event]; }
            let resized = inner.navigation.frame().size.width;
            if (resized - width).abs() >= 1.0 {
                let available = self.bounds().size.width - self.dividerThickness();
                if available > 0.0 {
                    let ratio = inner.clamp_navigation(resized, available) / available;
                    inner.save(PreferenceEdit::NavigationRatio(ratio));
                }
            }
        }
    }
);

define_class!(
    #[unsafe(super(NSScrollView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupScrollView"]
    #[ivars = Weak<Inner>]
    struct SetupScrollView;

    impl SetupScrollView {
        #[unsafe(method(reflectScrolledClipView:))]
        fn reflect(&self, clip: &NSClipView) {
            // SAFETY: AppKit updates its native scroll controls before we paint the footer cue.
            unsafe { let _: () = msg_send![super(self), reflectScrolledClipView: clip]; }
            if let Some(inner) = self.ivars().upgrade() { inner.paint_detail(); }
        }
    }
);

enum Confirmation {
    Import {
        legacy: LegacyImport,
        revision: u64,
        renderer_issues: usize,
    },
    Rollback {
        revision: u64,
        backup_revision: u64,
    },
    ClosedLid,
}

type OnAction = Rc<dyn Fn(SetupAction)>;

#[derive(Default)]
enum BackupState {
    #[default]
    Unchecked,
    Missing,
    Available {
        revision: u64,
        values: usize,
    },
    Failed(String),
}

/// Main-thread view mounted inside the app's existing Setup route. Keep this
/// handle alive while mounted and reconstruct it when remounting the route.
#[derive(Clone)]
pub struct SetupView(Rc<Inner>);

struct Inner {
    weak: Weak<Self>,
    mtm: MainThreadMarker,
    root: Retained<Root>,
    split: Retained<SplitView>,
    navigation: Retained<FlippedView>,
    detail: Retained<FlippedView>,
    nav_compact: Control,
    nav_wide: [Control; 3],
    scroll: Retained<NSScrollView>,
    scroll_fade: Retained<ScrollFade>,
    page: RefCell<Option<Page>>,
    section: Cell<SetupSection>,
    wide: Cell<bool>,
    rendering: Cell<bool>,
    store: Rc<Store>,
    settings: RefCell<Option<SetupSettings>>,
    store_error: RefCell<Option<String>>,
    status: RefCell<SetupStatus>,
    confirmation: RefCell<Option<Confirmation>>,
    backup: RefCell<BackupState>,
    migration_notice: RefCell<Option<String>>,
    battery_draft: RefCell<Option<String>>,
    battery_pending: Cell<bool>,
    battery_notice: RefCell<Option<String>>,
    pet_art: OnceCell<Result<Rc<SpriteRenderer>, AssetError>>,
    on_action: OnAction,
}

impl SetupView {
    pub fn new(
        mtm: MainThreadMarker,
        store: Rc<Store>,
        on_action: impl Fn(SetupAction) + 'static,
    ) -> Self {
        let inner = Rc::new_cyclic(|weak: &Weak<Inner>| {
            // SAFETY: Each class uses the designated initializer of its AppKit superclass.
            let root: Retained<Root> = unsafe {
                msg_send![super(Root::alloc(mtm).set_ivars(weak.clone())), initWithFrame: NSRect::ZERO]
            };
            let split: Retained<SplitView> = unsafe {
                msg_send![super(SplitView::alloc(mtm).set_ivars(weak.clone())), initWithFrame: NSRect::ZERO]
            };
            let navigation = FlippedView::new(mtm);
            let detail = FlippedView::new(mtm);
            let nav_compact =
                Control::segments(mtm, "setup-sections", "Setup sections", &TITLES, 0, {
                    let weak = weak.clone();
                    move |index| {
                        if let (Some(inner), Some(section)) = (weak.upgrade(), SECTIONS.get(index))
                        {
                            inner.select_section(*section);
                        }
                    }
                });
            let nav_wide = std::array::from_fn(|index| {
                let weak = weak.clone();
                Control::styled_button(
                    mtm,
                    NAV_IDS[index],
                    TITLES[index],
                    TITLES[index],
                    ButtonStyle::Section,
                    move || {
                        if let Some(inner) = weak.upgrade() {
                            inner.select_section(SECTIONS[index]);
                        }
                    },
                )
            });
            // SAFETY: NSScrollView's designated frame initializer.
            let scroll: Retained<SetupScrollView> = unsafe {
                msg_send![super(SetupScrollView::alloc(mtm).set_ivars(weak.clone())), initWithFrame: NSRect::ZERO]
            };
            let scroll = Retained::into_super(scroll);
            let scroll_fade = ScrollFade::new(mtm);
            scroll.setDrawsBackground(false);
            scroll.setHasVerticalScroller(true);
            scroll.setAutohidesScrollers(true);
            scroll.setScrollerStyle(NSScrollerStyle::Overlay);
            scroll.setAccessibilityLabel(Some(&NSString::from_str("Setup settings")));

            root.setAccessibilityIdentifier(Some(&NSString::from_str("agent-halo-setup")));
            // SAFETY: Aqua is a process-lifetime AppKit constant. The shell's Setup board is parchment.
            unsafe {
                root.setAppearance(NSAppearance::appearanceNamed(NSAppearanceNameAqua).as_deref());
            }
            root.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            split.setVertical(true);
            split.setDividerStyle(NSSplitViewDividerStyle::Thin);
            navigation.addSubview(&nav_compact.view);
            for control in &nav_wide {
                navigation.addSubview(&control.view);
            }
            detail.addSubview(&scroll);
            detail.addSubview(&scroll_fade);
            root.addSubview(&navigation);
            root.addSubview(&detail);

            Inner {
                weak: weak.clone(),
                mtm,
                root,
                split,
                navigation,
                detail,
                nav_compact,
                nav_wide,
                scroll,
                scroll_fade,
                page: RefCell::default(),
                section: Cell::default(),
                wide: Cell::default(),
                rendering: Cell::default(),
                store,
                settings: RefCell::default(),
                store_error: RefCell::default(),
                status: RefCell::default(),
                confirmation: RefCell::default(),
                backup: RefCell::default(),
                migration_notice: RefCell::default(),
                battery_draft: RefCell::default(),
                battery_pending: Cell::default(),
                battery_notice: RefCell::default(),
                pet_art: OnceCell::default(),
                on_action: Rc::new(on_action),
            }
        });
        let view = Self(inner);
        let _ = view.reload_settings();
        view
    }

    pub fn view(&self) -> &NSView {
        &self.0.root
    }

    pub fn select_section(&self, section: SetupSection) {
        self.0.select_section(section);
    }

    pub fn settings(&self) -> Option<SetupSettings> {
        self.0.settings.borrow().clone()
    }

    /// Reload after an external settings write or to retry an unavailable store.
    pub fn reload_settings(&self) -> Result<SetupSettings, Error> {
        let result = self.0.read_settings();
        self.0.render(false);
        result
    }

    /// Supply real results from the shell, bridge, power, Pet and permission owners.
    pub fn set_status(&self, status: SetupStatus) {
        let previous = self.0.status.replace(status);
        let current = self.0.status.borrow();
        if previous == *current {
            return;
        }
        if previous.battery != current.battery {
            self.0.reconcile_battery(&current.battery);
        }
        drop(current);
        self.0.render(false);
    }

    /// Publish the authoritative result of a battery request, even when a
    /// rejected request left the native projection otherwise unchanged.
    pub fn set_battery_status(&self, status: BatteryStatus) {
        self.0.reconcile_battery(&status);
        self.0.status.borrow_mut().battery = status;
        self.0.render(false);
    }

    /// Stage explicitly selected, decoded bytes. Call after `ChooseLegacyImport`.
    /// The view presents counts and applies only after its separate confirmation.
    pub fn stage_legacy_import(
        &self,
        legacy: LegacyImport,
        renderer_issues: usize,
    ) -> Result<(), Error> {
        let settings = self.0.read_settings();
        self.0.confirmation.take();
        self.0.migration_notice.take();
        if let Ok(settings) = &settings {
            self.0.confirmation.replace(Some(Confirmation::Import {
                legacy,
                revision: settings.revision,
                renderer_issues,
            }));
            self.0.section.set(SetupSection::Connection);
        }
        self.0.render(true);
        settings.map(|_| ())
    }

    /// Visible focusable controls in visual order, for shells with custom key routing.
    /// Let menus, segmented controls and the threshold field handle their own keys.
    pub fn keyboard_controls(&self) -> Vec<Retained<NSView>> {
        let mut views = if self.0.wide.get() {
            self.0
                .nav_wide
                .iter()
                .map(|control| Retained::into_super(control.view.clone()))
                .collect()
        } else {
            vec![Retained::into_super(self.0.nav_compact.view.clone())]
        };
        if let Some(page) = self.0.page.borrow().as_ref() {
            views.extend(
                page.controls()
                    .filter(|control| control.view.isEnabled())
                    .map(|control| Retained::into_super(control.view.clone())),
            );
        }
        views
    }
}

impl Inner {
    fn read_settings(&self) -> Result<SetupSettings, Error> {
        let result = SetupSettings::read(&self.store);
        self.settings.replace(result.as_ref().ok().cloned());
        self.store_error.replace(
            result
                .as_ref()
                .err()
                .map(|error| format!("Settings unavailable. {error}")),
        );
        result
    }

    fn save(&self, edit: PreferenceEdit) {
        let Some(settings) = self.settings.borrow().clone() else {
            return;
        };
        match settings.save(&self.store, &edit) {
            Ok(updated) => {
                self.settings.replace(Some(updated.clone()));
                self.store_error.take();
                self.render(false);
                if updated.revision != settings.revision {
                    (self.on_action)(SetupAction::PreferenceSaved {
                        edit,
                        settings: updated,
                    });
                }
            }
            Err(error) => {
                let _ = self.read_settings();
                self.store_error
                    .replace(Some(format!("Could not confirm the setting. {error}")));
                self.render(false);
            }
        }
    }

    fn select_section(&self, section: SetupSection) {
        if self.section.get() == SetupSection::Display && section != SetupSection::Display {
            let value = self.page.borrow().as_ref().and_then(|page| {
                page.controls()
                    .find(|control| control.id == THRESHOLD_ID)
                    .and_then(|control| control.view.currentEditor())
                    .map(|editor| editor.string().to_string())
            });
            if let Some(value) = value {
                self.save_threshold(value);
            }
        }
        if self.section.replace(section) != section {
            self.render(true);
        } else if self.wide.get() {
            let index = SECTIONS.iter().position(|&item| item == section).unwrap();
            self.nav_wide[index]
                .view
                .downcast_ref::<NSButton>()
                .unwrap()
                .setState(NSControlStateValueOn);
            NSView::setNeedsDisplay(&self.nav_wide[index].view, true);
        }
    }

    fn layout(&self) {
        let size = self.root.bounds().size;
        let wide = size.width > WIDE;
        if self.wide.replace(wide) != wide {
            self.navigation.removeFromSuperview();
            self.detail.removeFromSuperview();
            if wide {
                self.split.addSubview(&self.navigation);
                self.split.addSubview(&self.detail);
                self.root.addSubview(&self.split);
            } else {
                self.split.removeFromSuperview();
                self.root.addSubview(&self.navigation);
                self.root.addSubview(&self.detail);
            }
        }
        if wide {
            self.split.setFrame(self.root.bounds());
            let available = size.width - self.split.dividerThickness();
            let ratio = self
                .settings
                .borrow()
                .as_ref()
                .map_or(0.27, |settings| settings.navigation_ratio);
            self.split.setPosition_ofDividerAtIndex(
                self.clamp_navigation(available * ratio, available),
                0,
            );
        } else {
            self.navigation.setFrame(rect(0.0, 0.0, size.width, 38.0));
            self.detail
                .setFrame(rect(0.0, 38.0, size.width, size.height - 38.0));
        }
        self.layout_contents();
    }

    fn clamp_navigation(&self, width: f64, available: f64) -> f64 {
        width.clamp((available * 0.10).max(136.0), available - 310.0)
    }

    fn layout_contents(&self) {
        let wide = self.wide.get();
        let nav = self.navigation.bounds().size;
        self.nav_compact.view.setHidden(wide);
        self.nav_compact
            .view
            .setFrame(rect(12.0, 6.0, nav.width - 24.0, 27.0));
        self.navigation.set_marks(if wide {
            vec![Mark::Sidebar(rect(
                5.0,
                4.0,
                nav.width - 10.0,
                nav.height - 8.0,
            ))]
        } else {
            Vec::new()
        });
        for (index, control) in self.nav_wide.iter().enumerate() {
            control.view.setHidden(!wide);
            control.view.setFrame(rect(
                14.0,
                13.0 + 34.0 * index as f64,
                nav.width - 28.0,
                28.0,
            ));
        }
        let detail = self.detail.bounds().size;
        let (x, y) = if wide { (6.0, 8.0) } else { (0.0, 0.0) };
        self.scroll
            .setFrame(rect(x, y, detail.width - 2.0 * x, detail.height - y - 16.0));
        self.scroll_fade.place(self.scroll.frame(), wide);
        if let Some(page) = self.page.borrow().as_ref() {
            page.layout(self.scroll.contentSize().width);
        }
        self.paint_detail();
    }

    fn paint_detail(&self) {
        let size = self.detail.bounds().size;
        let mut marks = Vec::with_capacity(2);
        if self.wide.get() {
            marks.push(Mark::Detail(rect(
                5.0,
                4.0,
                size.width - 10.0,
                size.height - 8.0,
            )));
        }
        let more_below = self.scroll.documentView().is_some_and(|document| {
            let visible = self.scroll.documentVisibleRect();
            visible.size.height > 0.0
                && visible.origin.y + visible.size.height + 1.0 < document.bounds().size.height
        });
        self.scroll_fade.setHidden(!more_below);
        if more_below {
            marks.push(Mark::ScrollCue(rect(
                0.0,
                size.height - 16.0,
                size.width,
                12.0,
            )));
        }
        self.detail.set_marks(marks);
    }

    fn render(&self, scroll_to_top: bool) {
        if self.rendering.replace(true) {
            return;
        }
        let origin = self.scroll.contentView().bounds().origin;
        let window = self.root.window();
        let mut editor_selection = None;
        let mut restore_focus = None;
        if let Some(page) = self.page.borrow().as_ref() {
            let responder = window.as_ref().and_then(|window| window.firstResponder());
            for control in page.controls() {
                let view: &NSResponder = &control.view;
                if responder
                    .as_deref()
                    .is_some_and(|first| std::ptr::eq(first, view))
                {
                    restore_focus = Some(control.id);
                }
                if control.id == THRESHOLD_ID
                    && let Some(editor) = control.view.currentEditor()
                {
                    restore_focus = Some(THRESHOLD_ID);
                    if !scroll_to_top && !self.battery_pending.get() {
                        self.battery_draft
                            .replace(Some(editor.string().to_string()));
                        editor_selection = Some(editor.selectedRange());
                    }
                }
            }
        }
        if restore_focus.is_some()
            && let Some(window) = &window
        {
            window.makeFirstResponder(None);
        }
        let section = self.section.get();
        let selected = SECTIONS.iter().position(|&item| item == section).unwrap();
        self.nav_compact
            .view
            .downcast_ref::<NSSegmentedControl>()
            .unwrap()
            .setSelectedSegment(selected as isize);
        for (index, control) in self.nav_wide.iter().enumerate() {
            control
                .view
                .downcast_ref::<NSButton>()
                .unwrap()
                .setState(if index == selected {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
            NSView::setNeedsDisplay(&control.view, true);
        }
        let page = Page::build(self, section);
        self.scroll.setDocumentView(Some(&page.view));
        self.page.replace(Some(page));
        self.layout();
        self.scroll
            .contentView()
            .scrollToPoint(if scroll_to_top { NSPoint::ZERO } else { origin });
        self.scroll
            .reflectScrolledClipView(&self.scroll.contentView());
        if let (Some(window), Some(id)) = (&window, restore_focus) {
            let next = self.page.borrow().as_ref().and_then(|page| {
                page.controls()
                    .find(|control| control.id == id && control.view.isEnabled())
                    .map(|control| control.view.clone())
            });
            if let Some(control) = next {
                window.makeFirstResponder(Some(&control));
                if let Some(selection) = editor_selection
                    && let Some(editor) = control.currentEditor()
                    && selection.location.saturating_add(selection.length)
                        <= editor.string().length()
                {
                    editor.setSelectedRange(selection);
                }
            }
        }
        if let Some(window) = window {
            window.recalculateKeyViewLoop();
        }
        self.rendering.set(false);
    }

    fn inspect_backup(&self) {
        self.read_backup();
        self.render(false);
    }

    fn read_backup(&self) {
        let state = match self.store.migration_backup() {
            Ok(Some(backup)) => BackupState::Available {
                revision: backup.revision,
                values: backup.values.len(),
            },
            Ok(None) => BackupState::Missing,
            Err(error) => BackupState::Failed(error.to_string()),
        };
        self.backup.replace(state);
    }

    fn request_rollback(&self) {
        if let (Some(settings), BackupState::Available { revision, .. }) =
            (self.settings.borrow().as_ref(), &*self.backup.borrow())
        {
            self.confirmation.replace(Some(Confirmation::Rollback {
                revision: settings.revision,
                backup_revision: *revision,
            }));
        }
        self.migration_notice.take();
        self.render(true);
    }

    fn cancel_confirmation(&self) {
        self.confirmation.take();
        self.render(false);
    }

    fn confirm(&self) {
        let Some(pending) = self.confirmation.take() else {
            return;
        };
        if matches!(pending, Confirmation::ClosedLid) {
            let available = matches!(
                self.status.borrow().closed_lid,
                ClosedLidStatus::Off | ClosedLidStatus::StartFailed(_)
            );
            self.render(false);
            if available {
                (self.on_action)(SetupAction::StartClosedLid);
            }
            return;
        }
        let result =
            match pending {
                Confirmation::Import {
                    legacy,
                    revision,
                    renderer_issues,
                } => self.store.import_legacy(revision, &legacy).map(|report| {
                    self.migration_notice.replace(Some(format!(
                    "Imported {} · Already present {} · Kept {} native choices · {} source issues",
                    report.imported.len(), report.unchanged.len(), report.conflicts.len(),
                    report.native_file_issues.len().saturating_add(renderer_issues),
                )));
                    SettingsChange::Import(report)
                }),
                Confirmation::Rollback { revision, .. } => {
                    self.store.restore_migration_backup(revision).map(|_| {
                        self.migration_notice
                            .replace(Some("Restored the pre-import settings.".into()));
                        SettingsChange::Rollback
                    })
                }
                Confirmation::ClosedLid => unreachable!(),
            };
        let settings = self.read_settings();
        self.read_backup();
        if let Err(error) = &result {
            self.migration_notice
                .replace(Some(format!("Could not confirm migration. {error}")));
        }
        self.render(false);
        if let (Ok(change), Ok(settings)) = (result, settings) {
            (self.on_action)(SetupAction::SettingsReplaced { change, settings });
        }
    }
}
