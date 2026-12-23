#[cfg(target_os = "macos")]
fn main() {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    use halo_focus::{FocusAction, FocusController, PomodoroPhase, PomodoroSettings, TimerStatus};
    use halo_focus_ui::{FocusIntent, FocusView, MoveState, MovementExercise};
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly, Message};
    use objc2_app_kit::{
        NSAccessibility, NSApplication, NSBackingStoreType, NSBitmapImageFileType, NSButton,
        NSControlTextEditingDelegate, NSEvent, NSEventModifierFlags, NSEventType, NSScrollView,
        NSTextField, NSView, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSDictionary, NSNotification, NSPoint, NSRange, NSRect, NSSize, NSString,
    };

    fn frame(width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::ZERO, NSSize::new(width, height))
    }

    fn find(root: &NSView, id: &str) -> Option<Retained<NSView>> {
        if root
            .accessibilityIdentifier()
            .is_some_and(|name| name.to_string() == id)
        {
            return root.retain().into();
        }
        root.subviews().iter().find_map(|view| find(&view, id))
    }

    fn control(root: &NSView, id: &str) -> Retained<NSButton> {
        find(root, id)
            .unwrap_or_else(|| panic!("Missing {id}"))
            .downcast()
            .unwrap()
    }

    fn click(button: &NSButton) {
        // SAFETY: The main-thread fixture retains the action target and button.
        unsafe { button.performClick(None) };
    }

    fn field(root: &NSView, id: &str) -> Retained<NSTextField> {
        find(root, id)
            .unwrap_or_else(|| panic!("Missing {id}"))
            .downcast()
            .unwrap()
    }

    fn scroll(root: &NSView, id: &str) -> Retained<NSScrollView> {
        find(root, id)
            .unwrap_or_else(|| panic!("Missing {id}"))
            .downcast()
            .unwrap()
    }

    fn mouse(window: &NSWindow, kind: NSEventType, x: f64, clicks: isize) -> Retained<NSEvent> {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind, NSPoint::new(x, 100.0), NSEventModifierFlags::empty(), 0.0,
            window.windowNumber(), None, 1, clicks, 1.0,
        ).unwrap()
    }

    fn key_event(window: &NSWindow, code: u16, key: &str) -> Retained<NSEvent> {
        let key = NSString::from_str(key);
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0,
            window.windowNumber(), None, &key, &key, false, code,
        ).unwrap()
    }

    fn has_label(root: &NSView, text: &str) -> bool {
        let own = root.downcast_ref::<NSTextField>().is_some_and(|label| {
            !label.isHiddenOrHasHiddenAncestor() && label.stringValue().to_string() == text
        });
        own || root.subviews().iter().any(|view| has_label(&view, text))
    }

    fn png(view: &NSView, file: PathBuf) {
        let bounds = view.bounds();
        view.displayIfNeeded();
        let bitmap = view.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
        view.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
        let data = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .unwrap();
        std::fs::write(&file, data.to_vec()).unwrap();
        println!(
            "{} × {}, {} bytes · {}",
            bitmap.pixelsWide(),
            bitmap.pixelsHigh(),
            data.length(),
            file.display()
        );
    }

    fn dispatch(
        controller: &mut FocusController,
        events: &RefCell<Vec<FocusIntent>>,
        action: FocusAction,
        now: u64,
    ) {
        assert_eq!(*events.borrow(), [FocusIntent::Timer(action.clone())]);
        events.borrow_mut().clear();
        // Synthetic actions exercise the real model while the harness ignores system effects.
        controller.dispatch(action, now);
    }

    let path = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .expect("Pass an output directory"),
    );
    std::fs::create_dir_all(&path).unwrap();
    let mtm = MainThreadMarker::new().unwrap();
    let _app = NSApplication::sharedApplication(mtm);
    let bounds = frame(540.0, 314.0);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            bounds,
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    let events = Rc::new(RefCell::new(Vec::<FocusIntent>::new()));
    let focus = FocusView::new(
        mtm,
        Rc::new({
            let events = events.clone();
            move |action| events.borrow_mut().push(action)
        }),
    );
    let root = focus.view();
    root.setFrame(bounds);
    window.setContentView(Some(root));
    let now = 1_798_020_000_000;
    let mut model = FocusController::default();
    focus.update(&model, now, &MoveState::Unavailable);
    assert!(!control(root, "focus-move-squat").isEnabled());
    assert!(!control(root, "focus-move-companion").isEnabled());
    assert!(!control(root, "focus-pomodoro-reset").isEnabled());
    assert_eq!(
        field(root, "focus-pomodoro-countdown")
            .stringValue()
            .to_string(),
        "25:00"
    );
    focus.update(&model, now, &MoveState::Ready);
    let keys: Vec<_> = focus
        .keyboard_controls()
        .map(|control| control.accessibilityIdentifier().unwrap().to_string())
        .collect();
    assert_eq!(
        keys,
        [
            "focus-pomodoro-start",
            "focus-pomodoro-skip",
            "focus-settings-toggle",
            "focus-divider-0",
            "focus-stopwatch-start",
            "focus-divider-1",
            "focus-move-squat",
            "focus-move-reach",
            "focus-move-companion",
        ]
    );
    assert_eq!(
        control(root, "focus-move-reach")
            .accessibilityLabel()
            .unwrap()
            .to_string(),
        "Start 10 Overhead Reaches movement break"
    );
    png(root, path.join("focus-wide.png"));
    let highlighted = [
        control(root, "focus-pomodoro-start"),
        control(root, "focus-stopwatch-start"),
        control(root, "focus-move-squat"),
    ];
    for button in &highlighted {
        button.highlight(true);
    }
    png(root, path.join("focus-highlighted.png"));
    for button in &highlighted {
        button.highlight(false);
    }

    click(&control(root, "focus-pomodoro-start"));
    dispatch(&mut model, &events, FocusAction::StartPomodoro, now);
    click(&control(root, "focus-stopwatch-start"));
    dispatch(&mut model, &events, FocusAction::StartStopwatch, now);
    focus.update(&model, now + 1_000, &MoveState::Ready);
    assert_eq!(
        field(root, "focus-pomodoro-countdown")
            .stringValue()
            .to_string(),
        "24:59"
    );
    assert_eq!(
        field(root, "focus-stopwatch-elapsed")
            .stringValue()
            .to_string(),
        "00:00:01"
    );

    click(&control(root, "focus-settings-toggle"));
    let input = field(root, "focus-minutes");
    assert!(!input.isHiddenOrHasHiddenAncestor());
    assert!(input.needsPanelToBecomeKey());
    assert!(
        focus.keyboard_controls().any(|control| control
            .accessibilityIdentifier()
            .unwrap()
            .to_string()
            == "focus-minutes")
    );
    assert!(window.makeFirstResponder(Some(&input)));
    let editor = input.currentEditor().expect("AppKit field editor");
    let edit = |contents: &str| {
        editor.setString(&NSString::from_str(contents));
        editor.setSelectedRange(NSRange::new(contents.len(), 0));
        let notice = unsafe {
            NSNotification::notificationWithName_object(
                &NSString::from_str("NSControlTextDidChangeNotification"),
                Some(&input),
            )
        };
        input.delegate().unwrap().controlTextDidChange(&notice);
    };
    edit("121");
    assert!(!control(root, "focus-settings-apply").isEnabled());
    assert!(has_label(root, "1–120"));
    edit("40");
    assert!(control(root, "focus-settings-apply").isEnabled());
    model.dispatch(FocusAction::Tick, now + 2_000);
    focus.update(&model, now + 2_000, &MoveState::Ready);
    assert_eq!(input.currentEditor().unwrap(), editor);
    assert_eq!(editor.string().to_string(), "40");
    assert_eq!(editor.selectedRange(), NSRange::new(2, 0));
    root.setFrameSize(NSSize::new(540.0, 450.0));
    assert_eq!(input.currentEditor().unwrap(), editor);
    png(root, path.join("focus-settings.png"));
    root.setFrameSize(bounds.size);

    click(&control(root, "focus-settings-apply"));
    let settings = PomodoroSettings {
        focus_minutes: 40,
        ..PomodoroSettings::default()
    };
    dispatch(
        &mut model,
        &events,
        FocusAction::SetPomodoroSettings(settings),
        now + 2_000,
    );
    focus.update(&model, now + 2_000, &MoveState::Ready);
    assert!(input.isHiddenOrHasHiddenAncestor());
    assert_eq!(
        field(root, "focus-pomodoro-countdown")
            .stringValue()
            .to_string(),
        "24:58"
    );
    click(&control(root, "focus-settings-toggle"));
    assert_eq!(input.stringValue().to_string(), "40");
    click(&control(root, "focus-settings-defaults"));
    assert_eq!(input.stringValue().to_string(), "25");
    assert_eq!(model.pomodoro_settings(), settings);
    assert!(events.borrow().is_empty());
    click(&control(root, "focus-settings-toggle"));
    click(&control(root, "focus-settings-toggle"));
    assert_eq!(input.stringValue().to_string(), "40");
    click(&control(root, "focus-settings-toggle"));
    click(&control(root, "focus-pomodoro-start"));
    dispatch(&mut model, &events, FocusAction::PausePomodoro, now + 2_000);
    focus.update(&model, now + 5_000, &MoveState::Ready);
    assert_eq!(model.pomodoro().status, TimerStatus::Paused);
    assert_eq!(
        control(root, "focus-pomodoro-start").title().to_string(),
        "Resume"
    );
    click(&control(root, "focus-pomodoro-restart"));
    dispatch(&mut model, &events, FocusAction::RestartPhase, now + 5_000);
    focus.update(&model, now + 5_000, &MoveState::Ready);
    assert_eq!(
        field(root, "focus-pomodoro-countdown")
            .stringValue()
            .to_string(),
        "40:00"
    );
    click(&control(root, "focus-pomodoro-skip"));
    dispatch(&mut model, &events, FocusAction::SkipPhase, now + 5_000);
    focus.update(&model, now + 5_000, &MoveState::Ready);
    assert_eq!(model.pomodoro().phase, PomodoroPhase::ShortBreak);
    let reset = control(root, "focus-pomodoro-reset");
    click(&reset);
    assert!(events.borrow().is_empty());
    assert_eq!(reset.title().to_string(), "Confirm reset");
    png(root, path.join("focus-confirm-reset.png"));
    focus.deactivate();
    assert_eq!(reset.title().to_string(), "Reset progress");
    click(&reset);
    assert!(events.borrow().is_empty());
    window.setContentView(None);
    assert!(root.window().is_none());
    window.setContentView(Some(root));
    assert_eq!(reset.title().to_string(), "Reset progress");
    click(&reset);
    assert!(events.borrow().is_empty());
    click(&reset);
    dispatch(&mut model, &events, FocusAction::ResetPomodoro, now + 5_000);
    assert_eq!(model.pomodoro_settings(), settings);

    let stopwatch = control(root, "focus-stopwatch-start");
    click(&stopwatch);
    dispatch(
        &mut model,
        &events,
        FocusAction::PauseStopwatch,
        now + 5_000,
    );
    focus.update(&model, now + 10_000, &MoveState::Ready);
    assert_eq!(
        field(root, "focus-stopwatch-elapsed")
            .stringValue()
            .to_string(),
        "00:00:05"
    );
    click(&stopwatch);
    dispatch(
        &mut model,
        &events,
        FocusAction::StartStopwatch,
        now + 10_000,
    );
    focus.update(&model, now + 11_000, &MoveState::Ready);
    click(&control(root, "focus-stopwatch-finish"));
    dispatch(
        &mut model,
        &events,
        FocusAction::FinishStopwatch,
        now + 11_000,
    );
    model.dispatch(FocusAction::StartStopwatch, now - 86_400_000);
    model.dispatch(FocusAction::FinishStopwatch, now - 86_396_000);
    focus.update(&model, now + 11_000, &MoveState::Ready);
    assert!(has_label(root, "Today"));
    assert!(has_label(root, "Yesterday"));
    assert!(has_label(root, "00:00:06"));

    click(&control(root, "focus-move-companion"));
    click(&control(root, "focus-move-squat"));
    click(&control(root, "focus-move-reach"));
    assert_eq!(
        events.take(),
        [
            FocusIntent::ShowCompanion,
            FocusIntent::StartMovement(MovementExercise::Squat),
            FocusIntent::StartMovement(MovementExercise::OverheadReach),
        ]
    );
    focus.update(
        &model,
        now + 11_000,
        &MoveState::OpeningExercise(MovementExercise::OverheadReach),
    );
    assert!(!control(root, "focus-move-reach").isEnabled());
    assert!(!control(root, "focus-move-squat").isEnabled());
    focus.update(
        &model,
        now + 11_000,
        &MoveState::Failed("Could not open Pet".into()),
    );
    assert!(has_label(root, "Could not open Pet"));
    png(root, path.join("focus-history.png"));

    root.setFrameSize(NSSize::new(345.0, 638.0));
    assert_eq!(root.bounds().size, NSSize::new(345.0, 638.0));
    let viewport = scroll(root, "focus-viewport");
    let move_scroll = scroll(root, "focus-card-move-scroll");
    assert!(viewport.hasVerticalScroller());
    assert!(!move_scroll.hasVerticalScroller());
    png(root, path.join("focus-narrow.png"));
    let show_pet = control(root, "focus-move-companion");
    focus.reveal_control(&show_pet);
    assert!(viewport.documentVisibleRect().origin.y > 0.0);
    assert_eq!(move_scroll.documentVisibleRect().origin.y, 0.0);
    png(root, path.join("focus-narrow-move.png"));

    let clear = control(root, "focus-stopwatch-clear");
    click(&clear);
    assert!(events.borrow().is_empty());
    focus.deactivate();
    assert_eq!(clear.title().to_string(), "Clear history");
    click(&clear);
    assert!(events.borrow().is_empty());
    click(&clear);
    dispatch(
        &mut model,
        &events,
        FocusAction::ClearStopwatchHistory,
        now + 11_000,
    );
    assert!(model.stopwatch_history().is_empty());
    model.dispatch(FocusAction::StartStopwatch, now + 11_000);
    focus.update(&model, now + 12_000, &MoveState::Ready);
    let discard = control(root, "focus-stopwatch-discard");
    click(&discard);
    assert!(events.borrow().is_empty());
    window.setContentView(None);
    window.setContentView(Some(root));
    assert_eq!(discard.title().to_string(), "Discard");
    click(&discard);
    assert!(events.borrow().is_empty());
    click(&discard);
    dispatch(
        &mut model,
        &events,
        FocusAction::DiscardStopwatch,
        now + 12_000,
    );
    assert_eq!(model.stopwatch().status, TimerStatus::Idle);
    assert!(model.stopwatch_history().is_empty());

    // Restore from a synthetic legacy array. Dragging previews the two
    // adjacent widths immediately and persists the result on mouse release.
    let stored = Rc::new(RefCell::new(None::<String>));
    focus.on_layout_changed({
        let stored = stored.clone();
        move |ratios| {
            stored.replace(Some(serde_json::to_string(&ratios).unwrap()));
        }
    });
    root.setFrameSize(bounds.size);
    let imported: [f64; 3] = serde_json::from_str("[0.42,0.29,0.29]").unwrap();
    focus.set_layout_ratios(imported);
    assert_eq!(focus.layout_ratios(), imported);
    assert!(stored.borrow().is_none());
    let divider = find(root, "focus-divider-0").unwrap();
    let second_divider = find(root, "focus-divider-1").unwrap();
    assert!(!divider.isHiddenOrHasHiddenAncestor());
    assert_eq!(
        divider.accessibilityRole().unwrap().to_string(),
        "AXSplitter"
    );
    let old_first = divider.frame().origin.x;
    let old_second = second_divider.frame().origin.x;
    let x = divider
        .convertPoint_toView(NSPoint::new(6.0, 100.0), None)
        .x;
    divider.mouseDown(&mouse(&window, NSEventType::LeftMouseDown, x, 1));
    divider.mouseDragged(&mouse(&window, NSEventType::LeftMouseDragged, x - 24.0, 1));
    assert!((divider.frame().origin.x - (old_first - 24.0)).abs() < 0.01);
    assert!((second_divider.frame().origin.x - old_second).abs() < 0.01);
    assert_eq!(focus.layout_ratios(), imported);
    assert!(stored.borrow().is_none());
    divider.mouseUp(&mouse(&window, NSEventType::LeftMouseUp, x - 24.0, 1));
    let dragged = focus.layout_ratios();
    assert_ne!(dragged, imported);
    let drag_json = stored.borrow().as_deref().unwrap().to_owned();

    // Stacking hides dividers from both visual and keyboard traversal and
    // keeps the chosen ratios available when the wide layout resumes.
    root.setFrameSize(NSSize::new(350.0, 314.0));
    assert!(divider.isHiddenOrHasHiddenAncestor());
    assert!(!focus.keyboard_controls().any(|control| {
        control
            .accessibilityIdentifier()
            .is_some_and(|id| id.to_string().starts_with("focus-divider"))
    }));
    assert_eq!(focus.layout_ratios(), dragged);
    assert_eq!(stored.borrow().as_deref(), Some(drag_json.as_str()));
    root.setFrameSize(bounds.size);
    assert!((divider.frame().origin.x - (old_first - 24.0)).abs() < 0.01);
    png(root, path.join("focus-resized.png"));

    // Mount a fresh AppKit view from the saved legacy-compatible payload.
    window.setContentView(None);
    assert!(root.window().is_none());
    let restored = FocusView::new(mtm, Rc::new(|_| {}));
    restored.set_layout_ratios(serde_json::from_str(&drag_json).unwrap());
    let restored_root = restored.view();
    restored_root.setFrame(bounds);
    window.setContentView(Some(restored_root));
    restored.update(&model, now + 12_000, &MoveState::Ready);
    let restored_divider = find(restored_root, "focus-divider-0").unwrap();
    let restored_second = find(restored_root, "focus-divider-1").unwrap();
    assert!((restored_divider.frame().origin.x - (old_first - 24.0)).abs() < 0.01);
    assert!((restored_second.frame().origin.x - old_second).abs() < 0.01);
    assert!(window.makeFirstResponder(Some(&restored_divider)));
    let right = key_event(&window, 124, "\u{f703}");
    let left = key_event(&window, 123, "\u{f702}");
    let home = key_event(&window, 115, "\u{f729}");
    restored_divider.keyDown(&right);
    assert!((restored_divider.frame().origin.x - (old_first - 8.0)).abs() < 0.01);
    restored_divider.keyDown(&left);
    assert!((restored_divider.frame().origin.x - (old_first - 24.0)).abs() < 0.01);
    assert!(restored_divider.accessibilityPerformIncrement());
    assert!((restored_divider.frame().origin.x - (old_first - 8.0)).abs() < 0.01);
    let x = restored_second
        .convertPoint_toView(NSPoint::new(6.0, 100.0), None)
        .x;
    restored_second.mouseDown(&mouse(&window, NSEventType::LeftMouseDown, x, 2));
    assert_eq!(restored.layout_ratios(), [0.40, 0.32, 0.28]);
    restored_second.keyDown(&left);
    assert_ne!(restored.layout_ratios(), [0.40, 0.32, 0.28]);
    restored_second.keyDown(&home);
    assert_eq!(restored.layout_ratios(), [0.40, 0.32, 0.28]);

    let baseline = restored_divider.frame().origin.x;
    let x = restored_divider
        .convertPoint_toView(NSPoint::new(6.0, 100.0), None)
        .x;
    restored_divider.mouseDown(&mouse(&window, NSEventType::LeftMouseDown, x, 1));
    restored_divider.mouseDragged(&mouse(&window, NSEventType::LeftMouseDragged, x - 20.0, 1));
    assert!((restored_divider.frame().origin.x - (baseline - 20.0)).abs() < 0.01);
    restored.deactivate();
    assert!((restored_divider.frame().origin.x - baseline).abs() < 0.01);
    assert_eq!(restored.layout_ratios(), [0.40, 0.32, 0.28]);

    println!(
        "Verified AppKit timer controls, editing through ticks, history, confirmation detach, typed Move actions, divider drag/arrow/reset, and restored layout on a fresh mount"
    );
    window.close();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("AppKit render smoke requires macOS");
}
