use std::{cell::RefCell, collections::HashMap};

use halo_core::{
    presence::SessionStatus,
    protocol::{EventType, TaskAvailability, TaskStatus},
    sessions::{ActivityKind, MAX_SESSION_EVENTS, event_activity},
};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, rc::Retained,
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityHeadingRole, NSBezierPath, NSButton, NSClipView, NSColor,
    NSControl, NSEvent, NSFocusRingType, NSFont, NSFontWeightRegular, NSFontWeightSemibold,
    NSLineBreakMode, NSResponder, NSScrollView, NSScrollerStyle, NSTextAlignment, NSTextField,
    NSView,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString};

use super::{
    Command, GroupId, HistoryScope, Model, Rendered, Root, Section, SessionNotice, SessionSummary,
    Weak, WorkspaceGroup,
};

const INK: u32 = 0x17201d;
const MUTED: u32 = 0x34423b;
const MINT: u32 = 0x9bb9a7;
const LAVENDER: u32 = 0xa7a0b9;
const SAND: u32 = 0xc1b985;
const PARCHMENT: u32 = 0xb8b099;
const GAP: f64 = 10.0;
const PAD: f64 = 12.0;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Pane {
    Active,
    Completed,
    Recent,
    Detail,
    Log,
    StackedOverview,
    StackedDetail,
}

#[derive(Clone, Copy)]
struct Shape(NSRect, f64, u32, f64);

define_class!(
    // SAFETY: Flipped, main-thread-only AppKit view with immutable-on-draw shape data.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSessionsCanvas"]
    #[ivars = RefCell<Vec<Shape>>]
    struct Canvas;

    impl Canvas {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            for Shape(frame, radius, rgb, alpha) in self.ivars().borrow().iter().copied() {
                rounded(frame, radius, rgb, alpha);
            }
        }
    }
);

impl Canvas {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::default());
        // SAFETY: Designated initializer for an NSView.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn shape(&self, frame: NSRect, radius: f64, rgb: u32, alpha: f64) {
        self.ivars()
            .borrow_mut()
            .push(Shape(frame, radius, rgb, alpha));
        self.setNeedsDisplay(true);
    }

    fn backdrop(&self, tone: u32) {
        self.ivars()
            .borrow_mut()
            .insert(0, Shape(self.bounds(), 16.0, tone, 1.0));
        self.setNeedsDisplay(true);
    }
}

pub(super) struct ButtonState {
    root: Weak<Root>,
    id: String,
    command: Command,
}

define_class!(
    // SAFETY: The button dispatches on the main thread and serves as its own target.
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSessionsAction"]
    #[ivars = ButtonState]
    pub(super) struct ActionButton;

    impl ActionButton {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool { true }

        #[unsafe(method(haloSessionsInvoke:))]
        fn invoke(&self, _: Option<&objc2::runtime::AnyObject>) {
            // Rendering may detach this control before the callback returns.
            let button = self.retain();
            let state = button.ivars();
            if let Some(root) = state.root.load() {
                root.dispatch(&state.id, state.command.clone());
            }
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            if self.isHighlighted() {
                rounded(self.bounds(), 6.0, INK, 0.16);
            }
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            rounded(self.bounds(), 6.0, INK, 1.0);
        }

        #[unsafe(method(focusRingMaskBounds))]
        fn focus_ring_mask_bounds(&self) -> NSRect { self.bounds() }
    }
);

impl ActionButton {
    pub(super) fn identifier(&self) -> &str {
        &self.ivars().id
    }

    fn new(
        root: &Root,
        frame: NSRect,
        id: String,
        label: &str,
        command: Command,
    ) -> Retained<Self> {
        let this = Self::alloc(root.mtm()).set_ivars(ButtonState {
            root: Weak::new(root),
            id,
            command,
        });
        // SAFETY: Use NSButton's initializer and a target retained by its native view.
        let button: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        button.setBordered(false);
        button.setFocusRingType(NSFocusRingType::Exterior);
        button.setAccessibilityElement(true);
        let label = NSString::from_str(label);
        button.setAccessibilityLabel(Some(&label));
        button.setToolTip(Some(&label));
        button.setAccessibilityIdentifier(Some(&NSString::from_str(button.identifier())));
        unsafe {
            button.setTarget(Some(&button));
            button.setAction(Some(sel!(haloSessionsInvoke:)));
        }
        button
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(x, y),
        NSSize::new(width.max(0.0), height.max(0.0)),
    )
}

fn color(rgb: u32, alpha: f64) -> Retained<NSColor> {
    let channel = |shift| f64::from((rgb >> shift) & 0xffu32) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), alpha)
}

fn rounded(frame: NSRect, radius: f64, rgb: u32, alpha: f64) {
    if frame.size.width > 0.0 && frame.size.height > 0.0 {
        color(rgb, alpha).setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(frame, radius, radius).fill();
    }
}

fn text(
    parent: &NSView,
    value: &str,
    frame: NSRect,
    size: f64,
    bold: bool,
    rgb: u32,
) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&NSString::from_str(value), parent.mtm());
    let weight = if bold {
        unsafe { NSFontWeightSemibold }
    } else {
        unsafe { NSFontWeightRegular }
    };
    field.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    field.setTextColor(Some(&color(rgb, 1.0)));
    field.setUsesSingleLineMode(true);
    field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    field.setFrame(frame);
    parent.addSubview(&field);
    field
}

fn wrap(parent: &NSView, value: &str, x: f64, y: f64, width: f64, size: f64, rgb: u32) -> f64 {
    let field = NSTextField::wrappingLabelWithString(&NSString::from_str(value), parent.mtm());
    field.setFont(Some(&NSFont::systemFontOfSize(size)));
    field.setTextColor(Some(&color(rgb, 1.0)));
    field.setPreferredMaxLayoutWidth(width);
    let height = field.cell().map_or(size + 5.0, |cell| {
        cell.cellSizeForBounds(rect(0.0, 0.0, width, 10_000.0))
            .height
            .max(size + 5.0)
    });
    field.setFrame(rect(x, y, width, height));
    parent.addSubview(&field);
    height
}

fn status(row: &SessionSummary) -> (&'static str, &'static str, u32, u32) {
    match row.status {
        SessionStatus::Attention => ("Needs input", "!", 0xe8b788, 0x603103),
        SessionStatus::Done => ("Done", "✓", 0xc3cfc6, 0x235443),
        SessionStatus::Error => ("Error", "×", 0xefb3aa, 0x742c27),
        SessionStatus::Inactive => ("Inactive", "·", 0xc0c6c0, 0x3b4940),
        SessionStatus::Idle => ("Idle", "•", 0xc0c6c0, 0x3b4940),
        SessionStatus::Working => ("Working", "✱", 0x20332e, 0xe2f5ec),
    }
}

pub(super) fn relative_age(now_ms: i64, timestamp_ms: i64) -> (i64, &'static str) {
    let minutes = now_ms.saturating_sub(timestamp_ms).max(0) / 60_000;
    match minutes {
        0 => (0, "m"),
        1..=59 => (minutes, "m"),
        60..=1439 => (minutes / 60, "h"),
        _ => (minutes / 1440, "d"),
    }
}

fn age(now_ms: i64, timestamp_ms: i64) -> String {
    match relative_age(now_ms, timestamp_ms) {
        (0, _) => "<1m".into(),
        (count, unit) => format!("{count}{unit}"),
    }
}

fn time(ms: i64) -> String {
    let seconds = ms.div_euclid(1000).rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn task_time(ms: u64) -> String {
    format!("{} UTC", time(ms as i64))
}

fn model_name(model: &str) -> &str {
    model.rsplit('/').next().unwrap_or(model)
}

fn short_id(id: &str) -> &str {
    let id = id.strip_prefix("local-conv-").unwrap_or(id);
    id.char_indices()
        .rev()
        .nth(7)
        .map_or(id, |(start, _)| &id[start..])
}

struct Board<'a> {
    root: &'a Root,
    model: &'a Model,
    positions: &'a HashMap<Pane, NSPoint>,
    output: Rendered,
}

pub(super) fn render(root: &Root, model: &Model, positions: &HashMap<Pane, NSPoint>) -> Rendered {
    let mut board = Board {
        root,
        model,
        positions,
        output: Rendered {
            route: model.selected.clone(),
            ..Rendered::default()
        },
    };
    let NSSize { width, height } = root.bounds().size;
    if width < 1.0 || height < 1.0 {
        return board.output;
    }
    let frame = rect(0.0, 0.0, width, height);
    if let Some(row) = model
        .selected
        .as_ref()
        .and_then(|id| model.snapshot.row(id))
    {
        if width >= 480.0 {
            let left = ((width - GAP) * 0.55).floor();
            board.card(
                Pane::Detail,
                rect(0.0, 0.0, left, height),
                MINT,
                |board, doc, w| board.detail(doc, w, height, row),
            );
            board.card(
                Pane::Log,
                rect(left + GAP, 0.0, width - left - GAP, height),
                PARCHMENT,
                |board, doc, w| board.log(doc, w),
            );
        } else {
            board.stacked(
                Pane::StackedDetail,
                frame,
                &[(Pane::Detail, MINT), (Pane::Log, PARCHMENT)],
                Some(row),
            );
        }
    } else if model.snapshot.rows.is_empty() {
        board.card(Pane::Active, frame, MINT, |board, doc, w| {
            board.empty(doc, w)
        });
    } else if width >= 750.0 {
        let usable = width - 2.0 * GAP;
        let active = (usable * 0.38).floor();
        let completed = (usable * 0.40).floor();
        board.section_card(Section::Active, rect(0.0, 0.0, active, height));
        board.section_card(
            Section::Completed,
            rect(active + GAP, 0.0, completed, height),
        );
        board.card(
            Pane::Recent,
            rect(
                active + completed + 2.0 * GAP,
                0.0,
                usable - active - completed,
                height,
            ),
            SAND,
            |board, doc, w| board.recent(doc, w),
        );
    } else if width >= 490.0 && height >= 220.0 {
        let left = ((width - GAP) / 2.0).floor();
        let top = height - 82.0 - GAP;
        board.section_card(Section::Active, rect(0.0, 0.0, left, top));
        board.section_card(
            Section::Completed,
            rect(left + GAP, 0.0, width - left - GAP, top),
        );
        board.card(
            Pane::Recent,
            rect(0.0, top + GAP, width, 82.0),
            SAND,
            |board, doc, w| board.recent(doc, w),
        );
    } else {
        board.stacked(
            Pane::StackedOverview,
            frame,
            &[
                (Pane::Active, MINT),
                (Pane::Completed, LAVENDER),
                (Pane::Recent, SAND),
            ],
            None,
        );
    }
    board.output
}

impl Board<'_> {
    fn scroller(&self, frame: NSRect) -> Retained<NSScrollView> {
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(self.root.mtm()), frame);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setAutohidesScrollers(true);
        scroll.setLineScroll(28.0);
        scroll
    }

    fn set_scroll(&mut self, key: Pane, scroll: Retained<NSScrollView>, doc: &Canvas, height: f64) {
        let size = scroll.contentSize();
        doc.setFrame(rect(0.0, 0.0, size.width, height.max(size.height)));
        scroll.setDocumentView(Some(doc));
        if let Some(position) = self.positions.get(&key) {
            let clip: Retained<NSClipView> = scroll.contentView();
            clip.scrollToPoint(NSPoint::new(
                0.0,
                position.y.min((height - size.height).max(0.0)),
            ));
            scroll.reflectScrolledClipView(&clip);
        }
        self.output.scrolls.push((key, scroll));
    }

    fn card(
        &mut self,
        key: Pane,
        frame: NSRect,
        tone: u32,
        build: impl FnOnce(&mut Self, &Canvas, f64) -> f64,
    ) {
        let surface = Canvas::new(self.root.mtm(), frame);
        surface.backdrop(tone);
        self.root.addSubview(&surface);
        // A small top/bottom inset keeps the scroll content clear of the curved corners.
        let scroll = self.scroller(rect(0.0, 3.0, frame.size.width, frame.size.height - 6.0));
        surface.addSubview(&scroll);
        let doc = Canvas::new(self.root.mtm(), NSRect::ZERO);
        let height = build(self, &doc, scroll.contentSize().width);
        self.set_scroll(key, scroll, &doc, height);
    }

    fn section_card(&mut self, section: Section, frame: NSRect) {
        let (pane, tone) = match section {
            Section::Active => (Pane::Active, MINT),
            Section::Completed => (Pane::Completed, LAVENDER),
        };
        self.card(pane, frame, tone, |board, doc, w| {
            board.section(doc, w, section)
        });
    }

    fn stacked(
        &mut self,
        key: Pane,
        frame: NSRect,
        cards: &[(Pane, u32)],
        selected: Option<&SessionSummary>,
    ) {
        let scroll = self.scroller(frame);
        self.root.addSubview(&scroll);
        let doc = Canvas::new(self.root.mtm(), NSRect::ZERO);
        let width = scroll.contentSize().width;
        let mut y = 0.0;
        for (pane, tone) in cards {
            let surface = Canvas::new(self.root.mtm(), NSRect::ZERO);
            doc.addSubview(&surface);
            let height = match pane {
                Pane::Active => self.section(&surface, width, Section::Active),
                Pane::Completed => self.section(&surface, width, Section::Completed),
                Pane::Recent => self.recent(&surface, width),
                Pane::Detail => self.detail(&surface, width, 0.0, selected.expect("detail row")),
                Pane::Log => self.log(&surface, width),
                _ => unreachable!("stacked cards must be leaf panes"),
            };
            surface.setFrame(rect(0.0, y, width, height));
            surface.backdrop(*tone);
            y += height + GAP;
        }
        self.set_scroll(key, scroll, &doc, y - GAP);
    }

    fn button(
        &mut self,
        doc: &Canvas,
        frame: NSRect,
        id: String,
        label: &str,
        command: Command,
    ) -> Retained<ActionButton> {
        let control = ActionButton::new(self.root, frame, id, label, command);
        doc.addSubview(&control);
        self.output.buttons.push(control.clone());
        control
    }

    fn control(&mut self, doc: &Canvas, frame: NSRect, title: &str, label: &str, control: Control) {
        let (background, alpha, ink) = match control.tone {
            Tone::Primary => (INK, 1.0, 0xf3faf5),
            Tone::Danger => (0xf3bcb3, 1.0, 0x732820),
            Tone::Quiet => (0xffffff, 0.30, INK),
        };
        doc.shape(frame, 6.0, background, alpha);
        let title = text(
            doc,
            title,
            rect(
                frame.origin.x + 2.0,
                frame.origin.y + (frame.size.height - 15.0) / 2.0,
                frame.size.width - 4.0,
                15.0,
            ),
            10.0,
            true,
            ink,
        );
        title.setAlignment(NSTextAlignment::Center);
        title.setAccessibilityElement(false);
        self.button(doc, frame, control.id, label, control.command);
    }

    fn heading(&self, doc: &Canvas, name: &str, count: Option<usize>, width: f64, y: f64) {
        let heading = count.map_or_else(|| name.to_owned(), |count| format!("{name}  {count}"));
        let field = text(
            doc,
            &heading,
            rect(PAD, y, width - 2.0 * PAD, 18.0),
            12.0,
            true,
            INK,
        );
        field.setAccessibilityRole(Some(unsafe { NSAccessibilityHeadingRole }));
    }

    fn notice(&self, doc: &Canvas, width: f64, y: f64) -> f64 {
        let Some(notice) = &self.model.notice else {
            return y;
        };
        let (copy, background, ink) = match notice {
            SessionNotice::Status(copy) => (copy, 0xd2e4da, 0x213e31),
            SessionNotice::Error(copy) => (copy, 0xf1c0b6, 0x6b2c27),
        };
        let height = wrap(
            doc,
            copy,
            PAD + 7.0,
            y + 5.0,
            width - 2.0 * PAD - 14.0,
            11.0,
            ink,
        );
        doc.shape(
            rect(PAD, y, width - 2.0 * PAD, height + 10.0),
            6.0,
            background,
            1.0,
        );
        y + height + 16.0
    }

    fn empty(&mut self, doc: &Canvas, width: f64) -> f64 {
        let y = self.notice(doc, width, 10.0);
        let title = text(
            doc,
            "No sessions yet",
            rect(PAD, y + 12.0, width - 2.0 * PAD, 23.0),
            16.0,
            true,
            INK,
        );
        title.setAlignment(NSTextAlignment::Center);
        let hint = text(
            doc,
            "Agent activity will appear here.",
            rect(PAD, y + 38.0, width - 2.0 * PAD, 17.0),
            11.0,
            false,
            MUTED,
        );
        hint.setAlignment(NSTextAlignment::Center);
        y + 70.0
    }

    fn section(&mut self, doc: &Canvas, width: f64, section: Section) -> f64 {
        let groups = match section {
            Section::Active => &self.model.snapshot.active,
            Section::Completed => &self.model.snapshot.completed,
        };
        let count: usize = groups.iter().map(|group| group.sessions.len()).sum();
        let title = match section {
            Section::Active => "Active",
            Section::Completed => "Completed",
        };
        self.heading(
            doc,
            title,
            Some(count),
            if section == Section::Completed && count > 0 {
                width - 111.0
            } else {
                width
            },
            8.0,
        );
        if section == Section::Completed && count > 0 {
            let scope = HistoryScope::AllCompleted;
            let armed = self.model.armed(&scope);
            let title = if armed {
                format!("Confirm clear {count}")
            } else {
                "Clear completed".into()
            };
            self.control(
                doc,
                rect(width - PAD - 105.0, 7.0, 105.0, 21.0),
                &title,
                &title,
                Control::new(
                    "clear-completed",
                    Command::History(scope.clone(), self.model.targets(&scope)),
                )
                .danger(armed),
            );
        }

        let mut y = 32.0;
        if section == Section::Active {
            y = self.notice(doc, width, y);
        }
        if count == 0 {
            text(
                doc,
                if section == Section::Active {
                    "No active sessions"
                } else {
                    "No completed sessions"
                },
                rect(PAD, y + 3.0, width - 2.0 * PAD, 17.0),
                11.0,
                false,
                MUTED,
            );
            y += 26.0;
        }
        for group in groups {
            if group.sessions.len() == 1 {
                y = self.row(doc, width, y, &group.primary_session, Row::Single);
            } else {
                let id = GroupId::new(section, group);
                y = self.row(
                    doc,
                    width,
                    y,
                    &group.primary_session,
                    Row::Group(&id, group),
                );
                if self.model.expanded.contains(&id) {
                    for session in &group.sessions {
                        y = self.row(doc, width, y, session, Row::Child);
                    }
                }
            }
        }
        y + PAD
    }

    fn row(
        &mut self,
        doc: &Canvas,
        width: f64,
        y: f64,
        row: &SessionSummary,
        kind: Row<'_>,
    ) -> f64 {
        let child = matches!(kind, Row::Child);
        let x = if child { PAD + 13.0 } else { PAD };
        let w = width - x - PAD;
        let h = if child { 60.0 } else { 66.0 };
        doc.shape(rect(x, y, w, h), 8.0, INK, if child { 0.028 } else { 0.06 });

        let (title, description, subtitle, id, label, command, actions, expanded, timestamp) =
            match kind {
                Row::Group(group_id, group) => {
                    let n = group.sessions.len();
                    let expanded = self.model.expanded.contains(group_id);
                    let status_count = if group_id.section == Section::Completed {
                        format!("{n} done sessions")
                    } else if group.active_count > 0 {
                        format!("{} active · {n} sessions", group.active_count)
                    } else if group
                        .sessions
                        .iter()
                        .all(|item| item.status == SessionStatus::Inactive)
                    {
                        format!("{n} inactive sessions")
                    } else {
                        format!("{n} sessions")
                    };
                    let verb = if expanded { "Collapse" } else { "Expand" };
                    let scope = if group_id.section == Section::Completed {
                        HistoryScope::CompletedGroup(group_id.clone())
                    } else {
                        HistoryScope::InactiveGroup(group_id.clone())
                    };
                    let targets = self.model.targets(&scope);
                    let actions = if targets.is_empty() {
                        Vec::new()
                    } else if group_id.section == Section::Completed {
                        vec![RowAction::clear(
                            format!("clear-{}", group_id.identifier()),
                            format!("Clear completed {} group", row.project),
                            scope,
                            targets,
                        )]
                    } else {
                        let armed = self.model.armed(&scope);
                        let verb = if armed { "Confirm remove" } else { "Remove" };
                        vec![RowAction {
                            title: if armed { "Confirm" } else { "⌫" },
                            label: format!("{verb} {n} inactive {} sessions", row.project),
                            width: if armed { 53.0 } else { 25.0 },
                            control: Control::new(
                                format!("remove-{}", group_id.identifier()),
                                Command::History(scope, targets),
                            )
                            .danger(armed),
                        }]
                    };
                    (
                        format!("{}  ×{n}", row.project),
                        status_count,
                        row.workspace.as_str(),
                        group_id.identifier(),
                        format!("{verb} {}, {n} sessions", row.project),
                        Command::Toggle(group_id.clone()),
                        actions,
                        Some(expanded),
                        group.last_activity_at_ms,
                    )
                }
                Row::Single | Row::Child => {
                    let target = &row.conversation_id;
                    let title = if child {
                        short_id(target)
                    } else {
                        row.project.as_str()
                    };
                    let qualifier = if child {
                        format!(" {}", short_id(target))
                    } else {
                        String::new()
                    };
                    let mut actions = vec![RowAction {
                        title: "⌖",
                        label: format!(
                            "Focus {}{qualifier} session in {}",
                            row.project,
                            focus_host(row)
                        ),
                        width: 25.0,
                        control: Control::new(
                            format!("focus:{target}"),
                            Command::Focus(target.clone()),
                        ),
                    }];
                    if row.status == SessionStatus::Done {
                        let scope = HistoryScope::CompletedSession(target.clone());
                        actions.push(RowAction::clear(
                            format!("clear:{target}"),
                            format!("Clear completed {}{qualifier} session", row.project),
                            scope.clone(),
                            self.model.targets(&scope),
                        ));
                    }
                    (
                        title.into(),
                        row.activity.detail.clone(),
                        if child {
                            row.project.as_str()
                        } else {
                            row.workspace.as_str()
                        },
                        format!("open:{target}"),
                        format!("Open {}{qualifier} session details", row.project),
                        Command::Open(target.clone()),
                        actions,
                        None,
                        row.last_activity_at_ms,
                    )
                }
            };

        let action_width: f64 = actions.iter().map(|action| action.width + 4.0).sum();
        let body_width = w - action_width - 7.0;
        let (pill, glyph, pill_bg, pill_ink) = status(row);
        let glyph_x = x + if expanded.is_some() { 19.0 } else { 7.0 };
        if let Some(expanded) = expanded {
            self.print(
                doc,
                if expanded { "⌄" } else { "›" },
                rect(x + 5.0, y + 21.0, 14.0, 20.0),
                14.0,
                true,
                INK,
            );
        }
        let end = self.illustration(
            doc,
            row,
            glyph_x,
            y + (h - 23.0) / 2.0,
            glyph,
            pill_bg,
            pill_ink,
            !child && body_width > 176.0,
        );
        let text_x = end + 6.0;
        let text_width = x + body_width - text_x;
        let badge_width = 11.0 + pill.len() as f64 * 5.8;
        let show_pill = text_width >= badge_width + 48.0;
        let title_width = if show_pill {
            text_width - badge_width - 4.0
        } else {
            text_width
        };
        self.print(
            doc,
            &title,
            rect(text_x, y + 5.0, title_width, 17.0),
            12.0,
            true,
            INK,
        );
        if show_pill {
            let badge = rect(text_x + title_width + 3.0, y + 7.0, badge_width, 14.0);
            doc.shape(badge, 6.0, pill_bg, 1.0);
            let field = self.print(doc, pill, badge, 9.0, true, pill_ink);
            field.setAlignment(NSTextAlignment::Center);
        }

        // Keep the status readable at tighter widths by sharing the activity line.
        let description = if show_pill {
            description
        } else {
            format!("{pill} · {description}")
        };
        self.print(
            doc,
            &description,
            rect(text_x, y + 22.0, text_width, 15.0),
            11.0,
            false,
            INK,
        );
        self.print(
            doc,
            subtitle,
            rect(text_x, y + 36.0, text_width, 13.0),
            9.5,
            false,
            MUTED,
        );
        let age = age(self.model.now_ms, timestamp);
        let meta = format!("{}  ·  {age}", model_name(&row.model));
        self.print(
            doc,
            &meta,
            rect(text_x, y + h - 15.0, text_width, 13.0),
            9.0,
            true,
            MUTED,
        );
        let accessible = format!("{label}, {pill}, {description}, {subtitle}, {meta}");
        let control = self.button(
            doc,
            rect(x, y, body_width + 3.0, h),
            id,
            &accessible,
            command,
        );
        if let Some(expanded) = expanded {
            // objc2 exposes this setter on the protocol, while NSButton has AppKit's implementation.
            unsafe { msg_send![&control, setAccessibilityExpanded: expanded] }
        }
        let mut right = x + body_width + 6.0;
        for action in actions {
            self.control(
                doc,
                rect(right, y + (h - 24.0) / 2.0, action.width, 24.0),
                action.title,
                &action.label,
                action.control,
            );
            right += action.width + 4.0;
        }
        self.tasks(doc, width, y + h + 5.0, row, x + 7.0)
    }

    fn illustration(
        &self,
        doc: &Canvas,
        row: &SessionSummary,
        x: f64,
        y: f64,
        glyph: &str,
        background: u32,
        ink: u32,
        show_pet: bool,
    ) -> f64 {
        let pet_frame = rect(x, y - 4.0, 33.0, 31.0);
        let x = if show_pet
            && let Some(pet) = self
                .model
                .pet
                .as_ref()
                .and_then(|paint| paint(row, pet_frame, doc.mtm()))
        {
            pet.setFrame(pet_frame);
            pet.setAccessibilityElement(false);
            doc.addSubview(&pet);
            x + 36.0
        } else {
            x
        };
        let frame = rect(x, y, 23.0, 23.0);
        doc.shape(frame, 11.5, background, 1.0);
        self.print(doc, glyph, rect(x, y + 2.0, 23.0, 19.0), 14.0, true, ink)
            .setAlignment(NSTextAlignment::Center);
        x + 23.0
    }

    fn print(
        &self,
        doc: &Canvas,
        value: &str,
        frame: NSRect,
        size: f64,
        bold: bool,
        rgb: u32,
    ) -> Retained<NSTextField> {
        let field = text(doc, value, frame, size, bold, rgb);
        field.setAccessibilityElement(false);
        field
    }

    fn tasks(&self, doc: &Canvas, width: f64, mut y: f64, row: &SessionSummary, x: f64) -> f64 {
        let Some(tasks) = &row.tasks else {
            return y;
        };
        if !(tasks.availability == TaskAvailability::Unavailable
            || !tasks.tasks.is_empty()
            || tasks.omitted_count > 0)
        {
            return y;
        }
        let start = y;
        let x = x + 7.0;
        let w = width - x - PAD - 7.0;
        text(
            doc,
            "Subagent tasks",
            rect(x, y + 4.0, w, 16.0),
            11.0,
            true,
            INK,
        );
        y += 22.0;
        let last_observed =
            row.tasks_observed_at
                .as_deref()
                .map_or("time unavailable".into(), |t| {
                    format!(
                        "{} UTC",
                        time(halo_core::protocol::parse_timestamp_ms(t).unwrap_or_default())
                    )
                });
        y += wrap(
            doc,
            &format!("Last observed {last_observed} · not a live heartbeat"),
            x,
            y,
            w,
            10.0,
            MUTED,
        ) + 2.0;
        if row.status == SessionStatus::Inactive {
            y += wrap(
                doc,
                "Parent inactive · task state is historical",
                x,
                y,
                w,
                10.0,
                MUTED,
            ) + 2.0;
        }
        if tasks.omitted_count > 0 {
            y += wrap(
                doc,
                &format!("{} older tasks omitted", tasks.omitted_count),
                x,
                y,
                w,
                10.0,
                MUTED,
            ) + 2.0;
        }
        if tasks.availability == TaskAvailability::Unavailable {
            y += wrap(
                doc,
                "Unavailable · owner-scoped service not ready",
                x,
                y,
                w,
                10.0,
                MUTED,
            ) + 2.0;
        }
        for task in &tasks.tasks {
            let state = match task.status {
                TaskStatus::Queued => "Queued",
                TaskStatus::Running => "Running",
                TaskStatus::Completed => "Completed",
                TaskStatus::Aborted => "Aborted",
                TaskStatus::Stopped => "Stopped",
                TaskStatus::Error => "Error",
            };
            let began = task.started_at.map_or("Start unavailable".into(), |ms| {
                format!("Started {}", task_time(ms))
            });
            let timing = task.completed_at.map_or_else(
                || began.clone(),
                |ms| format!("{began} · Ended {}", task_time(ms)),
            );
            y += wrap(
                doc,
                &format!("{} · {} · {state}", task.role, task.id),
                x,
                y + 3.0,
                w,
                10.0,
                INK,
            ) + 3.0;
            y += wrap(doc, &timing, x, y, w, 9.5, MUTED) + 3.0;
        }
        doc.shape(
            rect(x - 6.0, start, w + 12.0, y - start + 4.0),
            6.0,
            0xffffff,
            0.21,
        );
        y + 10.0
    }

    fn recent(&self, doc: &Canvas, width: f64) -> f64 {
        let events = &self.model.snapshot.recent;
        self.heading(doc, "Recent activity", Some(events.len()), width, 8.0);
        if events.is_empty() {
            text(
                doc,
                "No recent activity",
                rect(PAD, 33.0, width - 2.0 * PAD, 17.0),
                11.0,
                false,
                MUTED,
            );
            return 62.0;
        }
        let mut y = 31.0;
        for event in events {
            let activity = event_activity(event);
            let label = format!(
                "{}   {}",
                time(event.timestamp_ms()),
                event.event_type().as_str()
            );
            text(
                doc,
                &label,
                rect(PAD, y, width - 2.0 * PAD, 16.0),
                10.0,
                true,
                INK,
            );
            let detail = if activity.detail.is_empty() {
                activity.label
            } else {
                &activity.detail
            };
            text(
                doc,
                detail,
                rect(PAD, y + 15.0, width - 2.0 * PAD, 15.0),
                10.0,
                false,
                MUTED,
            );
            doc.shape(rect(PAD, y + 33.0, width - 2.0 * PAD, 1.0), 0.0, INK, 0.12);
            y += 37.0;
        }
        y + 4.0
    }

    fn detail(&mut self, doc: &Canvas, width: f64, viewport: f64, row: &SessionSummary) -> f64 {
        let n = self.model.snapshot.rows.len();
        let noun = if n == 1 { "session" } else { "sessions" };
        self.control(
            doc,
            rect(PAD, 8.0, 120.0, 23.0),
            &format!("‹  Back to sessions  {n}"),
            &format!("Back to all {n} {noun}"),
            Control::new("back-to-sessions", Command::Back),
        );
        let mut y = 41.0;
        let (pill, glyph, background, ink) = status(row);
        let x = self.illustration(
            doc,
            row,
            PAD,
            y + 10.0,
            glyph,
            background,
            ink,
            width >= 230.0,
        ) + 10.0;
        let w = width - x - PAD;
        let title = match row.status {
            SessionStatus::Attention
                if matches!(row.activity.kind, ActivityKind::Asking)
                    || row.activity.label == "question" =>
            {
                "Question requested"
            }
            SessionStatus::Attention => "Approval requested",
            SessionStatus::Done => "Turn completed",
            SessionStatus::Error => "Activity failed",
            SessionStatus::Inactive => "Activity paused",
            SessionStatus::Idle => "Ready",
            SessionStatus::Working
                if matches!(
                    row.activity.kind,
                    ActivityKind::Thinking | ActivityKind::Model
                ) =>
            {
                "Model is working"
            }
            SessionStatus::Working => "Working",
        };
        let kicker = match row.status {
            SessionStatus::Working => "Current activity",
            SessionStatus::Done => "Completed",
            _ => pill,
        };
        text(
            doc,
            &format!("{kicker} · {}", row.project),
            rect(x, y, w, 15.0),
            10.0,
            true,
            MUTED,
        );
        let field = text(doc, title, rect(x, y + 14.0, w, 23.0), 17.0, true, INK);
        field.setAccessibilityRole(Some(unsafe { NSAccessibilityHeadingRole }));
        y += 39.0;
        let copy = if row.status == SessionStatus::Inactive {
            "No current activity observed"
        } else {
            &row.activity.detail
        };
        if !copy.is_empty() {
            y += wrap(doc, copy, x, y, w, 11.0, INK) + 3.0;
        }
        let meta = format!(
            "{}  ·  {}",
            model_name(&row.model),
            age(self.model.now_ms, row.last_activity_at_ms)
        );
        text(doc, &meta, rect(x, y, w, 14.0), 10.0, true, MUTED);
        y += 22.0;
        doc.shape(rect(PAD, y, width - 2.0 * PAD, 1.0), 0.0, INK, 0.18);
        y += 9.0;
        let cwd = self
            .model
            .detail
            .as_ref()
            .map_or(&row.workspace, |detail| &detail.cwd);
        y += wrap(doc, cwd, PAD, y, width - 2.0 * PAD, 11.0, INK) + 6.0;
        y += wrap(
            doc,
            if row.herdr_target.is_some() {
                "Focus the Herdr pane, with Ghostty fallback."
            } else {
                "Focus a matching Ghostty terminal."
            },
            PAD,
            y,
            width - 2.0 * PAD,
            10.0,
            MUTED,
        ) + 4.0;
        y = self.notice(doc, width, y);
        y = self.tasks(doc, width, y + 3.0, row, PAD);

        y = y.max(viewport - 45.0);
        let row_id = &row.conversation_id;
        self.control(
            doc,
            rect(PAD, y, 58.0, 27.0),
            "⌖  Focus",
            &format!("Focus {} session in {}", row.project, focus_host(row)),
            Control::new(format!("focus:{row_id}"), Command::Focus(row_id.clone())).primary(),
        );
        let mut x = PAD + 64.0;
        if row.status == SessionStatus::Done {
            let scope = HistoryScope::CompletedSession(row_id.clone());
            self.control(
                doc,
                rect(x, y, 43.0, 27.0),
                "Clear",
                &format!("Clear completed {} session", row.project),
                Control::new(
                    format!("clear:{row_id}"),
                    Command::History(scope.clone(), self.model.targets(&scope)),
                ),
            );
            x += 49.0;
        }
        let scope = HistoryScope::SelectedSession(row_id.clone());
        let armed = self.model.armed(&scope);
        let label = if armed {
            "Confirm remove"
        } else {
            "Remove history"
        };
        let control = Control::new(
            format!("delete:{row_id}"),
            Command::History(scope.clone(), self.model.targets(&scope)),
        )
        .danger(armed);
        self.control(doc, rect(x, y, 94.0, 27.0), label, label, control);
        y + 38.0
    }

    fn log(&self, doc: &Canvas, width: f64) -> f64 {
        text(
            doc,
            "Session log",
            rect(PAD, 10.0, width - 2.0 * PAD, 15.0),
            10.0,
            true,
            MUTED,
        );
        self.heading(doc, "Recent activity", None, width, 24.0);
        let Some(detail) = &self.model.detail else {
            text(
                doc,
                "Session context unavailable",
                rect(PAD, 52.0, width - 2.0 * PAD, 17.0),
                11.0,
                false,
                MUTED,
            );
            return 81.0;
        };
        let mut y = 46.0;
        if detail.events.is_empty() {
            text(
                doc,
                "No events captured yet",
                rect(PAD, y + 6.0, width - 2.0 * PAD, 17.0),
                11.0,
                false,
                MUTED,
            );
            y += 25.0;
        }
        for event in detail
            .events
            .iter()
            .filter(|event| event.event_type() != EventType::TaskSnapshot)
            .take(MAX_SESSION_EVENTS)
        {
            let activity = event_activity(event);
            let line_width = width - 2.0 * PAD;
            doc.shape(rect(PAD, y, line_width, 1.0), 0.0, INK, 0.17);
            text(
                doc,
                activity.label,
                rect(PAD, y + 7.0, line_width - 61.0, 15.0),
                11.0,
                true,
                INK,
            );
            text(
                doc,
                &time(event.timestamp_ms()),
                rect(width - PAD - 58.0, y + 7.0, 58.0, 15.0),
                10.0,
                false,
                MUTED,
            )
            .setAlignment(NSTextAlignment::Right);
            y += 23.0;
            if !activity.detail.is_empty() {
                y += wrap(doc, &activity.detail, PAD, y, line_width, 10.0, INK) + 2.0;
            }
            y += 6.0;
        }
        y + PAD
    }
}

enum Row<'a> {
    Single,
    Child,
    Group(&'a GroupId, &'a WorkspaceGroup),
}

enum Tone {
    Quiet,
    Primary,
    Danger,
}

struct Control {
    id: String,
    command: Command,
    tone: Tone,
}

impl Control {
    fn new(id: impl Into<String>, command: Command) -> Self {
        Self {
            id: id.into(),
            command,
            tone: Tone::Quiet,
        }
    }

    fn primary(mut self) -> Self {
        self.tone = Tone::Primary;
        self
    }

    fn danger(mut self, armed: bool) -> Self {
        if armed {
            self.tone = Tone::Danger;
        }
        self
    }
}

struct RowAction {
    title: &'static str,
    label: String,
    width: f64,
    control: Control,
}

impl RowAction {
    fn clear(
        id: String,
        label: String,
        scope: HistoryScope,
        targets: Vec<crate::HistoryTarget>,
    ) -> Self {
        Self {
            title: "×",
            label,
            width: 25.0,
            control: Control::new(id, Command::History(scope, targets)),
        }
    }
}

fn focus_host(row: &SessionSummary) -> &'static str {
    if row.herdr_target.is_some() {
        "Herdr"
    } else {
        "Ghostty"
    }
}
