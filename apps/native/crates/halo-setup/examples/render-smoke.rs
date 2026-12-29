#[cfg(target_os = "macos")]
fn main() {
    use std::{cell::RefCell, rc::Rc};

    use halo_setup::{
        AssertionStatus, AwakeMode, BatteryPreference, BatteryStatus, ClosedLidStatus,
        DisplayOption, DisplayPreference, DisplayStatus, Permission, PermissionStatus,
        PetPreviewStatus, PreferenceEdit, SetupAction, SetupSection, SetupStatus, SetupView,
        ShellFinish, Store,
    };
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{
        NSAccessibility, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType,
        NSBezierPath, NSBitmapImageFileType, NSBitmapImageRep, NSButton, NSColor, NSControl,
        NSControlStateValueOff, NSControlStateValueOn, NSPopUpButton, NSResponder, NSScrollView,
        NSSegmentedControl, NSTextField, NSView, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSDictionary, NSNumber, NSObject, NSPoint, NSRect, NSSize, NSString, ns_string,
    };

    define_class!(
        #[unsafe(super(NSView, NSResponder, NSObject))]
        #[thread_kind = MainThreadOnly]
        struct FixtureBoard;

        impl FixtureBoard {
            #[unsafe(method(drawRect:))]
            fn paint(&self, _dirty: NSRect) {
                NSColor::blackColor().setFill();
                NSBezierPath::bezierPathWithRect(self.bounds()).fill();
            }
        }
    );

    fn bounds(width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::ZERO, NSSize::new(width, height))
    }

    fn fully_visible(view: &NSView) -> bool {
        let clipped = view.visibleRect();
        let bounds = view.bounds();
        clipped.origin.x <= bounds.origin.x
            && clipped.origin.y <= bounds.origin.y
            && clipped.origin.x + clipped.size.width >= bounds.origin.x + bounds.size.width
            && clipped.origin.y + clipped.size.height >= bounds.origin.y + bounds.size.height
    }

    fn find_control(view: &SetupView, id: &str) -> Option<Retained<NSControl>> {
        view.keyboard_controls().into_iter().find_map(|view| {
            let control = view.downcast::<NSControl>().ok()?;
            let identifier = control.accessibilityIdentifier()?;
            (identifier.to_string() == id).then_some(control)
        })
    }

    fn control(view: &SetupView, id: &str) -> Retained<NSControl> {
        find_control(view, id).expect(id)
    }

    fn send(control: &NSControl) {
        // SAFETY: The Setup view retains the AppKit target for this mounted control.
        assert!(unsafe { control.sendAction_to(control.action(), control.target().as_deref()) });
    }

    fn click(view: &SetupView, id: &str) {
        let control = control(view, id);
        let button = control.downcast_ref::<NSButton>().unwrap();
        // SAFETY: AppKit dispatches to the view's installed target.
        unsafe {
            button.performClick(None);
        }
    }

    fn find_text(view: &NSView, text: &str) -> Option<Retained<NSTextField>> {
        let children = view.subviews();
        (0..children.count()).find_map(|index| {
            let child = children.objectAtIndex(index);
            if let Some(label) = child.downcast_ref::<NSTextField>()
                && label.stringValue().to_string() == text
            {
                return child.downcast::<NSTextField>().ok();
            }
            find_text(&child, text)
        })
    }

    fn find_scroll(view: &NSView) -> Option<Retained<NSScrollView>> {
        let children = view.subviews();
        (0..children.count()).find_map(|index| {
            let child = children.objectAtIndex(index);
            child
                .downcast::<NSScrollView>()
                .ok()
                .or_else(|| find_scroll(&children.objectAtIndex(index)))
        })
    }

    fn find_button(view: &NSView, id: &str) -> Option<Retained<NSButton>> {
        let children = view.subviews();
        (0..children.count()).find_map(|index| {
            let child = children.objectAtIndex(index);
            if child
                .accessibilityIdentifier()
                .is_some_and(|name| name.to_string() == id)
            {
                return child.downcast::<NSButton>().ok();
            }
            find_button(&child, id)
        })
    }

    fn capture(
        view: &NSView,
        name: &str,
        output: Option<&std::path::Path>,
    ) -> Retained<NSBitmapImageRep> {
        let bounds = view.bounds();
        let bitmap = view.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
        view.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
        // SAFETY: PNG uses AppKit's default representation options.
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .unwrap();
        assert!(
            png.length() > 3_000,
            "Expected text and controls, got {} bytes",
            png.length()
        );
        if let Some(output) = output {
            std::fs::write(output.join(format!("{name}.png")), png.to_vec()).unwrap();
        }
        println!(
            "{name}: {}×{} AppKit render, {} PNG bytes",
            bitmap.pixelsWide(),
            bitmap.pixelsHigh(),
            png.length()
        );
        bitmap
    }

    fn selected_ink(bitmap: &NSBitmapImageRep, board: &NSView, button: &NSControl) -> (f64, f64) {
        let size = board.bounds().size;
        let point = button.convertPoint_toView(
            NSPoint::new(
                button.bounds().size.width - 14.0,
                button.bounds().size.height / 2.0,
            ),
            Some(board),
        );
        let x = point.x * bitmap.pixelsWide() as f64 / size.width;
        let y = (size.height - point.y) * bitmap.pixelsHigh() as f64 / size.height;
        let color = bitmap.colorAtX_y(x as isize, y as isize).unwrap();
        (color.redComponent(), color.blueComponent())
    }

    fn cue_pixels(bitmap: &NSBitmapImageRep, center: f64) -> usize {
        let x = (bitmap.pixelsWide() as f64 * center) as isize;
        let bottom = bitmap.pixelsHigh();
        (bottom - 24..bottom - 10)
            .flat_map(|y| (x - 12..x + 12).map(move |x| (x, y)))
            .filter(|&(x, y)| bitmap.colorAtX_y(x, y).unwrap().redComponent() > 0.35)
            .count()
    }

    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let temporary = tempfile::tempdir().unwrap();
    let store_dir = temporary.path().join("settings");
    let actions = Rc::new(RefCell::new(Vec::new()));
    let mount = || {
        let actions = actions.clone();
        SetupView::new(
            mtm,
            Rc::new(Store::open(&store_dir).unwrap()),
            move |action| {
                actions.borrow_mut().push(action);
            },
        )
    };
    // SAFETY: This isolated, non-visible NSWindow uses AppKit's designated initializer.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            bounds(320.0, 390.0),
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe {
        window.setReleasedWhenClosed(false);
    }
    // SAFETY: NSView's designated initializer. The fixture supplies the same obsidian shell backdrop as ShellView.
    let board: Retained<FixtureBoard> =
        unsafe { msg_send![FixtureBoard::alloc(mtm), initWithFrame: bounds(320.0, 390.0)] };
    window.setContentView(Some(&board));
    let output = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let primary = DisplayPreference {
        id: "macos:1".into(),
        fingerprint: "fixture-primary".into(),
        name: "Primary fixture".into(),
    };
    let status = SetupStatus {
        camera: PermissionStatus::NotDetermined,
        notifications: PermissionStatus::Allowed,
        display: DisplayStatus::Ready {
            displays: vec![DisplayOption {
                preference: primary,
                resolution: "1512 × 982".into(),
                primary: true,
            }],
            active_id: Some("macos:1".into()),
            fallback: true,
        },
        display_awake: AssertionStatus::Standby,
        system_awake: AssertionStatus::Standby,
        battery: BatteryStatus {
            preference: Some(BatteryPreference::default()),
            supported: true,
            can_arm: true,
            can_edit_threshold: true,
            ..Default::default()
        },
        pet_preview: PetPreviewStatus::Ready,
        closed_lid: ClosedLidStatus::Off,
        timed_awake_remaining_secs: None,
    };

    let view = mount();
    let store = Store::open(&store_dir).unwrap();
    let settings = view.settings().unwrap();
    let settings = settings
        .save(
            &store,
            &PreferenceEdit::Display(Some(DisplayPreference {
                id: "macos:2".into(),
                fingerprint: "fixture-offline".into(),
                name: "Travel fixture".into(),
            })),
        )
        .unwrap();
    view.reload_settings().unwrap();
    view.set_status(status.clone());
    view.view().setFrame(board.bounds());
    board.addSubview(view.view());
    let nav = control(&view, "setup-sections");
    nav.downcast_ref::<NSSegmentedControl>()
        .unwrap()
        .setSelectedSegment(2);
    send(&nav);
    let display = control(&view, "setup-display-picker");
    let popup = display.downcast_ref::<NSPopUpButton>().unwrap();
    assert_eq!(
        popup.titleOfSelectedItem().unwrap().to_string(),
        "Unavailable: Travel fixture"
    );
    assert_eq!(view.settings().unwrap().display, settings.display);
    println!(
        "Fixture display: saved Travel fixture stays selected while Primary fixture is active"
    );

    let awake = control(&view, "setup-display-awake");
    let segmented = awake.downcast_ref::<NSSegmentedControl>().unwrap();
    assert_eq!(segmented.selectedSegment(), 2);
    segmented.setSelectedSegment(0);
    send(&awake);
    let saved = view.settings().unwrap();
    assert_eq!(saved.display_awake, AwakeMode::On);
    assert_eq!(saved.system_awake, AwakeMode::Agent);
    assert_eq!(saved.shell_finish, ShellFinish::OledBlack);
    click(&view, "setup-finish-dynamic-glass");
    let saved = view.settings().unwrap();
    assert_eq!(saved.shell_finish, ShellFinish::DynamicGlass);
    assert!(matches!(
        actions.borrow().last(),
        Some(SetupAction::PreferenceSaved { .. })
    ));
    capture(&board, "setup-compact-display", output.as_deref());

    view.view().removeFromSuperview();
    assert!(view.view().window().is_none());
    drop(view);
    let view = mount();
    view.set_status(status);
    view.view().setFrame(board.bounds());
    board.addSubview(view.view());
    window.setContentSize(NSSize::new(830.0, 430.0));
    assert_eq!(view.view().bounds().size, NSSize::new(830.0, 430.0));
    click(&view, "setup-display");
    let awake = control(&view, "setup-display-awake");
    assert_eq!(
        awake
            .downcast_ref::<NSSegmentedControl>()
            .unwrap()
            .selectedSegment(),
        0
    );
    assert_eq!(
        control(&view, "setup-finish-dynamic-glass")
            .downcast_ref::<NSButton>()
            .unwrap()
            .state(),
        NSControlStateValueOn
    );
    assert_eq!(
        control(&view, "setup-finish-oled-black")
            .downcast_ref::<NSButton>()
            .unwrap()
            .state(),
        NSControlStateValueOff
    );
    assert_eq!(view.settings().unwrap(), saved);
    println!(
        "Real AppKit target/action → Off to On → detached and dropped NSView → new Store and NSView → display On, system Agent, finish OledBlack, revision {}",
        saved.revision
    );
    let display = capture(&board, "setup-wide-display", output.as_deref());
    for (id, state) in [
        ("setup-display", NSControlStateValueOn),
        ("setup-pet", NSControlStateValueOff),
    ] {
        let button = control(&view, id);
        assert_eq!(button.downcast_ref::<NSButton>().unwrap().state(), state);
        assert!(button.accessibilityLabel().is_some());
        let (red, blue) = selected_ink(&display, &board, &button);
        assert!(if state == NSControlStateValueOn {
            blue > 0.60 && blue > red + 0.40
        } else {
            red < 0.25 && blue < 0.25
        });
    }
    let critical_copy =
        "Halo requests system sleep at 15% or less on battery, even when a keep-awake mode is on.";
    assert!(find_text(view.view(), "Critical battery sleep").is_some());
    assert!(find_text(view.view(), critical_copy).is_some());
    assert!(find_text(view.view(), "Optional low-battery sleep").is_some());
    assert!(find_text(
        view.view(),
        "Off. Requests sleep once below 10% on battery. Choose 17% or higher to sleep earlier. Edit while Off. Arming may sleep immediately."
    ).is_some());
    let arm = control(&view, "setup-battery-armed");
    // SAFETY: NSButton's accessibility role is an AppKit NSString.
    let role: Retained<NSString> = unsafe { msg_send![&*arm, accessibilityRole] };
    assert_eq!(role.to_string(), "AXCheckBox");
    // SAFETY: The custom checkbox exposes its AppKit state as an NSNumber.
    let value: Retained<NSNumber> = unsafe { msg_send![&*arm, accessibilityValue] };
    assert!(!value.boolValue());
    assert_eq!(
        arm.downcast_ref::<NSButton>().unwrap().state(),
        NSControlStateValueOff
    );

    let count = actions.borrow().len();
    let threshold = control(&view, "setup-battery-threshold");
    threshold.setStringValue(ns_string!("101"));
    send(&threshold);
    assert_eq!(actions.borrow().len(), count);
    assert!(find_control(&view, "setup-battery-armed").is_none());
    let threshold = control(&view, "setup-battery-threshold");
    assert!(window.makeFirstResponder(Some(&threshold)));
    threshold
        .currentEditor()
        .unwrap()
        .setString(ns_string!("25"));
    assert!(window.makeFirstResponder(None));
    assert!(matches!(
        actions.borrow().last(),
        Some(SetupAction::SetBatterySleepThreshold(25))
    ));
    assert!(find_control(&view, "setup-battery-armed").is_none());
    let battery = BatteryStatus {
        preference: Some(BatteryPreference {
            armed: false,
            threshold_percent: 25,
        }),
        supported: true,
        can_arm: true,
        can_edit_threshold: true,
        ..Default::default()
    };
    view.set_battery_status(battery.clone());
    let arm = control(&view, "setup-battery-armed");
    assert!(window.makeFirstResponder(Some(&arm)));
    let first = window.firstResponder().unwrap();
    let arm_responder: &NSResponder = &arm;
    assert!(std::ptr::eq(arm_responder, &*first));
    // SAFETY: Send the native accessibility action to this enabled fixture checkbox.
    let pressed: bool = unsafe { msg_send![&*arm, accessibilityPerformPress] };
    assert!(pressed);
    assert!(matches!(
        actions.borrow().last(),
        Some(SetupAction::SetBatterySleepArmed(true))
    ));
    view.set_battery_status(battery.clone()); // Fixture rejects arming and confirms it stayed Off.
    assert!(find_control(&view, "setup-battery-armed").is_some());
    view.set_battery_status(BatteryStatus {
        preference: Some(BatteryPreference {
            armed: true,
            threshold_percent: 25,
        }),
        waiting_for_recharge: true,
        ..battery.clone()
    });
    assert!(find_text(
        view.view(),
            "Armed · waits for recharge above 15%. Requests sleep once below 25% on battery. Choose 17% or higher to sleep earlier. Edit while Off."
    ).is_some());
    view.set_battery_status(battery); // Fixture restores Off.
    assert!(find_control(&view, "setup-battery-armed").is_some());
    assert!(find_text(view.view(), critical_copy).is_some());
    click(&view, "setup-closed-lid");
    assert!(!matches!(
        actions.borrow().last(),
        Some(SetupAction::StartClosedLid)
    ));
    click(&view, "setup-confirm-closed-lid");
    assert!(matches!(
        actions.borrow().last(),
        Some(SetupAction::StartClosedLid)
    ));
    println!(
        "Synthetic AppKit power controls: 15% protection, 17% early threshold, recharge deferral, invalid drafts, owner confirmation, and closed-lid confirmation passed"
    );

    click(&view, "setup-pet");
    capture(&board, "setup-wide-pet", output.as_deref());
    for width in [830.0, 320.0] {
        window.setContentSize(NSSize::new(width, 390.0));
        for id in [
            "setup-pet-eyes",
            "setup-pet-head",
            "setup-pet-body",
            "setup-pet-top",
        ] {
            assert_eq!(control(&view, id).bounds().size.width, 166.0);
        }
    }
    let before_scroll = capture(&board, "setup-narrow-pet", output.as_deref());
    let scroll = find_scroll(view.view()).unwrap();
    let doc = scroll.documentView().unwrap();
    let clip = scroll.contentView();
    let end = doc.bounds().size.height - clip.bounds().size.height;
    assert!(end > 0.0);
    clip.scrollToPoint(NSPoint::new(0.0, end));
    scroll.reflectScrolledClipView(&clip);
    let after_scroll = capture(&board, "setup-narrow-pet-end", output.as_deref());
    assert!(cue_pixels(&before_scroll, 0.5) > 3);
    assert_eq!(cue_pixels(&after_scroll, 0.5), 0);
    assert!(fully_visible(&control(&view, "setup-motion-error")));
    println!(
        "AppKit visual assertions: wide selection contrasts, native checkbox role retained, Pet popups align at 320 and 830pt, bottom cue clears at the end"
    );

    view.select_section(SetupSection::Permissions);
    click(&view, "setup-camera-settings");
    assert!(matches!(
        actions.borrow().last(),
        Some(SetupAction::OpenPermissionSettings(Permission::Camera))
    ));
    window.setContentSize(NSSize::new(830.0, 430.0));
    capture(&board, "setup-wide-permissions", output.as_deref());

    view.set_status(SetupStatus::default());
    window.setContentSize(NSSize::new(1040.0, 416.0));
    let camera_btn = find_button(view.view(), "setup-camera-settings").unwrap();
    assert!(!camera_btn.isEnabled());
    let action_count = actions.borrow().len();
    // SAFETY: This is the installed AppKit accessibility action on the synthetic disabled button.
    let pressed: bool = unsafe { msg_send![&*camera_btn, accessibilityPerformPress] };
    assert!(!pressed);
    assert_eq!(actions.borrow().len(), action_count);
    let _ = find_text(
        view.view(),
        "Unavailable. Movement uses the camera only after you choose a specific exercise.",
    )
    .unwrap();
    capture(&board, "setup-1040-permissions", output.as_deref());
    println!(
        "Permissions section rendered with icons; disabled permission control rejected AX press"
    );
    window.setContentView(None);
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("AppKit Setup smoke requires macOS");
}
