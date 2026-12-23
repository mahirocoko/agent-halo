//! Isolated AppKit smoke using only protocol-v2 fixture events.

#[cfg(target_os = "macos")]
mod smoke {
    use std::{cell::RefCell, path::Path, rc::Rc};

    use halo_core::{PresenceStore, presence::SessionStatus, protocol::Event};
    use halo_sessions_ui::{CompletedScope, SessionAction, SessionNotice, SessionsView};
    use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
    use objc2_app_kit::{
        NSAccessibility, NSApplication, NSBackingStoreType, NSBitmapImageFileType, NSControl,
        NSScrollView, NSTextField, NSView, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};
    use serde_json::{Value, json};

    const NOW: i64 = 1_797_002_720_000;

    fn event(
        id: &str,
        session: &str,
        project: &str,
        timestamp: &str,
        kind: &str,
        data: Value,
    ) -> Event {
        let mut event = json!({
            "version": 2, "id": id, "timestamp": timestamp, "type": kind, "data": data,
            "agentName": "Synthetic agent", "conversationId": session,
            "cwd": format!("/fixtures/workspaces/{project}"), "model": "fixture/sol"
        });
        if session == "pi:main" {
            event["agentId"] = json!(session);
            event["agentName"] = json!("Pi");
        }
        if session == "question" {
            event["runtime"] = json!({
                "sourcePid": 42088, "sourceStartedAtMs": NOW - 10_000, "sourceKind": "codexHost",
                "herdr": {
                    "socketPath": "/tmp/halo-fixture.sock", "paneId": "pane-fixture",
                    "sourcePid": 42088, "sourceStartedAtMs": NOW - 10_000
                }
            });
        }
        serde_json::from_value(event).unwrap()
    }

    fn stopped(id: &str, session: &str, project: &str, timestamp: &str) -> Event {
        event(
            id,
            session,
            project,
            timestamp,
            "turn_complete",
            json!({
                "hookEventName": "Stop", "source": "fixture", "message": "Fixture work complete"
            }),
        )
    }

    fn attention(id: &str, session: &str, project: &str, timestamp: &str, kind: &str) -> Event {
        event(
            id,
            session,
            project,
            timestamp,
            "attention_requested",
            json!({
                "hookEventName": "Notification", "source": "fixture", "kind": kind
            }),
        )
    }

    fn attach(store: &PresenceStore, view: &SessionsView, now_ms: i64) {
        let detail = view
            .selected_session_id()
            .and_then(|id| store.session_detail(&id, now_ms, None));
        view.apply(
            &store.project(now_ms, None),
            &store.recent_events().cloned().collect::<Vec<_>>(),
            now_ms,
            detail.as_ref(),
        );
    }

    fn descendants(view: &NSView) -> Vec<Retained<NSView>> {
        view.subviews()
            .iter()
            .flat_map(|child| {
                let descendants = descendants(&child);
                [child].into_iter().chain(descendants)
            })
            .collect()
    }

    fn visible_text(view: &SessionsView, query: &str) -> bool {
        descendants(view.view())
            .into_iter()
            .filter_map(|child| child.downcast::<NSTextField>().ok())
            .any(|label| label.stringValue().to_string().contains(query))
    }

    fn control(view: &SessionsView, id: &str) -> Option<Retained<NSControl>> {
        let id = NSString::from_str(id);
        view.keyboard_controls().into_iter().find(|control| {
            control
                .accessibilityIdentifier()
                .is_some_and(|current| current == id)
        })
    }

    fn focused_control(window: &NSWindow) -> Option<String> {
        window
            .firstResponder()?
            .downcast::<NSControl>()
            .ok()?
            .accessibilityIdentifier()
            .map(|id| id.to_string())
    }

    fn scrollers(view: &SessionsView) -> Vec<Retained<NSScrollView>> {
        descendants(view.view())
            .into_iter()
            .filter_map(|child| child.downcast::<NSScrollView>().ok())
            .collect()
    }

    fn click(view: &SessionsView, id: &str, label: &str) {
        let button = control(view, id).unwrap_or_else(|| panic!("missing {id}"));
        assert!(
            button
                .accessibilityLabel()
                .unwrap()
                .to_string()
                .starts_with(label)
        );
        // SAFETY: Dispatch through the mounted NSButton's ordinary target/action.
        unsafe { button.performClick(None) };
    }

    fn save(view: &SessionsView, output: Option<&Path>, name: &str) {
        let Some(output) = output else {
            return;
        };
        std::fs::create_dir_all(output).unwrap();
        let root = view.view();
        let bounds = root.bounds();
        let bitmap = root.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
        root.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
        // SAFETY: Request a PNG containing the pixels from the AppKit capture.
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .unwrap();
        let path = output.join(format!("{name}.png"));
        std::fs::write(&path, png.to_vec()).unwrap();
        println!(
            "{name}: {}×{}, {} PNG bytes, {}",
            bitmap.pixelsWide(),
            bitmap.pixelsHigh(),
            png.length(),
            path.display()
        );
    }

    pub fn run() {
        let output = std::env::args_os().nth(1).map(std::path::PathBuf::from);
        let mtm = MainThreadMarker::new().expect("AppKit smoke needs the process main thread");
        let _app = NSApplication::sharedApplication(mtm);
        let bounds = NSRect::new(NSPoint::ZERO, NSSize::new(940.0, 256.0));
        // SAFETY: Private, offscreen AppKit fixture window with no app or bridge integration.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                bounds,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        let root = NSView::initWithFrame(NSView::alloc(mtm), bounds);
        window.setContentView(Some(&root));

        let actions = Rc::new(RefCell::new(Vec::new()));
        let view = SessionsView::new(mtm, bounds, {
            let actions = actions.clone();
            move |action| actions.borrow_mut().push(action)
        });
        root.addSubview(view.view());
        assert!(visible_text(&view, "No sessions yet"));
        view.set_notice(Some(SessionNotice::Error(
            "Fixture bridge unavailable".into(),
        )));
        assert!(visible_text(&view, "Fixture bridge unavailable"));
        assert!(view.keyboard_controls().is_empty());
        save(&view, output.as_deref(), "empty-error");
        view.set_notice(None);

        let mut store = PresenceStore::new();
        let old = "2026-12-10T00:00:00.000Z";
        let fresh = "2026-12-11T15:25:00.000Z";
        let recent = "2026-12-11T15:25:10.000Z";
        for event in [
            event(
                "inactive-a",
                "retired-a",
                "retired",
                old,
                "turn_start",
                json!({"inputCount": 1}),
            ),
            event(
                "inactive-b",
                "retired-b",
                "retired",
                old,
                "turn_start",
                json!({"inputCount": 1}),
            ),
            attention("ask", "question", "atlas", fresh, "question"),
            attention("approval", "approval", "beacon", fresh, "permission"),
            event(
                "work",
                "pi:main",
                "atlas",
                fresh,
                "llm_start",
                json!({"model": "fixture/sol"}),
            ),
            event(
                "tasks",
                "pi:main",
                "ignored",
                recent,
                "task_snapshot",
                json!({
                    "availability": "available", "omittedCount": 1, "tasks": [
                        {"id": "subagent-1", "role": "test", "status": "aborted", "startedAt": NOW - 3000, "completedAt": NOW - 2000}
                    ]
                }),
            ),
            event(
                "failed",
                "failed",
                "delta",
                fresh,
                "bridge_error",
                json!({"message": "Fixture provider failure"}),
            ),
            stopped("stopped-a", "done-a", "atlas", fresh),
            stopped("stopped-b", "done-b", "atlas", recent),
            stopped("stopped-c", "done-c", "boreal", recent),
        ] {
            store.apply_live(event);
        }
        assert_eq!(
            store
                .project(NOW, None)
                .sessions
                .iter()
                .find(|row| row.conversation_id == "pi:main")
                .unwrap()
                .status,
            SessionStatus::Working
        );
        attach(&store, &view, NOW);
        assert!(visible_text(&view, "Active  6"));
        assert!(visible_text(&view, "Completed  3"));
        assert!(visible_text(&view, "Approval needed"));
        assert!(visible_text(&view, "Fixture provider failure"));
        save(&view, output.as_deref(), "overview");
        root.setFrameSize(NSSize::new(560.0, 300.0));
        assert_eq!(view.view().frame().size.width, 560.0);
        save(&view, output.as_deref(), "panel-width");
        root.setFrameSize(bounds.size);

        let active_atlas = "group:active:cwd:/fixtures/workspaces/atlas";
        let complete_atlas = "group:completed:cwd:/fixtures/workspaces/atlas";
        click(&view, active_atlas, "Expand atlas, 2 sessions");
        assert!(control(&view, "open:question").is_some());
        assert!(control(&view, "open:pi:main").is_some());
        assert!(visible_text(&view, "Last observed"));
        assert!(visible_text(&view, "Aborted"));
        save(&view, output.as_deref(), "expanded");
        click(
            &view,
            "focus:question",
            "Focus atlas question session in Herdr",
        );
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(SessionAction::Focus {
                conversation_id: "question".into()
            })
        );
        view.set_notice(Some(SessionNotice::Status("Fixture Ghostty match".into())));
        assert!(visible_text(&view, "Fixture Ghostty match"));
        view.set_notice(None);

        click(
            &view,
            "open:question",
            "Open atlas question session details",
        );
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(SessionAction::SelectionChanged(Some("question".into())))
        );
        assert_eq!(
            focused_control(&window).as_deref(),
            Some("back-to-sessions")
        );
        assert!(visible_text(&view, "Question requested"));
        view.set_detail(store.session_detail("approval", NOW, None));
        assert!(visible_text(&view, "Session context unavailable"));
        view.set_detail(store.session_detail("question", NOW, None));
        assert!(visible_text(&view, "Session log"));
        assert!(!visible_text(&view, "Session context unavailable"));
        save(&view, output.as_deref(), "detail");
        click(&view, "delete:question", "Remove history");
        assert!(actions.borrow().is_empty());
        assert!(view.handle_escape());
        click(&view, "delete:question", "Remove history");
        click(&view, "delete:question", "Confirm remove");
        assert!(
            matches!(actions.borrow_mut().pop(), Some(SessionAction::DeleteHistory(targets))
            if targets.len() == 1 && targets[0].conversation_id == "question")
        );
        click(&view, "back-to-sessions", "Back to all 9 sessions");
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(SessionAction::SelectionChanged(None))
        );
        assert!(control(&view, "open:question").is_some());
        assert_eq!(focused_control(&window).as_deref(), Some("open:question"));

        click(&view, complete_atlas, "Expand atlas, 2 sessions");
        click(
            &view,
            "clear:done-a",
            "Clear completed atlas done-a session",
        );
        assert!(
            matches!(actions.borrow_mut().pop(), Some(SessionAction::DismissCompleted { scope: CompletedScope::Session, targets })
            if targets.len() == 1 && targets[0].conversation_id == "done-a")
        );
        click(
            &view,
            &format!("clear-{complete_atlas}"),
            "Clear completed atlas group",
        );
        assert!(
            matches!(actions.borrow_mut().pop(), Some(SessionAction::DismissCompleted { scope: CompletedScope::Workspace, targets })
            if targets.len() == 2 && targets.iter().all(|target| target.status == SessionStatus::Done))
        );
        click(&view, "clear-completed", "Clear completed");
        assert!(actions.borrow().is_empty());
        store.apply_live(stopped("stopped-extra", "done-extra", "cairn", recent));
        attach(&store, &view, NOW);
        click(&view, "clear-completed", "Clear completed");
        click(&view, "clear-completed", "Confirm clear 4");
        assert!(
            matches!(actions.borrow_mut().pop(), Some(SessionAction::DismissCompleted { scope: CompletedScope::Section, targets }) if targets.len() == 4)
        );
        let remove = "remove-group:active:cwd:/fixtures/workspaces/retired";
        click(&view, remove, "Remove 2 inactive retired sessions");
        assert!(actions.borrow().is_empty());
        click(&view, remove, "Confirm remove 2 inactive retired sessions");
        assert!(
            matches!(actions.borrow_mut().pop(), Some(SessionAction::DeleteHistory(targets))
            if targets.len() == 2 && targets.iter().all(|target| target.status == SessionStatus::Inactive))
        );
        click(&view, remove, "Remove 2 inactive retired sessions");
        store.apply_live(attention(
            "fresh",
            "retired-a",
            "retired",
            recent,
            "question",
        ));
        attach(&store, &view, NOW);
        assert!(control(&view, remove).is_none());

        root.setFrameSize(NSSize::new(340.0, 250.0));
        assert_eq!(view.view().frame().size.width, 340.0);
        let scrolls = scrollers(&view);
        assert_eq!(scrolls.len(), 1);
        let scroll = &scrolls[0];
        let doc = scroll.documentView().unwrap();
        assert!(doc.frame().size.height > scroll.contentSize().height);
        scroll.contentView().scrollToPoint(NSPoint::new(0.0, 88.0));
        view.set_notice(Some(SessionNotice::Status("Fixture redraw".into())));
        let redrawn = &scrollers(&view)[0];
        assert_ne!(redrawn, scroll);
        assert_eq!(redrawn.contentView().bounds().origin.y, 88.0);
        view.set_notice(None);
        scrollers(&view)[0]
            .contentView()
            .scrollToPoint(NSPoint::ZERO);
        save(&view, output.as_deref(), "compact");

        click(&view, "open:approval", "Open beacon session details");
        assert!(visible_text(&view, "Approval requested"));
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(SessionAction::SelectionChanged(Some("approval".into())))
        );
        let mut filtered = store.project(NOW, None);
        filtered
            .sessions
            .retain(|row| row.conversation_id != "approval");
        view.apply(&filtered, &[], NOW, None);
        assert_eq!(view.selected_session_id(), None);
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(SessionAction::SelectionChanged(None))
        );
        assert!(control(&view, "open:approval").is_none());
        assert!(actions.borrow().is_empty());
        println!(
            "AppKit Sessions smoke passed: overview, attention/error, task context, detail/back, focus, history guards, resize and scroll."
        );
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    smoke::run();
}
