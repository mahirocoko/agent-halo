use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSButton, NSColor, NSControl, NSEvent, NSFont, NSResponder,
    NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString};

use crate::{
    AssetError, BreakPhase, Exercise, Intent, IntentRequest, Purpose, Snapshot, SpriteRenderer,
    SummonToken, Surface,
};

/// Delivered on the AppKit main thread. The shell owns dispatch and drag handling.
#[derive(Debug)]
pub enum PetViewEvent {
    Intent(IntentRequest),
    BeginDrag {
        summon: SummonToken,
        mouse_down: Retained<NSEvent>,
    },
}

type Callback = Rc<dyn Fn(PetViewEvent)>;

#[doc(hidden)]
pub struct ViewState {
    renderer: SpriteRenderer,
    callback: Callback,
    snapshot: RefCell<Option<Snapshot>>,
    widgets: RefCell<Widgets>,
}

#[derive(Default)]
struct Widgets {
    companion: Option<Retained<PetButton>>,
    actions: Vec<Retained<PetButton>>,
    context: Option<Retained<NSTextField>>,
}

define_class!(
    // SAFETY: Views and event handlers are confined to the main thread.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloPetView"]
    #[ivars = ViewState]
    pub struct PetView;

    impl PetView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(intrinsicContentSize))]
        fn intrinsic_content_size(&self) -> NSSize {
            let surface = self.ivars().snapshot.borrow().as_ref().map_or(Surface::Collapsed, |snapshot| snapshot.surface);
            let (width, height) = surface.size();
            NSSize::new(f64::from(width), f64::from(height))
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            self.draw_pet();
        }
    }
);

impl PetView {
    pub fn new(
        mtm: MainThreadMarker,
        on_event: impl Fn(PetViewEvent) + 'static,
    ) -> Result<Retained<Self>, AssetError> {
        let renderer = SpriteRenderer::new(mtm)?;
        let this = Self::alloc(mtm).set_ivars(ViewState {
            renderer,
            callback: Rc::new(on_event),
            snapshot: RefCell::new(None),
            widgets: RefCell::new(Widgets::default()),
        });
        let (width, height) = Surface::Collapsed.size();
        // SAFETY: Designated NSView initializer with a valid frame.
        let view: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: rect(0.0, 0.0, width.into(), height.into())]
        };
        view.setHidden(true);
        Ok(view)
    }

    /// Applies a snapshot on the shell's display tick or after owner actions.
    /// Unchanged snapshots preserve the controls, focus, and display contents.
    /// The host installs its movement view while the Pet surface is in Movement.
    pub fn present(&self, snapshot: Option<&Snapshot>) {
        let mut current = self.ivars().snapshot.borrow_mut();
        if current.as_ref() == snapshot {
            return;
        }
        let previous_layout = current.as_ref().map(layout_key);
        let next_layout = snapshot.map(layout_key);
        *current = snapshot.cloned();
        drop(current);

        if previous_layout != next_layout {
            self.rebuild_controls(snapshot);
            self.invalidateIntrinsicContentSize();
        }
        self.setNeedsDisplay(true);
    }

    /// Call only after a deliberate user action grants the panel key status.
    pub fn focus_primary(&self) -> bool {
        let widgets = self.ivars().widgets.borrow();
        let primary = widgets
            .actions
            .first()
            .or(widgets.companion.as_ref())
            .cloned();
        primary
            .and_then(|button| {
                self.window()
                    .map(|window| window.makeFirstResponder(Some(&button)))
            })
            .unwrap_or(false)
    }

    /// Returns keyboard focus to the body after deliberately closing controls.
    pub fn focus_companion(&self) -> bool {
        let button = self.ivars().widgets.borrow().companion.clone();
        button
            .and_then(|button| {
                self.window()
                    .map(|window| window.makeFirstResponder(Some(&button)))
            })
            .unwrap_or(false)
    }

    fn rebuild_controls(&self, snapshot: Option<&Snapshot>) {
        let previous = self.ivars().widgets.take();
        for button in previous.companion.iter().chain(&previous.actions) {
            button.removeFromSuperview();
        }
        if let Some(context) = previous.context {
            context.removeFromSuperview();
        }
        let Some(snapshot) =
            snapshot.filter(|snapshot| !matches!(snapshot.surface, Surface::Movement(_)))
        else {
            self.setHidden(true);
            return;
        };
        self.setHidden(false);
        let mtm = self.mtm();
        let callback = &self.ivars().callback;
        let expanded = snapshot.surface != Surface::Collapsed;
        let mut widgets = Widgets::default();
        if expanded {
            for spec in controls(snapshot) {
                let button = PetButton::new(mtm, callback, snapshot.token, spec);
                self.attach(&button);
                widgets.actions.push(button);
            }
            let copy = if snapshot.surface == Surface::ExercisePicker {
                "Pick one · camera starts next"
            } else {
                snapshot.summon.purpose.context()
            };
            let context = NSTextField::labelWithString(&NSString::from_str(copy), mtm);
            context.setAlignment(NSTextAlignment::Center);
            context.setTextColor(Some(&NSColor::whiteColor()));
            context.setFont(Some(&NSFont::systemFontOfSize(10.0)));
            context.setBackgroundColor(Some(&NSColor::blackColor()));
            context.setDrawsBackground(true);
            context.sizeToFit();
            let size = context.frame().size;
            let top = if snapshot.surface == Surface::ExercisePicker {
                6.0
            } else {
                210.0
            };
            context.setFrame(rect(
                130.0 - size.width / 2.0 - 6.0,
                top,
                size.width + 12.0,
                16.0,
            ));
            self.attach(&context);
            widgets.context = Some(context);
        }
        let label = match (snapshot.summon.purpose, expanded) {
            (_, true) => "Collapse Pet controls",
            (Purpose::FocusCompletion { .. }, false) => "Focus complete. Open break actions",
            (Purpose::BreakCompletion, false) => "Break complete. Open Focus actions",
            (Purpose::ManualCompanion { .. }, false) => "Manual companion. Open controls",
            (Purpose::SetupPreview, false) => "Pet setup preview. Open controls",
        };
        let companion = PetButton::new(
            mtm,
            callback,
            snapshot.token,
            ControlSpec {
                title: "",
                label,
                frame: body_control_rect(expanded),
                intent: Intent::ToggleControls,
            },
        );
        companion.setAccessibilityExpanded(expanded);
        self.attach(&companion);
        widgets.companion = Some(companion);
        self.ivars().widgets.replace(widgets);
    }

    fn attach(&self, child: &NSView) {
        self.addSubview(child);
    }

    fn draw_pet(&self) {
        let snapshot = self.ivars().snapshot.borrow();
        let Some(snapshot) = snapshot
            .as_ref()
            .filter(|snapshot| !matches!(snapshot.surface, Surface::Movement(_)))
        else {
            return;
        };
        let expanded = snapshot.surface != Surface::Collapsed;
        if expanded {
            let orbit = NSBezierPath::bezierPathWithOvalInRect(rect(38.0, 32.0, 184.0, 172.0));
            NSColor::colorWithWhite_alpha(1.0, 0.24).setStroke();
            orbit.setLineWidth(1.0);
            let dash = [3.0, 4.0];
            // SAFETY: This array contains two initialized dash lengths.
            unsafe { orbit.setLineDash_count_phase(dash.as_ptr(), 2, 0.0) };
            orbit.stroke();
        }
        let body_control = body_control_rect(expanded);
        let side = f64::from(snapshot.sprite.surface().points());
        let body = rect(
            body_control.origin.x + ((body_control.size.width - side) / 2.0).ceil(),
            body_control.origin.y + ((body_control.size.height - side) / 2.0).ceil(),
            side,
            side,
        );
        let signal = rect(
            body_control.origin.x + 92.0,
            body_control.origin.y + 8.0,
            20.0,
            20.0,
        );
        self.ivars()
            .renderer
            .draw(&snapshot.sprite, body, Some(signal));
    }
}

fn layout_key(snapshot: &Snapshot) -> (SummonToken, Surface, bool) {
    (
        snapshot.token,
        snapshot.surface,
        snapshot.movement_available,
    )
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn body_control_rect(expanded: bool) -> NSRect {
    let (width, height) = Surface::Collapsed.size();
    if expanded {
        rect(72.0, 72.0, width.into(), height.into())
    } else {
        rect(0.0, 0.0, width.into(), height.into())
    }
}

struct ControlSpec {
    title: &'static str,
    label: &'static str,
    frame: NSRect,
    intent: Intent,
}

impl ControlSpec {
    fn square(
        title: &'static str,
        label: &'static str,
        intent: Intent,
        x: f64,
        y: f64,
        side: f64,
    ) -> Self {
        Self {
            title,
            label,
            intent,
            frame: rect(x, y, side, side),
        }
    }

    fn top(title: &'static str, label: &'static str, intent: Intent) -> Self {
        Self::square(title, label, intent, 96.0, 4.0, 68.0)
    }

    fn close(title: &'static str) -> Self {
        Self::square(title, title, Intent::Dismiss, 196.0, 94.0, 52.0)
    }

    fn choose_movement() -> Self {
        Self::square(
            "Choose\nmove",
            "Choose movement exercise",
            Intent::ChooseMovement,
            105.0,
            160.0,
            50.0,
        )
    }
}

fn controls(snapshot: &Snapshot) -> Vec<ControlSpec> {
    use ControlSpec as Spec;
    if snapshot.surface == Surface::ExercisePicker {
        let squat = Exercise::Squat;
        let reach = Exercise::OverheadReach;
        return vec![
            Spec::square(
                "10\nSquats",
                squat.label(),
                Intent::StartExercise(squat),
                4.0,
                58.0,
                66.0,
            ),
            Spec::square(
                "10 Overhead\nReaches",
                reach.label(),
                Intent::StartExercise(reach),
                190.0,
                58.0,
                66.0,
            ),
            Spec::square(
                "Back",
                "Back to Pet actions",
                Intent::Back,
                106.0,
                174.0,
                48.0,
            ),
        ];
    }
    match snapshot.summon.purpose {
        Purpose::FocusCompletion { next } => {
            let (title, label) = match next {
                BreakPhase::Short => ("Short\nbreak", "Start Short break"),
                BreakPhase::Long => ("Long\nbreak", "Start Long break"),
            };
            let mut actions = vec![
                Spec::top(title, label, Intent::StartBreak),
                Spec::square("Later", "Later", Intent::Dismiss, 12.0, 94.0, 52.0),
                Spec::close("Close"),
            ];
            if snapshot.movement_available {
                actions.insert(1, Spec::choose_movement());
            }
            actions
        }
        Purpose::BreakCompletion => vec![
            Spec::top("Start\nFocus", "Start Focus", Intent::StartFocus),
            Spec::square("Later", "Later", Intent::Dismiss, 12.0, 94.0, 52.0),
            Spec::close("Close"),
        ],
        Purpose::ManualCompanion { .. } => vec![
            Spec::top("Focus", "Open Focus", Intent::OpenFocus),
            Spec::choose_movement(),
            Spec::close("Hide"),
        ],
        Purpose::SetupPreview => vec![Spec::top("Close", "Close Pet preview", Intent::Dismiss)],
    }
}

pub(crate) struct ButtonState {
    callback: Callback,
    request: IntentRequest,
    mouse_down: RefCell<Option<Retained<NSEvent>>>,
}

define_class!(
    // SAFETY: The button targets itself and installs actions on the main thread.
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloPetActionButton"]
    #[ivars = ButtonState]
    struct PetButton;

    impl PetButton {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            if !self.is_companion() {
                let circle = NSBezierPath::bezierPathWithOvalInRect(self.bounds());
                let fill = if self.isHighlighted() { NSColor::colorWithWhite_alpha(0.22, 1.0) } else { NSColor::blackColor() };
                fill.setFill();
                circle.fill();
            }
            // SAFETY: AppKit supplies the current drawing context and its dirty rectangle.
            unsafe { let _: () = msg_send![super(self), drawRect: dirty]; }
        }

        #[unsafe(method(haloPetInvoke:))]
        fn invoke(&self, _: &objc2::runtime::AnyObject) {
            self.emit_intent(self.ivars().request.intent);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            // Escape is a local back/dismiss-controls action.
            if event.keyCode() == 53 {
                self.emit_intent(Intent::Back);
            } else {
                // SAFETY: AppKit supplied this keyboard event.
                unsafe { let _: () = msg_send![super(self), keyDown: event]; }
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if self.is_companion() {
                self.ivars().mouse_down.replace(Some(event.retain()));
            } else {
                // SAFETY: Standard NSButton tracking handles radial controls.
                unsafe { let _: () = msg_send![super(self), mouseDown: event]; }
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let mut pending = self.ivars().mouse_down.borrow_mut();
            let Some(start) = pending.as_ref() else { return };
            let now = event.locationInWindow();
            let start_point = start.locationInWindow();
            if (now.x - start_point.x).hypot(now.y - start_point.y) < 5.0 {
                return;
            }
            let mouse_down = pending.take().expect("drag has a mouse-down event");
            drop(pending);
            self.emit(PetViewEvent::BeginDrag { summon: self.ivars().request.summon, mouse_down });
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            if self.ivars().mouse_down.take().is_some() {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                let bounds = self.bounds();
                if (bounds.origin.x..bounds.origin.x + bounds.size.width).contains(&point.x)
                    && (bounds.origin.y..bounds.origin.y + bounds.size.height).contains(&point.y)
                {
                    self.emit_intent(Intent::ToggleControls);
                }
            }
        }
    }
);

impl PetButton {
    fn new(
        mtm: MainThreadMarker,
        callback: &Callback,
        summon: SummonToken,
        spec: ControlSpec,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ButtonState {
            callback: callback.clone(),
            request: IntentRequest {
                summon,
                intent: spec.intent,
            },
            mouse_down: RefCell::new(None),
        });
        // SAFETY: Designated NSButton initializer. The button is its own target.
        let button: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: spec.frame] };
        let label = NSString::from_str(spec.label);
        button.setTitle(&NSString::from_str(spec.title));
        button.setAccessibilityLabel(Some(&label));
        button.setToolTip(Some(&label));
        button.setBordered(false);
        button.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        button.setContentTintColor(Some(&NSColor::whiteColor()));
        unsafe {
            button.setTarget(Some(&button));
            button.setAction(Some(sel!(haloPetInvoke:)));
        }
        button
    }

    fn is_companion(&self) -> bool {
        self.ivars().request.intent == Intent::ToggleControls
    }

    fn emit_intent(&self, intent: Intent) {
        self.emit(PetViewEvent::Intent(IntentRequest {
            summon: self.ivars().request.summon,
            intent,
        }));
    }

    fn emit(&self, event: PetViewEvent) {
        // A synchronous shell callback can rebuild controls and detach this button.
        let button = self.retain();
        (button.ivars().callback)(event);
    }
}
