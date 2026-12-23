use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class,
    msg_send, sel,
};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSButton, NSButtonCell, NSCellImagePosition, NSColor, NSControl,
    NSEvent, NSFocusRingType, NSFont, NSFontAttributeName, NSFontWeight, NSFontWeightMedium,
    NSFontWeightSemibold, NSForegroundColorAttributeName, NSImage, NSImageSymbolConfiguration,
    NSResponder, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{
    NSMutableAttributedString, NSObject, NSPoint, NSRange, NSRect, NSSize, NSString,
};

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

const PANEL_INK: u32 = 0xf6f6f4;
const SECONDARY_INK: u32 = 0xc6ced4;
const ACTION_ACCENT: u32 = 0x9fd2e9;
const CONTROL_FILL: u32 = 0x111217;
const PRESSED_FILL: u32 = 0x2d3f4c;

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
            context.setTextColor(Some(&color(PANEL_INK, 1.0)));
            context.setFont(Some(&NSFont::systemFontOfSize_weight(
                10.5,
                semibold_weight(),
            )));
            context.sizeToFit();
            let size = context.frame().size;
            let top = if snapshot.surface == Surface::ExercisePicker {
                7.0
            } else if snapshot.movement_available {
                211.0
            } else {
                208.0
            };
            context.setFrame(rect(
                130.0 - (size.width / 2.0).ceil() - 8.0,
                top,
                size.width.ceil() + 16.0,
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
                symbol: "",
                accent: false,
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
            draw_orbit(snapshot.movement_available);
            if let Some(context) = &self.ivars().widgets.borrow().context {
                draw_context_pill(context.frame());
            }
        }
        let body_control = body_control_rect(expanded);
        let sprite_top = if snapshot.surface == Surface::Controls && snapshot.movement_available {
            body_control.origin.y - 6.0
        } else {
            body_control.origin.y
        };
        let side = f64::from(snapshot.sprite.surface().points());
        let body = rect(
            body_control.origin.x + ((body_control.size.width - side) / 2.0).ceil(),
            sprite_top + ((body_control.size.height - side) / 2.0).ceil(),
            side,
            side,
        );
        let signal = rect(body_control.origin.x + 92.0, sprite_top + 8.0, 20.0, 20.0);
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

fn color(rgb: u32, alpha: f64) -> Retained<NSColor> {
    let channel = |shift| f64::from((rgb >> shift) & 255_u32) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), alpha)
}

fn semibold_weight() -> NSFontWeight {
    // SAFETY: AppKit exports this immutable system font weight.
    unsafe { NSFontWeightSemibold }
}

fn draw_orbit(has_movement: bool) {
    let frame = if has_movement {
        rect(38.0, 32.0, 184.0, 182.0)
    } else {
        rect(38.0, 40.0, 184.0, 168.0)
    };
    let orbit = NSBezierPath::bezierPathWithOvalInRect(frame);
    let dash = [3.0, 5.0];
    // SAFETY: This array contains two initialized dash lengths.
    unsafe { orbit.setLineDash_count_phase(dash.as_ptr(), 2, 0.0) };
    color(CONTROL_FILL, 0.70).setStroke();
    orbit.setLineWidth(2.5);
    orbit.stroke();
    color(PANEL_INK, 0.56).setStroke();
    orbit.setLineWidth(1.0);
    orbit.stroke();
}

fn draw_context_pill(frame: NSRect) {
    let outline = rect(
        frame.origin.x + 0.5,
        frame.origin.y - 0.5,
        frame.size.width - 1.0,
        18.0,
    );
    let pill = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(outline, 9.0, 9.0);
    color(CONTROL_FILL, 1.0).setFill();
    pill.fill();
    color(PANEL_INK, 0.34).setStroke();
    pill.setLineWidth(1.0);
    pill.stroke();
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
    symbol: &'static str,
    accent: bool,
    frame: NSRect,
    intent: Intent,
}

impl ControlSpec {
    fn new(
        title: &'static str,
        label: &'static str,
        symbol: &'static str,
        intent: Intent,
        frame: NSRect,
    ) -> Self {
        Self {
            title,
            label,
            symbol,
            accent: false,
            intent,
            frame,
        }
    }

    fn primary(mut self) -> Self {
        self.accent = true;
        self
    }

    fn top(
        title: &'static str,
        label: &'static str,
        symbol: &'static str,
        intent: Intent,
        y: f64,
    ) -> Self {
        Self::new(title, label, symbol, intent, rect(102.0, y, 56.0, 56.0))
    }

    fn close(title: &'static str, y: f64) -> Self {
        Self::new(
            title,
            title,
            "xmark",
            Intent::Dismiss,
            rect(196.0, y, 52.0, 52.0),
        )
    }

    fn choose_movement() -> Self {
        Self::new(
            "Choose\nmove",
            "Choose movement exercise",
            "dumbbell",
            Intent::ChooseMovement,
            rect(100.0, 160.0, 60.0, 48.0),
        )
        .primary()
    }
}

fn controls(snapshot: &Snapshot) -> Vec<ControlSpec> {
    use ControlSpec as Spec;
    if snapshot.surface == Surface::ExercisePicker {
        let squat = Exercise::Squat;
        let reach = Exercise::OverheadReach;
        return vec![
            Spec::new(
                "10\nSquats",
                squat.label(),
                "dumbbell",
                Intent::StartExercise(squat),
                rect(8.0, 58.0, 64.0, 64.0),
            )
            .primary(),
            Spec::new(
                "10× Reach\nOverhead",
                reach.label(),
                "arrow.up",
                Intent::StartExercise(reach),
                rect(188.0, 58.0, 64.0, 64.0),
            )
            .primary(),
            Spec::new(
                "Back",
                "Back to Pet actions",
                "arrow.left",
                Intent::Back,
                rect(106.0, 176.0, 48.0, 48.0),
            ),
        ];
    }
    let (top, sides) = if snapshot.movement_available {
        (4.0, 94.0)
    } else {
        (12.0, 98.0)
    };
    let later = || {
        Spec::new(
            "Later",
            "Later",
            "clock",
            Intent::Dismiss,
            rect(12.0, sides, 52.0, 52.0),
        )
    };
    match snapshot.summon.purpose {
        Purpose::FocusCompletion { next } => {
            let (title, label) = match next {
                BreakPhase::Short => ("Short\nbreak", "Start Short break"),
                BreakPhase::Long => ("Long\nbreak", "Start Long break"),
            };
            let mut actions = vec![
                Spec::top(title, label, "play.fill", Intent::StartBreak, top).primary(),
                later(),
                Spec::close("Close", sides),
            ];
            if snapshot.movement_available {
                actions.insert(1, Spec::choose_movement());
            }
            actions
        }
        Purpose::BreakCompletion => vec![
            Spec::top(
                "Start\nFocus",
                "Start Focus",
                "play.fill",
                Intent::StartFocus,
                top,
            )
            .primary(),
            later(),
            Spec::close("Close", sides),
        ],
        Purpose::ManualCompanion { .. } => vec![
            Spec::top("Focus", "Open Focus", "scope", Intent::OpenFocus, top).primary(),
            Spec::choose_movement(),
            Spec::close("Hide", sides),
        ],
        Purpose::SetupPreview => vec![Spec::top(
            "Close",
            "Close Pet preview",
            "xmark",
            Intent::Dismiss,
            top,
        )],
    }
}

pub(crate) struct ButtonState {
    callback: Callback,
    request: IntentRequest,
    mouse_down: RefCell<Option<Retained<NSEvent>>>,
}

define_class!(
    // SAFETY: AppKit draws and tracks the cell on the main thread.
    #[unsafe(super(NSButtonCell))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloPetActionCell"]
    struct PetButtonCell;

    impl PetButtonCell {
        #[unsafe(method(drawInteriorWithFrame:inView:))]
        fn draw_interior(&self, frame: NSRect, view: &NSView) {
            // Tighten the image-to-title stack so the lower line clears the oval.
            let bottom_inset = match view.downcast_ref::<PetButton>().map(|button| button.ivars().request.intent) {
                Some(Intent::ChooseMovement) => 10.0,
                Some(Intent::StartExercise(Exercise::OverheadReach)) => 14.0,
                _ => 5.0,
            };
            let content = rect(frame.origin.x, frame.origin.y + 5.0, frame.size.width, frame.size.height - 5.0 - bottom_inset);
            // SAFETY: Delegate all native image and text drawing with a smaller content frame.
            unsafe { let _: () = msg_send![super(self), drawInteriorWithFrame: content, inView: view]; }
        }
    }
);

define_class!(
    // SAFETY: The button targets itself and installs actions on the main thread.
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloPetActionButton"]
    #[ivars = ButtonState]
    struct PetButton;

    impl PetButton {
        #[unsafe(method(cellClass))]
        fn cell_class() -> &'static AnyClass { PetButtonCell::class() }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            if !self.is_companion() {
                let bounds = self.bounds();
                let circle = NSBezierPath::bezierPathWithOvalInRect(rect(
                    0.5, 0.5, bounds.size.width - 1.0, bounds.size.height - 1.0,
                ));
                let fill = if self.isHighlighted() { PRESSED_FILL } else { CONTROL_FILL };
                color(fill, 1.0).setFill();
                circle.fill();
                color(PANEL_INK, 0.27).setStroke();
                circle.setLineWidth(1.0);
                circle.stroke();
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
        if !spec.symbol.is_empty() {
            button.setFocusRingType(NSFocusRingType::Exterior);
            button.setAttributedTitle(&styled_title(&spec));
            let ink = color(
                if spec.accent {
                    ACTION_ACCENT
                } else {
                    PANEL_INK
                },
                1.0,
            );
            button.setContentTintColor(Some(&ink));
            if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(spec.symbol),
                None,
            ) {
                let size = if spec.frame.size.height >= 56.0 {
                    15.0
                } else {
                    13.0
                };
                let configuration = NSImageSymbolConfiguration::configurationWithPointSize_weight(
                    size,
                    semibold_weight(),
                );
                button.setSymbolConfiguration(Some(&configuration));
                button.setImage(Some(&image));
                button.setImagePosition(NSCellImagePosition::ImageAbove);
            }
        }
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

fn styled_title(spec: &ControlSpec) -> Retained<NSMutableAttributedString> {
    let title = NSString::from_str(spec.title);
    let attributed =
        NSMutableAttributedString::initWithString(NSMutableAttributedString::alloc(), &title);
    let full = NSRange::new(0, title.length());
    let font_size = if spec.intent == Intent::StartExercise(Exercise::OverheadReach) {
        10.0
    } else {
        11.0
    };
    let font = NSFont::systemFontOfSize_weight(font_size, semibold_weight());
    let ink = color(
        if spec.accent {
            ACTION_ACCENT
        } else {
            PANEL_INK
        },
        1.0,
    );
    // SAFETY: The attribute keys take NSFont and NSColor respectively.
    unsafe {
        attributed.addAttribute_value_range(NSFontAttributeName, &font, full);
        attributed.addAttribute_value_range(NSForegroundColorAttributeName, &ink, full);
    }
    if let Some((first, _)) = spec.title.split_once('\n') {
        let start = first.encode_utf16().count() + 1;
        let secondary = NSRange::new(start, full.length - start);
        // SAFETY: AppKit exports this immutable system font weight.
        let font = NSFont::systemFontOfSize_weight(10.0, unsafe { NSFontWeightMedium });
        // SAFETY: The secondary range starts on the line following the first newline.
        unsafe {
            attributed.addAttribute_value_range(NSFontAttributeName, &font, secondary);
            attributed.addAttribute_value_range(
                NSForegroundColorAttributeName,
                &color(SECONDARY_INK, 1.0),
                secondary,
            );
        }
    }
    attributed
}
