use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use halo_movement::CameraStatus;
use halo_pet::{
    AssetError, Exercise, Intent, IntentRequest, MovementAttempt, PetView, PetViewEvent, Purpose,
    Snapshot, SummonToken, Surface,
};
use objc2::rc::Retained;
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSBackingStoreType, NSBezierPath, NSButton, NSColor, NSControl, NSEvent, NSEventModifierFlags,
    NSEventType, NSFont, NSPanel, NSResponder, NSScreen, NSStatusWindowLevel, NSTextField, NSView,
    NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{
    NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, ns_string,
};
use objc2_quartz_core::{CALayer, CATransaction};

use crate::camera::{Camera, CameraFrame};
use crate::storage::Position;

const INSET: f64 = 20.0;
const MARGIN: f64 = 12.0;
const VIDEO: NSRect = rect(20.0, 44.0, 440.0, 330.0);

#[derive(Clone, Debug, PartialEq)]
pub struct CompanionDisplay {
    pub id: String,
    pub fingerprint: String,
    pub visible_frame: NSRect,
}

impl CompanionDisplay {
    pub(crate) fn resolve(mtm: MainThreadMarker, saved: Option<&Position>) -> Option<Self> {
        let displays: Vec<_> = NSScreen::screens(mtm)
            .iter()
            .filter_map(|screen| {
                let number = screen
                    .deviceDescription()
                    .objectForKey(ns_string!("NSScreenNumber"))?;
                let id = number.downcast::<NSNumber>().ok()?.unsignedIntValue();
                let frame = screen.frame();
                let scale = screen.backingScaleFactor();
                let name = screen.localizedName();
                Some(Self {
                    id: format!("macos:{id}"),
                    fingerprint: format!(
                        "{name}|{:.0}x{:.0}|{scale:.3}",
                        frame.size.width * scale,
                        frame.size.height * scale
                    ),
                    visible_frame: screen.visibleFrame(),
                })
            })
            .collect();
        saved
            .and_then(|saved| {
                displays
                    .iter()
                    .find(|display| display.id == saved.display_id)
                    .or_else(|| {
                        displays
                            .iter()
                            .find(|display| display.fingerprint == saved.display_fingerprint)
                    })
            })
            .or_else(|| displays.first())
            .cloned()
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum PanelEvent {
    Intent(IntentRequest),
    Movement(MovementAttempt, MovementCommand),
    Dragged(SummonToken),
    Nudge(SummonToken, NSPoint),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum MovementCommand {
    Return,
    Retry,
    StartBreak,
}

pub(crate) type EventQueue = Rc<RefCell<VecDeque<PanelEvent>>>;

struct Input {
    queue: EventQueue,
    token: Cell<Option<SummonToken>>,
    surface: Cell<Surface>,
    allows_key: Cell<bool>,
    dragging: Cell<bool>,
}

impl Input {
    fn post(&self, event: PanelEvent) {
        self.queue.borrow_mut().push_back(event);
    }

    fn drag(&self, window: &NSWindow, event: &NSEvent, token: SummonToken) {
        if self.token.get() != Some(token) || self.dragging.replace(true) {
            return;
        }
        window.performWindowDragWithEvent(event);
        self.dragging.set(false);
        self.post(PanelEvent::Dragged(token));
    }
}

define_class!(
    // SAFETY: AppKit creates the panel and dispatches events on the main thread.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloNativeCompanionPanel"]
    #[ivars = Rc<Input>]
    struct Window;

    impl Window {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool { self.ivars().allows_key.get() }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool { false }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if let Some(token) = self.ivars().token.get() {
                if event.r#type() == NSEventType::KeyDown && self.isKeyWindow()
                    && self.handle_key(token, event)
                {
                    return;
                }
                if event.r#type() == NSEventType::LeftMouseDown
                    && matches!(self.ivars().surface.get(), Surface::Movement(_))
                    && let Some(root) = self.contentView()
                    && let Some(hit) = root.hitTest(event.locationInWindow())
                    && !hit.isKindOfClass(NSButton::class())
                {
                    self.ivars().drag(self, event, token);
                    return;
                }
            }
            // SAFETY: Dispatch this unchanged AppKit event through NSPanel.
            unsafe { msg_send![super(self), sendEvent: event] }
        }
    }
);

impl Window {
    fn handle_key(&self, token: SummonToken, event: &NSEvent) -> bool {
        let flags = event.modifierFlags();
        if flags.intersects(
            NSEventModifierFlags::Command
                | NSEventModifierFlags::Control
                | NSEventModifierFlags::Option,
        ) {
            return false;
        }
        let backward = flags.contains(NSEventModifierFlags::Shift);
        let step = if backward { 48.0 } else { 16.0 };
        let command = match event.keyCode() {
            53 => match self.ivars().surface.get() {
                Surface::Movement(attempt) => {
                    PanelEvent::Movement(attempt, MovementCommand::Return)
                }
                Surface::Collapsed => return true,
                _ => PanelEvent::Intent(IntentRequest {
                    summon: token,
                    intent: Intent::Back,
                }),
            },
            48 => {
                if backward {
                    self.selectPreviousKeyView(None);
                } else {
                    self.selectNextKeyView(None);
                }
                return true;
            }
            123 => PanelEvent::Nudge(token, NSPoint::new(-step, 0.0)),
            124 => PanelEvent::Nudge(token, NSPoint::new(step, 0.0)),
            125 => PanelEvent::Nudge(token, NSPoint::new(0.0, -step)),
            126 => PanelEvent::Nudge(token, NSPoint::new(0.0, step)),
            _ => return false,
        };
        self.ivars().post(command);
        true
    }
}

pub(crate) struct Panel {
    window: Retained<Window>,
    input: Rc<Input>,
    root: Retained<NSView>,
    pet: Retained<PetView>,
    movement: MovementView,
    layout: Option<(Surface, CompanionDisplay)>,
}

impl Panel {
    pub fn new(mtm: MainThreadMarker, queue: EventQueue) -> Result<Self, AssetError> {
        let input = Rc::new(Input {
            queue,
            token: Cell::new(None),
            surface: Cell::new(Surface::Collapsed),
            allows_key: Cell::new(false),
            dragging: Cell::new(false),
        });
        let pet_input = input.clone();
        let pet = PetView::new(mtm, move |event| match event {
            PetViewEvent::Intent(request) => pet_input.post(PanelEvent::Intent(request)),
            PetViewEvent::BeginDrag { summon, mouse_down } => {
                if let Some(window) = mouse_down.window(mtm) {
                    pet_input.drag(&window, &mouse_down, summon);
                }
            }
        })?;
        let movement = MovementView::new(mtm, input.clone());
        let root = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, 116.0, 88.0));
        root.addSubview(&pet);
        root.addSubview(&movement.root);
        let this = Window::alloc(mtm).set_ivars(input.clone());
        // SAFETY: Initialize the retained panel with its permanent nonactivating style.
        let window: Retained<Window> = unsafe {
            msg_send![super(this), initWithContentRect: root.frame(),
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered, defer: false]
        };
        // SAFETY: Rust retains the panel until after close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setFloatingPanel(true);
        window.setHidesOnDeactivate(false);
        window.setBecomesKeyOnlyIfNeeded(true);
        window.setMovable(true);
        window.setMovableByWindowBackground(false);
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        window.setExcludedFromWindowsMenu(true);
        window.setLevel(NSStatusWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        window.setIgnoresMouseEvents(true);
        window.setContentView(Some(&root));
        Ok(Self {
            window,
            input,
            root,
            pet,
            movement,
            layout: None,
        })
    }

    pub fn present(
        &mut self,
        snapshot: &Snapshot,
        display: &CompanionDisplay,
        position: Option<&Position>,
        camera: &dyn Camera,
    ) -> bool {
        self.input.token.set(Some(snapshot.token));
        self.input.surface.set(snapshot.surface);
        if !self.input.dragging.get()
            && self
                .layout
                .as_ref()
                .is_none_or(|(surface, target)| *surface != snapshot.surface || target != display)
        {
            let logical = logical_size(snapshot.surface);
            let frame = positioned_frame(display.visible_frame, snapshot.surface, position);
            self.window.setFrame_display(frame, false);
            self.root
                .setBounds(rect(0.0, 0.0, logical.width, logical.height));
            self.pet.setFrame(self.root.bounds());
            self.layout = Some((snapshot.surface, display.clone()));
        }
        self.pet.present(Some(snapshot));
        if let Surface::Movement(attempt) = snapshot.surface {
            self.movement
                .present(attempt.exercise, snapshot.summon.purpose, camera);
            self.movement.root.setHidden(false);
        } else {
            self.movement.hide();
        }
        self.window.setIgnoresMouseEvents(false);
        if !self.window.isVisible() {
            self.window.orderFrontRegardless();
        }
        self.window.isVisible()
    }

    pub fn focus_controls(&self, surface: Surface) {
        self.input.allows_key.set(true);
        self.window.makeKeyWindow();
        self.window.recalculateKeyViewLoop();
        if matches!(surface, Surface::Movement(_)) {
            let _ = self.window.makeFirstResponder(Some(&self.movement.cancel));
        } else if surface == Surface::Collapsed {
            self.pet.focus_companion();
        } else {
            self.pet.focus_primary();
        }
    }

    pub fn end_navigation(&self) {
        self.input.allows_key.set(false);
        if self.window.isKeyWindow() {
            self.window.resignKeyWindow();
        }
    }

    pub fn invalidate_layout(&mut self) {
        self.layout = None;
    }

    pub fn is_visible(&self) -> bool {
        self.window.isVisible()
    }

    pub fn hide(&mut self) {
        self.input.token.set(None);
        self.end_navigation();
        self.window.setIgnoresMouseEvents(true);
        self.window.orderOut(None);
        self.pet.present(None);
        self.movement.hide();
        self.layout = None;
    }

    pub fn close(mut self) {
        self.hide();
        self.window.close();
    }

    pub fn capture_position(&self, delta: NSPoint) -> Option<Position> {
        let (surface, display) = self.layout.as_ref()?;
        let visible = display.visible_frame;
        let frame = self.window.frame();
        let moved = clamp_frame(
            NSRect::new(
                NSPoint::new(frame.origin.x + delta.x, frame.origin.y + delta.y),
                frame.size,
            ),
            visible,
        );
        self.window.setFrame_display(moved, true);
        let anchor = anchor_offset(*surface, moved.size);
        let body = logical_size(Surface::Collapsed);
        Some(Position::new(
            display.id.clone(),
            display.fingerprint.clone(),
            ratio(
                moved.origin.x + anchor.x - body.width / 2.0,
                visible.origin.x,
                visible.size.width - body.width,
            ),
            ratio(
                moved.origin.y + anchor.y - body.height / 2.0,
                visible.origin.y,
                visible.size.height - body.height,
            ),
        ))
    }

    #[cfg(feature = "smoke")]
    pub fn smoke_window(&self) -> &NSWindow {
        &self.window
    }
}

fn logical_size(surface: Surface) -> NSSize {
    let (width, height) = surface.size();
    NSSize::new(width.into(), height.into())
}

fn anchor_offset(surface: Surface, size: NSSize) -> NSPoint {
    let logical = logical_size(surface);
    let x = logical.width / 2.0;
    let y = if matches!(surface, Surface::Controls | Surface::ExercisePicker) {
        114.0
    } else {
        logical.height / 2.0
    };
    NSPoint::new(
        x * size.width / logical.width,
        y * size.height / logical.height,
    )
}

fn positioned_frame(visible: NSRect, surface: Surface, position: Option<&Position>) -> NSRect {
    let body = logical_size(Surface::Collapsed);
    let free_x = (visible.size.width - body.width).max(0.0);
    let free_y = (visible.size.height - body.height).max(0.0);
    let x = position.map_or((free_x - INSET).max(0.0), |position| {
        free_x * position.x_ratio
    });
    let y = position.map_or(INSET.min(free_y), |position| free_y * position.y_ratio);
    let logical = logical_size(surface);
    let scale = (visible.size.width / logical.width)
        .min(visible.size.height / logical.height)
        .clamp(0.0, 1.0);
    let size = NSSize::new(logical.width * scale, logical.height * scale);
    let anchor = anchor_offset(surface, size);
    let frame = NSRect::new(
        NSPoint::new(
            visible.origin.x + x + body.width / 2.0 - anchor.x,
            visible.origin.y + y + body.height / 2.0 - anchor.y,
        ),
        size,
    );
    clamp_frame(frame, visible)
}

fn clamp_frame(frame: NSRect, visible: NSRect) -> NSRect {
    let clamp = |origin: f64, lower: f64, free: f64| {
        let margin = MARGIN.min(free.max(0.0) / 2.0);
        origin.clamp(lower + margin, lower + free.max(0.0) - margin)
    };
    NSRect::new(
        NSPoint::new(
            clamp(
                frame.origin.x,
                visible.origin.x,
                visible.size.width - frame.size.width,
            ),
            clamp(
                frame.origin.y,
                visible.origin.y,
                visible.size.height - frame.size.height,
            ),
        ),
        frame.size,
    )
}

fn ratio(anchor: f64, start: f64, free: f64) -> f64 {
    ((anchor - start) / free.max(1.0)).clamp(0.0, 1.0)
}

const fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

struct MovementView {
    root: Retained<MovementRoot>,
    video: Retained<NSView>,
    guides: Retained<Guides>,
    title: Retained<NSTextField>,
    count: Retained<NSTextField>,
    status: Retained<NSTextField>,
    cancel: Retained<MovementButton>,
    retry: Retained<MovementButton>,
    start_break: Retained<MovementButton>,
    preview: RefCell<Option<Retained<CALayer>>>,
}

define_class!(
    // SAFETY: Only AppKit main-thread drawing accesses this background.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloNativeMovementRoot"]
    struct MovementRoot;

    impl MovementRoot {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            NSColor::colorWithWhite_alpha(0.09, 0.98).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.bounds(), 18.0, 18.0).fill();
            NSColor::blackColor().setFill();
            NSBezierPath::fillRect(VIDEO);
        }
    }
);

impl MovementView {
    fn new(mtm: MainThreadMarker, input: Rc<Input>) -> Self {
        // SAFETY: Standard NSView initialization for the main-thread subclass.
        let root: Retained<MovementRoot> = unsafe {
            msg_send![super(MovementRoot::alloc(mtm).set_ivars(())), initWithFrame: rect(0.0, 0.0, 600.0, 420.0)]
        };
        root.setHidden(true);
        let video = NSView::initWithFrame(NSView::alloc(mtm), VIDEO);
        video.setWantsLayer(true);
        if let Some(layer) = video.layer() {
            layer.setMasksToBounds(true);
        }
        let guides = Guides::new(mtm);
        let title = label(mtm, &root, rect(20.0, 386.0, 470.0, 22.0), 16.0);
        let count = label(mtm, &root, rect(476.0, 340.0, 108.0, 29.0), 20.0);
        let status = label(mtm, &root, rect(20.0, 14.0, 564.0, 20.0), 13.0);
        let cancel = MovementButton::new(mtm, input.clone(), "Cancel", MovementCommand::Return);
        cancel.setFrame(rect(410.0, 382.0, 112.0, 30.0));
        let close = MovementButton::new(mtm, input.clone(), "Close", MovementCommand::Return);
        close.setFrame(rect(517.0, 382.0, 67.0, 30.0));
        let retry = MovementButton::new(mtm, input.clone(), "Try again", MovementCommand::Retry);
        retry.setFrame(rect(320.0, 382.0, 95.0, 30.0));
        let start_break =
            MovementButton::new(mtm, input, "Start break", MovementCommand::StartBreak);
        start_break.setFrame(rect(410.0, 382.0, 112.0, 30.0));
        root.addSubview(&video);
        root.addSubview(&guides);
        for button in [&cancel, &close, &retry, &start_break] {
            root.addSubview(button);
        }
        Self {
            root,
            video,
            guides,
            title,
            count,
            status,
            cancel,
            retry,
            start_break,
            preview: RefCell::new(None),
        }
    }

    fn present(&self, exercise: Exercise, purpose: Purpose, camera: &dyn Camera) {
        let preview = camera.preview_layer();
        let mut attached = self.preview.borrow_mut();
        if attached.as_deref().map(std::ptr::from_ref) != preview.map(std::ptr::from_ref) {
            if let Some(old) = attached.take() {
                old.removeFromSuperlayer();
            }
            if let (Some(preview), Some(host)) = (preview, self.video.layer()) {
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                preview.setFrame(self.video.bounds());
                host.addSublayer(preview);
                CATransaction::commit();
                *attached = Some(preview.retain());
            }
        }
        let frame = camera.frame();
        let failed = frame.is_some_and(|frame| matches!(frame.status, CameraStatus::Failed(_)));
        let offer_break = failed && matches!(purpose, Purpose::FocusCompletion { .. });
        self.retry.setHidden(!failed);
        self.start_break.setHidden(!offer_break);
        self.cancel.setHidden(offer_break);
        let cancel_title = if failed { "Back to Pet" } else { "Cancel" };
        let cancel_title = NSString::from_str(cancel_title);
        if self.cancel.title() != cancel_title {
            self.cancel.setTitle(&cancel_title);
        }
        set_label(&self.title, exercise.label());
        let repetitions = frame.map_or(0, |frame| frame.tracking.rep_count);
        set_label(
            &self.count,
            &format!("{repetitions} / {}", Exercise::REPETITIONS),
        );
        set_label(&self.status, &status_text(frame));
        let video = camera.preview_rect();
        self.guides.present(frame, video);
    }

    fn hide(&self) {
        self.root.setHidden(true);
        if let Some(layer) = self.preview.borrow_mut().take() {
            layer.removeFromSuperlayer();
        }
        self.guides.present(None, None);
    }
}

fn label(mtm: MainThreadMarker, root: &NSView, frame: NSRect, size: f64) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(ns_string!(""), mtm);
    label.setFrame(frame);
    label.setFont(Some(&NSFont::systemFontOfSize(size)));
    label.setTextColor(Some(&NSColor::whiteColor()));
    root.addSubview(&label);
    label
}

fn set_label(label: &NSTextField, value: &str) {
    let text = NSString::from_str(value);
    if label.stringValue() != text {
        label.setStringValue(&text);
    }
}

fn status_text(frame: Option<CameraFrame>) -> String {
    let Some(frame) = frame else {
        return "Starting camera…".into();
    };
    match frame.status {
        CameraStatus::RequestingPermission => "Waiting for camera permission…".into(),
        CameraStatus::Starting => "Starting camera…".into(),
        CameraStatus::Tracking => frame.tracking.guidance.into(),
        CameraStatus::Completed => "Movement complete".into(),
        CameraStatus::Failed(error) => error.to_string(),
    }
}

struct MovementButtonState {
    input: Rc<Input>,
    command: MovementCommand,
    mouse_attempt: Cell<Option<MovementAttempt>>,
}

define_class!(
    // SAFETY: Movement controls run on the main thread and only post events.
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloNativeMovementButton"]
    #[ivars = MovementButtonState]
    struct MovementButton;

    impl MovementButton {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool { true }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let state = self.ivars();
            let Surface::Movement(attempt) = state.input.surface.get() else { return };
            state.mouse_attempt.set(Some(attempt));
            // SAFETY: Standard AppKit tracking invokes our target action before returning.
            unsafe { let _: () = msg_send![super(self), mouseDown: event]; }
            state.mouse_attempt.set(None);
        }

        #[unsafe(method(invokeMovementAction:))]
        fn invoke(&self, _: &NSButton) {
            let state = self.ivars();
            let attempt = state.mouse_attempt.get().or_else(|| match state.input.surface.get() {
                Surface::Movement(attempt) => Some(attempt),
                _ => None,
            });
            if let Some(attempt) = attempt {
                state.input.post(PanelEvent::Movement(attempt, state.command));
            }
        }
    }
);

impl MovementButton {
    fn new(
        mtm: MainThreadMarker,
        input: Rc<Input>,
        title: &str,
        command: MovementCommand,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MovementButtonState {
            input,
            command,
            mouse_attempt: Cell::new(None),
        });
        // SAFETY: Standard NSButton initializer for the main-thread subclass.
        let button: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        button.setTitle(&NSString::from_str(title));
        // SAFETY: Target is this retained control and implements the exact selector.
        unsafe {
            button.setTarget(Some(&button));
            button.setAction(Some(sel!(invokeMovementAction:)));
        }
        button
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct GuideData {
    image: Option<NSRect>,
    tracking: Option<f64>,
    target: Option<f64>,
    progress: f64,
}

#[derive(Default)]
struct GuideState {
    data: Cell<GuideData>,
}

define_class!(
    // SAFETY: Guide state and drawing only run on the AppKit main thread.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloNativeMovementGuides"]
    #[ivars = GuideState]
    struct Guides;

    impl Guides {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _: NSPoint) -> *mut NSView { std::ptr::null_mut() }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            let data = self.ivars().data.get();
            let green = NSColor::colorWithRed_green_blue_alpha(0.45, 0.85, 0.56, 1.0);
            NSColor::colorWithWhite_alpha(0.25, 1.0).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(487.0, 70.0, 12.0, 245.0), 5.0, 5.0).fill();
            if data.progress > 0.0 {
                green.setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    rect(487.0, 70.0, 12.0, 245.0 * data.progress), 5.0, 5.0,
                ).fill();
            }
            let Some(image) = data.image else { return };
            draw_line(image, data.target, &green);
            draw_line(image, data.tracking, &NSColor::whiteColor());
        }
    }
);

impl Guides {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: Standard designated NSView initializer.
        unsafe {
            msg_send![super(Self::alloc(mtm).set_ivars(GuideState::default())),
                initWithFrame: rect(0.0, 0.0, 600.0, 420.0)]
        }
    }

    fn present(&self, frame: Option<CameraFrame>, image: Option<NSRect>) {
        let data = frame.map_or_else(GuideData::default, |frame| GuideData {
            image,
            tracking: frame.tracking.tracking_line_y,
            target: frame.tracking.target_line_y,
            progress: frame.tracking.progress.clamp(0.0, 1.0),
        });
        if self.ivars().data.replace(data) != data {
            self.setNeedsDisplay(true);
        }
    }
}

fn draw_line(image: NSRect, fractional_y: Option<f64>, color: &NSColor) {
    let Some(fractional_y) = fractional_y else {
        return;
    };
    // AVFoundation returns the source rectangle with a top-origin Y coordinate.
    let y =
        VIDEO.origin.y + VIDEO.size.height - (image.origin.y + image.size.height * fractional_y);
    let left = VIDEO.origin.x + image.origin.x.max(0.0);
    let right = VIDEO.origin.x + (image.origin.x + image.size.width).min(VIDEO.size.width);
    if right > left && (VIDEO.origin.y..=VIDEO.origin.y + VIDEO.size.height).contains(&y) {
        color.setStroke();
        let line = NSBezierPath::bezierPath();
        line.setLineWidth(2.0);
        line.moveToPoint(NSPoint::new(left, y));
        line.lineToPoint(NSPoint::new(right, y));
        line.stroke();
    }
}
