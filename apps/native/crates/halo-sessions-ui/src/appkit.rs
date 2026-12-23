use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    time::{Duration, Instant},
};

use halo_core::{
    PresenceProjection,
    presence::SessionStatus,
    protocol::Event,
    sessions::{SessionDetail, SessionSummary, WorkspaceGroup, workspace_groups},
};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    rc::{Retained, Weak},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityAnnouncementKey,
    NSAccessibilityAnnouncementRequestedNotification, NSAccessibilityPostNotificationWithUserInfo,
    NSAccessibilityPriorityKey, NSAccessibilityPriorityLevel, NSAutoresizingMaskOptions, NSControl,
    NSResponder, NSScrollView, NSView,
};
use objc2_foundation::{
    NSDictionary, NSNumber, NSObject, NSPoint, NSRect, NSSize, NSString, NSTimer,
};

use crate::{CompletedScope, HistoryTarget, SessionAction, SessionNotice};

#[path = "layout.rs"]
mod layout;
use layout::{ActionButton, Pane};

const RECENT_COUNT: usize = 4;
const CONFIRM_FOR: Duration = Duration::from_secs(4);

type PetRenderer =
    Rc<dyn Fn(&SessionSummary, NSRect, MainThreadMarker) -> Option<Retained<NSView>>>;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Section {
    Active,
    Completed,
}

impl Section {
    fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct GroupId {
    section: Section,
    key: String,
}

impl GroupId {
    fn new(section: Section, group: &WorkspaceGroup) -> Self {
        Self {
            section,
            key: group.key.clone(),
        }
    }

    fn identifier(&self) -> String {
        format!("group:{}:{}", self.section.name(), self.key)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum HistoryScope {
    AllCompleted,
    CompletedGroup(GroupId),
    CompletedSession(String),
    InactiveGroup(GroupId),
    SelectedSession(String),
}

#[derive(Clone)]
enum Command {
    Open(String),
    Back,
    Toggle(GroupId),
    Focus(String),
    History(HistoryScope, Vec<HistoryTarget>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Confirmation {
    scope: HistoryScope,
    targets: Vec<HistoryTarget>,
    deadline: Instant,
}

#[derive(Default)]
struct Snapshot {
    rows: Vec<SessionSummary>,
    active: Vec<WorkspaceGroup>,
    completed: Vec<WorkspaceGroup>,
    recent: Vec<Event>,
}

impl Snapshot {
    fn new(rows: Vec<SessionSummary>, recent: Vec<Event>) -> Self {
        let (completed, active): (Vec<_>, Vec<_>) = rows
            .iter()
            .cloned()
            .partition(|row| row.status == SessionStatus::Done);
        Self {
            rows,
            active: workspace_groups(&active),
            completed: workspace_groups(&completed),
            recent,
        }
    }

    fn row(&self, id: &str) -> Option<&SessionSummary> {
        self.rows.iter().find(|row| row.conversation_id == id)
    }

    fn group(&self, id: &GroupId) -> Option<&WorkspaceGroup> {
        match id.section {
            Section::Active => &self.active,
            Section::Completed => &self.completed,
        }
        .iter()
        .find(|group| group.key == id.key)
    }
}

#[derive(Clone, Default)]
struct Model {
    snapshot: Rc<Snapshot>,
    selected: Option<String>,
    detail: Option<Rc<SessionDetail>>,
    expanded: HashSet<GroupId>,
    confirmation: Option<Confirmation>,
    notice: Option<SessionNotice>,
    pet: Option<PetRenderer>,
    now_ms: i64,
}

impl Model {
    fn targets(&self, scope: &HistoryScope) -> Vec<HistoryTarget> {
        match scope {
            HistoryScope::AllCompleted => self
                .snapshot
                .rows
                .iter()
                .filter(|row| row.status == SessionStatus::Done)
                .map(HistoryTarget::from)
                .collect(),
            HistoryScope::CompletedGroup(id) | HistoryScope::InactiveGroup(id) => {
                let status = if matches!(scope, HistoryScope::CompletedGroup(_)) {
                    SessionStatus::Done
                } else {
                    SessionStatus::Inactive
                };
                self.snapshot
                    .group(id)
                    .filter(|group| group.sessions.iter().all(|row| row.status == status))
                    .map_or_else(Vec::new, |group| {
                        group.sessions.iter().map(HistoryTarget::from).collect()
                    })
            }
            HistoryScope::CompletedSession(id) | HistoryScope::SelectedSession(id) => self
                .snapshot
                .row(id)
                .filter(|row| match scope {
                    HistoryScope::CompletedSession(_) => row.status == SessionStatus::Done,
                    _ => self.selected.as_ref() == Some(id),
                })
                .map_or_else(Vec::new, |row| vec![HistoryTarget::from(row)]),
        }
    }

    fn armed(&self, scope: &HistoryScope) -> bool {
        self.confirmation
            .as_ref()
            .is_some_and(|guard| &guard.scope == scope && guard.deadline > Instant::now())
    }

    fn age_key(&self, now_ms: i64) -> impl Iterator<Item = (i64, &'static str)> + '_ {
        self.snapshot
            .rows
            .iter()
            .map(move |row| layout::relative_age(now_ms, row.last_activity_at_ms))
    }
}

#[derive(Default)]
struct Rendered {
    scrolls: Vec<(Pane, Retained<NSScrollView>)>,
    buttons: Vec<Retained<ActionButton>>,
    route: Option<String>,
}

struct RootState {
    ready: Cell<bool>,
    action: Box<dyn Fn(SessionAction)>,
    model: RefCell<Model>,
    rendered: RefCell<Rendered>,
    overview_scroll: RefCell<HashMap<Pane, NSPoint>>,
    return_focus: RefCell<Option<String>>,
}

define_class!(
    // SAFETY: AppKit owns all view operations on the main thread.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSessionsRoot"]
    #[ivars = RootState]
    struct Root;

    impl Root {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let changed = self.frame().size != size;
            // SAFETY: Apply AppKit's own frame handling before laying out the child views.
            unsafe { msg_send![super(self), setFrameSize: size] }
            if changed && self.ivars().ready.get() {
                self.render(None);
            }
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, sender: Option<&objc2::runtime::AnyObject>) {
            if !self.escape() {
                // SAFETY: Let the next responder handle Escape from the overview.
                unsafe { msg_send![super(self), cancelOperation: sender] }
            }
        }

        #[unsafe(method(haloSessionsConfirmationExpired:))]
        fn confirmation_expired(&self, _: &NSTimer) {
            let expired = self.ivars().model.borrow().confirmation.as_ref()
                .is_some_and(|guard| guard.deadline <= Instant::now());
            if expired {
                self.disarm();
            }
        }

        #[unsafe(method(viewDidMoveToSuperview))]
        fn view_did_move_to_superview(&self) {
            // SAFETY: Preserve the native lifecycle callback.
            unsafe { msg_send![super(self), viewDidMoveToSuperview] }
            // SAFETY: This callback is on the main thread after the hierarchy change.
            if unsafe { self.superview() }.is_none() {
                self.disarm();
            }
        }
    }
);

/// Owns the AppKit Sessions board. Mount its view below the shell header.
/// The view follows its parent size and also accepts explicit frame changes.
#[derive(Clone)]
pub struct SessionsView {
    root: Retained<Root>,
}

impl SessionsView {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        on_action: impl Fn(SessionAction) + 'static,
    ) -> Self {
        let this = Root::alloc(mtm).set_ivars(RootState {
            ready: Cell::new(false),
            action: Box::new(on_action),
            model: RefCell::default(),
            rendered: RefCell::default(),
            overview_scroll: RefCell::default(),
            return_focus: RefCell::default(),
        });
        // SAFETY: Initialize the NSView subclass through its designated frame initializer.
        let root: Retained<Root> = unsafe { msg_send![super(this), initWithFrame: frame] };
        root.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        root.setClipsToBounds(true);
        root.setAccessibilityIdentifier(Some(&NSString::from_str("halo-sessions")));
        root.ivars().ready.set(true);
        root.render(None);
        Self { root }
    }

    pub fn view(&self) -> &NSView {
        &self.root
    }

    pub fn selected_session_id(&self) -> Option<String> {
        self.root.ivars().model.borrow().selected.clone()
    }

    /// Refresh from the same visible projection used by the shell. Supply recent events
    /// in newest-first order and pass detail for the current selection, when available.
    /// An absent selection is cleared and reported via SelectionChanged.
    pub fn apply(
        &self,
        projection: &PresenceProjection,
        recent: &[Event],
        now_ms: i64,
        detail: Option<&SessionDetail>,
    ) {
        let mut model = self.root.ivars().model.borrow_mut();
        let recent = &recent[..recent.len().min(RECENT_COUNT)];
        let snapshot_changed =
            model.snapshot.rows != projection.sessions || model.snapshot.recent != recent;
        let age_changed = !model.age_key(now_ms).eq(model.age_key(model.now_ms));
        if snapshot_changed {
            model.snapshot = Rc::new(Snapshot::new(projection.sessions.clone(), recent.to_vec()));
            model.expanded = model
                .expanded
                .iter()
                .filter(|id| {
                    model
                        .snapshot
                        .group(id)
                        .is_some_and(|group| group.sessions.len() > 1)
                })
                .cloned()
                .collect();
        }
        let disappeared = model
            .selected
            .as_ref()
            .is_some_and(|id| model.snapshot.row(id).is_none());
        if disappeared {
            model.selected = None;
        }
        let detail = detail
            .filter(|detail| model.selected.as_ref() == Some(&detail.summary.conversation_id));
        let detail_changed = model.detail.as_deref() != detail;
        if detail_changed {
            model.detail = detail.cloned().map(Rc::new);
        }
        let disarmed = model.confirmation.as_ref().is_some_and(|guard| {
            disappeared
                || guard.deadline <= Instant::now()
                || model.targets(&guard.scope) != guard.targets
        });
        if disarmed {
            model.confirmation = None;
        }
        // Retain the clock used for the last render so second-by-second updates
        // eventually cross each row's relative-age boundary.
        if snapshot_changed || age_changed || detail_changed || disappeared || disarmed {
            model.now_ms = now_ms;
            drop(model);
            let focus = if disappeared {
                self.root.ivars().return_focus.take()
            } else {
                None
            };
            self.root.render(focus);
            if disappeared {
                self.root.emit(SessionAction::SelectionChanged(None));
            }
        }
    }

    /// Update the detail selected by the most recent SelectionChanged callback.
    /// A delayed response for a different conversation is ignored.
    pub fn set_detail(&self, detail: Option<SessionDetail>) {
        let mut model = self.root.ivars().model.borrow_mut();
        if model.selected.is_none()
            || detail.as_ref().is_some_and(|detail| {
                model.selected.as_ref() != Some(&detail.summary.conversation_id)
            })
            || model.detail.as_deref() == detail.as_ref()
        {
            return;
        }
        model.detail = detail.map(Rc::new);
        drop(model);
        self.root.render(None);
    }

    /// Display host-provided feedback for terminal focus, persistence or the bridge.
    pub fn set_notice(&self, notice: Option<SessionNotice>) {
        let mut model = self.root.ivars().model.borrow_mut();
        if model.notice != notice {
            model.notice.clone_from(&notice);
            drop(model);
            self.root.render(None);
            if let Some(notice) = notice {
                self.root.announce(notice);
            }
        }
    }

    /// Provide a host-rendered Pet for the row or detail summary when available.
    /// Return a newly mounted view for each invocation. The host can replace the
    /// renderer after changing the selected Pet.
    pub fn set_pet_renderer(
        &self,
        renderer: impl Fn(&SessionSummary, NSRect, MainThreadMarker) -> Option<Retained<NSView>>
        + 'static,
    ) {
        self.root.ivars().model.borrow_mut().pet = Some(Rc::new(renderer));
        self.root.render(None);
    }

    /// Restore overview from detail, or cancel an armed history action.
    /// Shells that intercept Escape can call this first and close if it returns false.
    pub fn handle_escape(&self) -> bool {
        self.root.escape()
    }

    /// Call when hiding the board without detaching it from the view tree.
    pub fn disarm_history_confirmation(&self) {
        self.root.disarm();
    }

    /// Visible row and board controls in native Tab order for shells with custom key routing.
    pub fn keyboard_controls(&self) -> Vec<Retained<NSControl>> {
        self.root
            .ivars()
            .rendered
            .borrow()
            .buttons
            .iter()
            .filter(|button| button.window().is_some() && !button.isHiddenOrHasHiddenAncestor())
            .map(|button| button.as_super().as_super().retain())
            .collect()
    }
}

impl Root {
    fn emit(&self, action: SessionAction) {
        (self.ivars().action)(action);
    }

    fn announce(&self, notice: SessionNotice) {
        let Some(window) = self.window().filter(|window| window.isVisible()) else {
            return;
        };
        let (copy, priority) = match notice {
            SessionNotice::Status(copy) => (copy, NSAccessibilityPriorityLevel::Medium),
            SessionNotice::Error(copy) => (copy, NSAccessibilityPriorityLevel::High),
        };
        let message = NSString::from_str(&copy);
        let priority = NSNumber::numberWithInteger(priority.0);
        // SAFETY: The announcement uses the mounting window and AppKit's specified keys.
        unsafe {
            let info = NSDictionary::from_slices(
                &[NSAccessibilityAnnouncementKey, NSAccessibilityPriorityKey],
                &[message.as_ref(), priority.as_ref()],
            );
            NSAccessibilityPostNotificationWithUserInfo(
                &window,
                NSAccessibilityAnnouncementRequestedNotification,
                Some(&info),
            );
        }
    }

    fn escape(&self) -> bool {
        if self.disarm() {
            return true;
        }
        if self.ivars().model.borrow().selected.is_some() {
            self.navigate(None, None);
            return true;
        }
        false
    }

    fn disarm(&self) -> bool {
        let armed = self
            .ivars()
            .model
            .borrow_mut()
            .confirmation
            .take()
            .is_some();
        if armed {
            self.render(None);
        }
        armed
    }

    fn navigate(&self, selected: Option<String>, source: Option<&str>) {
        let mut model = self.ivars().model.borrow_mut();
        if selected == model.selected
            || selected
                .as_ref()
                .is_some_and(|id| model.snapshot.row(id).is_none())
        {
            return;
        }
        model.selected.clone_from(&selected);
        model.detail = None;
        model.confirmation = None;
        drop(model);
        let focus = if selected.is_some() {
            self.ivars().return_focus.replace(source.map(str::to_owned));
            Some("back-to-sessions".to_owned())
        } else {
            self.ivars().return_focus.take()
        };
        self.render(focus);
        self.emit(SessionAction::SelectionChanged(selected));
    }

    fn dispatch(&self, id: &str, command: Command) {
        match command {
            Command::Open(conversation) => self.navigate(Some(conversation), Some(id)),
            Command::Back => self.navigate(None, None),
            Command::Toggle(group) => {
                let mut model = self.ivars().model.borrow_mut();
                if !model.expanded.remove(&group) {
                    model.expanded.insert(group);
                }
                model.confirmation = None;
                drop(model);
                self.render(Some(id.into()));
            }
            Command::Focus(conversation_id) => {
                if self
                    .ivars()
                    .model
                    .borrow()
                    .snapshot
                    .row(&conversation_id)
                    .is_some()
                {
                    self.emit(SessionAction::Focus { conversation_id });
                }
            }
            Command::History(scope, targets) => self.history(id, scope, targets),
        }
    }

    fn history(&self, id: &str, scope: HistoryScope, targets: Vec<HistoryTarget>) {
        let mut model = self.ivars().model.borrow_mut();
        if targets.is_empty() || model.targets(&scope) != targets {
            return;
        }
        let deleting = matches!(
            scope,
            HistoryScope::InactiveGroup(_) | HistoryScope::SelectedSession(_)
        );
        let guarded = deleting || matches!(scope, HistoryScope::AllCompleted);
        if guarded
            && !model.confirmation.as_ref().is_some_and(|guard| {
                guard.scope == scope && guard.targets == targets && guard.deadline > Instant::now()
            })
        {
            let deadline = Instant::now() + CONFIRM_FOR;
            model.confirmation = Some(Confirmation {
                scope,
                targets,
                deadline,
            });
            drop(model);
            self.schedule_disarm();
            self.render(Some(id.into()));
            return;
        }
        model.confirmation = None;
        drop(model);
        if guarded {
            self.render(Some(id.into()));
        }
        let action = match scope {
            HistoryScope::AllCompleted => SessionAction::DismissCompleted {
                scope: CompletedScope::Section,
                targets,
            },
            HistoryScope::CompletedGroup(_) => SessionAction::DismissCompleted {
                scope: CompletedScope::Workspace,
                targets,
            },
            HistoryScope::CompletedSession(_) => SessionAction::DismissCompleted {
                scope: CompletedScope::Session,
                targets,
            },
            HistoryScope::InactiveGroup(_) | HistoryScope::SelectedSession(_) => {
                SessionAction::DeleteHistory(targets)
            }
        };
        self.emit(action);
    }

    fn schedule_disarm(&self) {
        // SAFETY: The one-shot timer calls the declared selector on the AppKit main run loop.
        unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                CONFIRM_FOR.as_secs_f64(),
                self,
                sel!(haloSessionsConfirmationExpired:),
                None,
                false,
            )
        };
    }

    fn render(&self, focus: Option<String>) {
        let model = self.ivars().model.borrow().clone();
        let previous = self.ivars().rendered.take();
        let route_changed = previous.route != model.selected;
        let previous_focus = self
            .window()
            .and_then(|window| window.firstResponder())
            .and_then(|responder| {
                previous
                    .buttons
                    .iter()
                    .find(|button| {
                        button.as_super().as_super().as_super().as_super() == &*responder
                    })
                    .map(|button| button.identifier().to_owned())
            });
        let mut scroll: HashMap<_, _> = previous
            .scrolls
            .iter()
            .map(|(pane, view)| (*pane, view.contentView().bounds().origin))
            .collect();
        if route_changed {
            if previous.route.is_none() {
                self.ivars()
                    .overview_scroll
                    .replace(std::mem::take(&mut scroll));
            } else if model.selected.is_none() {
                scroll = self.ivars().overview_scroll.take();
            } else {
                scroll.clear();
            }
        }
        for view in self.subviews().iter() {
            view.removeFromSuperview();
        }
        let next = layout::render(self, &model, &scroll);
        if let Some(window) = self.window() {
            window.recalculateKeyViewLoop();
            let scroll_to_focus = focus.is_some();
            let wanted = focus.or(previous_focus);
            if let Some(button) = wanted.as_deref().and_then(|id| {
                next.buttons
                    .iter()
                    .find(|button| button.identifier() == id)
                    .or_else(|| {
                        // Returning after a removed row can still focus the overview.
                        next.buttons.first()
                    })
            }) {
                window.makeFirstResponder(Some(button));
                if scroll_to_focus {
                    button.scrollRectToVisible(button.bounds());
                }
            }
        }
        self.ivars().rendered.replace(next);
    }
}
