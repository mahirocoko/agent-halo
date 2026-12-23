#[cfg(target_os = "macos")]
fn main() {
    use std::{
        cell::RefCell,
        fs, ptr,
        rc::Rc,
        time::{Duration, Instant},
    };

    use halo_pet::{
        Activity, BodyState, BreakPhase, Companion, Exercise, Intent, Loadout, Motion, MotionMap,
        MovementChange, MovementOutcome, PetIdentity, PetSize, PetView, PetViewEvent, Presence,
        Purpose, SessionStatus, Settings, SpriteFrame, SpriteRenderer, SpriteSurface, Summon,
        Surface,
    };
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{
        NSApplication, NSBitmapImageFileType, NSBitmapImageRep, NSButton, NSDeviceRGBColorSpace,
        NSGraphicsContext,
    };
    use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize};

    let main = MainThreadMarker::new().unwrap();
    let _app = NSApplication::sharedApplication(main);
    let renderer = SpriteRenderer::new(main).expect("all embedded assets decode");

    let new_bitmap = |width, height| {
        // SAFETY: A null planes pointer tells AppKit to allocate and own the buffer.
        unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(), ptr::null_mut(), width, height, 8, 4, true, false,
                NSDeviceRGBColorSpace, 0, 0,
            )
        }.unwrap()
    };
    let bitmap = new_bitmap(280, 110);
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap).unwrap();
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));

    let rect = |x, y, side| NSRect::new(NSPoint::new(x, y), NSSize::new(side, side));
    let sample = |identity| {
        SpriteFrame::sample(
            identity,
            Loadout::default(),
            SpriteSurface::Completion(PetSize::Large),
            Presence {
                status: SessionStatus::Done,
                activity: Activity::Done,
                replay_id: 1,
            },
            MotionMap::default(),
            Duration::ZERO,
            true,
        )
    };
    renderer.draw(
        &sample(PetIdentity::HaloBot),
        rect(10.0, 10.0, 78.0),
        Some(rect(95.0, 75.0, 20.0)),
    );
    renderer.draw(
        &sample(PetIdentity::Haloform),
        rect(145.0, 10.0, 78.0),
        Some(rect(230.0, 75.0, 20.0)),
    );
    NSGraphicsContext::restoreGraphicsState_class();

    let occupied = |left, right, top, bottom| {
        (top..bottom)
            .flat_map(|y| (left..right).map(move |x| (x, y)))
            .filter(|&(x, y)| bitmap.colorAtX_y(x, y).unwrap().alphaComponent() > 0.0)
            .count()
    };
    let lower_y = 110 - 10;
    let bot = occupied(10, 88, lower_y - 78, lower_y);
    let haloform = occupied(145, 223, lower_y - 78, lower_y);
    let check = occupied(95, 115, 15, 35);
    let clear = occupied(0, 10, 0, 110);
    assert!(bot > 500 && haloform > 500 && check > 50 && clear == 0);
    println!(
        "AppKit offscreen draw: Halo Bot {bot} nontransparent pixels, Haloform {haloform}, Done Signal V4 {check}, clear gutter {clear}"
    );

    let eyes_bitmap = new_bitmap(160, 80);
    let eyes_context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&eyes_bitmap).unwrap();
    let mut map = MotionMap::default();
    map.set(BodyState::Idle, Motion::Done);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&eyes_context));
    for (x, ms) in [(0.0, 0), (80.0, 432)] {
        let frame = SpriteFrame::sample(
            PetIdentity::HaloBot,
            Loadout::parse("1051").unwrap(), // Cheeky Terminal, a 25-DPI 16-frame sheet.
            SpriteSurface::Completion(PetSize::Large),
            Presence::default(),
            map,
            Duration::from_millis(ms),
            false,
        );
        renderer.draw(&frame, rect(x, 2.0, 78.0), None);
    }
    NSGraphicsContext::restoreGraphicsState_class();
    let rgba = |x, y| {
        let color = eyes_bitmap.colorAtX_y(x, y).unwrap();
        (
            color.redComponent(),
            color.greenComponent(),
            color.blueComponent(),
            color.alphaComponent(),
        )
    };
    let changed = (0..78)
        .flat_map(|y| (0..78).map(move |x| (x, y)))
        .filter(|&(x, y)| rgba(x, y) != rgba(x + 80, y))
        .count();
    assert!(
        changed > 10,
        "the animated eyes must draw a distinct source cell"
    );
    println!("AppKit animated eye sheet: {changed} pixels changed while the body pose held");

    let events = Rc::new(RefCell::new(Vec::new()));
    let capture = Rc::clone(&events);
    let view = PetView::new(main, move |event| capture.borrow_mut().push(event)).unwrap();
    let now = Instant::now();
    let mut companion = Companion::new(Settings {
        identity: PetIdentity::Haloform,
        offer_movement_after_focus: true,
        reduce_motion: true,
        ..Settings::default()
    });
    companion
        .show(
            Summon::new(
                "synthetic-focus",
                Purpose::FocusCompletion {
                    next: BreakPhase::Long,
                },
            ),
            Presence::default(),
            now,
        )
        .unwrap();
    let click = |title: &str| {
        let children = view.subviews();
        let button = (0..children.count())
            .filter_map(|index| children.objectAtIndex(index).downcast::<NSButton>().ok())
            .find(|button| button.title().to_string() == title)
            .unwrap_or_else(|| panic!("missing actual AppKit button {title:?}"));
        // SAFETY: No sender is needed for the control's target-action event.
        unsafe { button.performClick(None) };
        let events = std::mem::take(&mut *events.borrow_mut());
        match events.as_slice() {
            [PetViewEvent::Intent(request)] => *request,
            _ => panic!("expected one typed intent, received {events:?}"),
        }
    };

    view.present(companion.snapshot(now).as_ref());
    assert_eq!(view.intrinsicContentSize(), NSSize::new(116.0, 88.0));
    let open = click("");
    assert_eq!(open.intent, Intent::ToggleControls);
    companion.dispatch(open).unwrap();
    let controls = companion.snapshot(now).unwrap();
    view.present(Some(&controls));
    view.setFrameSize(view.intrinsicContentSize());
    assert_eq!(view.frame().size, NSSize::new(260.0, 230.0));
    assert_eq!(view.subviews().count(), 6);

    let view_bitmap = new_bitmap(260, 230);
    let view_context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&view_bitmap).unwrap();
    view.displayRectIgnoringOpacity_inContext(view.bounds(), &view_context);
    assert!(view_bitmap.colorAtX_y(130, 116).unwrap().alphaComponent() > 0.0);
    assert_eq!(view_bitmap.colorAtX_y(0, 0).unwrap().alphaComponent(), 0.0);

    assert_eq!(companion.dispatch(click("Choose\nmove")), Ok(None));
    assert!(companion.take_action().is_none());
    let picker = companion.snapshot(now).unwrap();
    assert_eq!(picker.surface, Surface::ExercisePicker);
    view.present(Some(&picker));
    let Some(MovementChange::Start(attempt)) =
        companion.dispatch(click("10 Overhead\nReaches")).unwrap()
    else {
        panic!("exact exercise must produce a capture handoff");
    };
    assert_eq!(attempt.exercise, Exercise::OverheadReach);
    view.present(companion.snapshot(now).as_ref());
    assert!(view.isHidden());
    assert_eq!(
        companion.finish_movement(attempt, MovementOutcome::Cancelled, now),
        Ok(MovementChange::Stop(attempt))
    );
    view.present(companion.snapshot(now).as_ref());
    assert!(!view.isHidden());
    assert_eq!(companion.dispatch(click("Back")), Ok(None));
    assert!(companion.take_action().is_none());
    view.present(companion.snapshot(now).as_ref());
    companion.dispatch(click("Choose\nmove")).unwrap();
    view.present(companion.snapshot(now).as_ref());
    let Some(MovementChange::Start(attempt)) = companion.dispatch(click("10\nSquats")).unwrap()
    else {
        panic!("the retry must have a fresh attempt");
    };
    view.present(companion.snapshot(now).as_ref());
    assert!(view.isHidden());
    let start_break = click_camera_failure_start_break(main, attempt.summon);
    assert_eq!(
        companion.dispatch(start_break),
        Ok(Some(MovementChange::Stop(attempt)))
    );
    assert_eq!(
        companion.dispatch(start_break),
        Err(halo_pet::CompanionError::StaleSummon)
    );
    assert_eq!(
        companion.finish_movement(attempt, MovementOutcome::Failed, now),
        Err(halo_pet::CompanionError::StaleAttempt),
    );
    assert_eq!(
        companion.take_action().unwrap().action,
        halo_pet::Action::StartBreak(BreakPhase::Long)
    );
    assert!(companion.take_action().is_none());
    view.present(companion.snapshot(now).as_ref());
    assert!(view.isHidden());
    println!(
        "AppKit view: 116×88 collapsed, 260×230 controls, chooser stayed camera-free, exact Reach routed one attempt, cancel restored the chooser"
    );
    println!(
        "AppKit synthetic camera-failure Start break: stopped the active Squat attempt, queued the prepared Long break once, rejected duplicate click and stale failure callback"
    );

    for (path, bitmap) in std::env::args_os().skip(1).zip([bitmap, view_bitmap]) {
        // SAFETY: The empty dictionary supplies no format-specific options.
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .unwrap();
        fs::write(path, png.to_vec()).unwrap();
    }
}

/// A synthetic shell control on the camera-failure surface. The real movement
/// view belongs to halo-companion and emits the same intent for its active attempt.
#[cfg(target_os = "macos")]
fn click_camera_failure_start_break(
    mtm: objc2::MainThreadMarker,
    summon: halo_pet::SummonToken,
) -> halo_pet::IntentRequest {
    use std::cell::Cell;

    use halo_pet::{Intent, IntentRequest};
    use objc2::rc::Retained;
    use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::NSButton;
    use objc2_foundation::{NSObject, NSString};

    struct BreakTargetState {
        summon: halo_pet::SummonToken,
        request: Cell<Option<IntentRequest>>,
    }

    define_class!(
        // SAFETY: AppKit sends this target action on the main thread.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "AgentHaloPetSmokeBreakTarget"]
        #[ivars = BreakTargetState]
        struct BreakTarget;

        impl BreakTarget {
            #[unsafe(method(activateBreak:))]
            fn activate_break(&self, _: &NSButton) {
                let state = self.ivars();
                assert!(state.request.get().is_none());
                state.request.set(Some(IntentRequest {
                    summon: state.summon,
                    intent: Intent::StartBreak,
                }));
            }
        }
    );

    let state = BreakTargetState {
        summon,
        request: Cell::new(None),
    };
    // SAFETY: NSObject initializes the allocated main-thread target.
    let target: Retained<BreakTarget> =
        unsafe { msg_send![super(BreakTarget::alloc(mtm).set_ivars(state)), init] };
    // SAFETY: The retained target implements this selector for NSButton senders.
    let button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("Start break"),
            Some(&target),
            Some(sel!(activateBreak:)),
            mtm,
        )
    };
    // SAFETY: The button invokes its registered action with itself as the sender.
    unsafe { button.performClick(None) };
    target
        .ivars()
        .request
        .take()
        .expect("Start break dispatched one intent")
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("AppKit smoke requires macOS");
}
