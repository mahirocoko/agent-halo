use std::cell::{Cell, RefCell};
use std::rc::Rc;

use halo_design::tokens;
use halo_focus::FocusController;
use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSButton,
    NSControl, NSFont, NSFontWeightSemibold, NSResponder, NSScrollView, NSTextField, NSView,
};
use objc2_foundation::{NSRect, NSSize, NSString};

use crate::divider::{
    ColumnWidths, DEFAULT_RATIOS, DIVIDER_WIDTH, Divider, DividerEvent, normalize,
};
use crate::native::{
    CARD_INSET, Callback, Canvas, Card, INK, SAND, button, caption, heading, heading_icon, label,
    note, place_note, rect, row_symbol_icon, scroll, scroll_to, scroll_y,
    set_button_leading_symbol, value,
};
use crate::pomodoro::PomodoroCard;
use crate::stopwatch::StopwatchCard;
use crate::{FocusIntent, MoveState, MovementExercise};

const GAP: f64 = 8.0;
const COLUMN_THRESHOLD: f64 = 490.0;
const MOVE_ROW_BG: u32 = 0x0e1017;
type LayoutHandler = Rc<dyn Fn([f64; 3])>;

struct ExerciseRow {
    exercise: MovementExercise,
    action_name: &'static str,
    well: Retained<Canvas>,
    glyph: Retained<objc2_app_kit::NSImageView>,
    title: Retained<NSTextField>,
    start: Retained<NSButton>,
}

impl ExerciseRow {
    fn layout(&self, y: f64, width: f64) -> f64 {
        if width < 152.0 {
            let row_h = 72.0;
            // SAFETY: AppKit's font weight is a process-lifetime constant.
            self.title
                .setFont(Some(&NSFont::systemFontOfSize_weight(11.0, unsafe {
                    NSFontWeightSemibold
                })));
            self.well.setFrame(rect(0.0, y, width, row_h));
            self.glyph.setFrame(rect(8.0, 11.0, 16.0, 16.0));
            self.title
                .setFrame(rect(27.0, 11.0, (width - 33.0).max(0.0), 17.0));
            let btn_w = (width - 16.0).clamp(52.0, 80.0);
            self.start
                .setFrame(rect((width - btn_w) / 2.0, 38.0, btn_w, 26.0));
            y + row_h + 10.0
        } else {
            let row_h = 52.0;
            // SAFETY: AppKit's font weight is a process-lifetime constant.
            self.title
                .setFont(Some(&NSFont::systemFontOfSize_weight(11.5, unsafe {
                    NSFontWeightSemibold
                })));
            self.well.setFrame(rect(0.0, y, width, row_h));
            let btn_w = 48.0;
            let btn_x = width - 56.0;
            self.glyph
                .setFrame(rect(10.0, (row_h - 16.0) / 2.0, 16.0, 16.0));
            self.title.setFrame(rect(
                32.0,
                (row_h - 17.0) / 2.0,
                (btn_x - 32.0 - 4.0).max(0.0),
                17.0,
            ));
            self.start
                .setFrame(rect(btn_x, (row_h - 26.0) / 2.0, btn_w, 26.0));
            y + row_h + 10.0
        }
    }
}

struct MoveCard {
    card: Card,
    icon: Retained<objc2_app_kit::NSImageView>,
    title: Retained<NSTextField>,
    rows: [ExerciseRow; 2],
    show_pet: Retained<NSButton>,
    feedback: Retained<NSTextField>,
}

impl MoveCard {
    fn new(mtm: MainThreadMarker, action: Callback) -> Self {
        let card = Card::new(mtm, "Move", SAND);
        let parent = &card.body;
        let icon = heading_icon(parent, "figure.walk", SAND);
        let title = heading(parent, "Move");
        let rows = [
            (
                MovementExercise::Squat,
                "focus-move-squat",
                "figure.strengthtraining.functional",
                "figure.walk",
                "Squat · 10x",
                "Start 10 Squats movement break",
            ),
            (
                MovementExercise::OverheadReach,
                "focus-move-reach",
                "figure.arms.open",
                "figure.cooldown",
                "Reach · 10x",
                "Start 10 Overhead Reaches movement break",
            ),
        ]
        .map(|(exercise, id, symbol, fallback, title, action_name)| {
            let well = Canvas::matte_well(mtm, MOVE_ROW_BG, tokens::RADIUS_WELL);
            parent.addSubview(&well);
            let glyph = row_symbol_icon(&well, symbol, fallback);
            let title = label(&well, title, 12.5, true, INK);
            let action = action.clone();
            let start = button(&well, id, "Start", move || {
                action(FocusIntent::StartMovement(exercise))
            });
            caption(&start, "Start", action_name);
            start.setEnabled(false);
            ExerciseRow {
                exercise,
                action_name,
                well,
                glyph,
                title,
                start,
            }
        });
        let show_pet = button(parent, "focus-move-companion", "Show Pet", move || {
            action(FocusIntent::ShowCompanion)
        });
        set_button_leading_symbol(&show_pet, "cat.fill", "pawprint.fill");
        show_pet.setEnabled(false);
        let feedback = note(parent);
        feedback.setHidden(true);
        Self {
            card,
            icon,
            title,
            rows,
            show_pet,
            feedback,
        }
    }

    fn update(&self, state: &MoveState) -> bool {
        let enabled = matches!(
            state,
            MoveState::Ready | MoveState::Opened | MoveState::Failed(_)
        );
        for row in &self.rows {
            let opening =
                matches!(state, MoveState::OpeningExercise(exercise) if row.exercise == *exercise);
            caption(
                &row.start,
                if opening { "…" } else { "Start" },
                row.action_name,
            );
            row.start.setEnabled(enabled);
        }
        self.show_pet.setEnabled(enabled);
        let (title, feedback) = match state {
            MoveState::OpeningCompanion => ("Opening…", ""),
            MoveState::OpeningExercise(_) => ("Show Pet", "Opening Pet…"),
            MoveState::Opened => ("Show Pet", "Pet opened"),
            MoveState::Failed(error) if !error.is_empty() => ("Show Pet", error.as_str()),
            MoveState::Failed(_) => ("Show Pet", "Could not open Pet"),
            _ => ("Show Pet", ""),
        };
        caption(&self.show_pet, title, "Show Pet");
        let changed = self.feedback.stringValue() != NSString::from_str(feedback);
        value(&self.feedback, feedback);
        self.feedback.setHidden(feedback.is_empty());
        changed
    }

    fn layout(&self, width: f64) -> f64 {
        self.icon.setFrame(rect(0.0, 5.5, 15.0, 15.0));
        self.title
            .setFrame(rect(21.0, 3.5, (width - 21.0).max(0.0), 19.0));
        let y = self.rows[0].layout(38.0, width);
        let after_rows = self.rows[1].layout(y, width);
        let pet_y = if width >= 152.0 { 172.0 } else { after_rows };
        self.show_pet.setFrame(rect(0.0, pet_y, width, 34.0));
        place_note(&self.feedback, width, pet_y + 40.0) + 4.0
    }

    fn controls(&self) -> [&NSControl; 3] {
        [&self.rows[0].start, &self.rows[1].start, &self.show_pet]
    }
}

struct Board {
    size: Cell<NSSize>,
    viewport: Retained<NSScrollView>,
    document: Retained<Canvas>,
    pomodoro: Rc<PomodoroCard>,
    stopwatch: Rc<StopwatchCard>,
    movement: MoveCard,
    dividers: [Retained<Divider>; 2],
    ratios: Cell<[f64; 3]>,
    on_layout_changed: RefCell<Option<LayoutHandler>>,
    drag: Cell<Option<Drag>>,
}

#[derive(Clone, Copy)]
struct Drag {
    index: usize,
    start_x: f64,
    preview: Option<[f64; 3]>,
}

impl Board {
    fn new(mtm: MainThreadMarker, action: Callback) -> Rc<Self> {
        Rc::new_cyclic(|board: &std::rc::Weak<Self>| {
            let relayout = Rc::new({
                let board = board.clone();
                move |reveal: Option<&NSView>| {
                    if let Some(board) = board.upgrade() {
                        board.layout();
                        if let Some(view) = reveal {
                            board.reveal(view);
                        }
                    }
                }
            });
            let document = Canvas::new(mtm, None, 0.0);
            let viewport = scroll(mtm, &document);
            viewport.setAccessibilityIdentifier(Some(&NSString::from_str("focus-viewport")));
            let pomodoro = PomodoroCard::new(mtm, action.clone(), relayout.clone());
            let stopwatch = StopwatchCard::new(mtm, action.clone(), relayout);
            let movement = MoveCard::new(mtm, action);
            for card in [&pomodoro.card, &stopwatch.card, &movement.card] {
                document.addSubview(&card.backdrop);
            }
            let dividers = std::array::from_fn(|index| {
                let board = board.clone();
                let divider = Divider::new(
                    mtm,
                    index,
                    Box::new(move |event| {
                        board
                            .upgrade()
                            .is_some_and(|board| board.resize(index, event))
                    }),
                );
                document.addSubview(&divider);
                divider
            });
            Self {
                size: Cell::new(NSSize::ZERO),
                viewport,
                document,
                pomodoro,
                stopwatch,
                movement,
                dividers,
                ratios: Cell::new(DEFAULT_RATIOS),
                on_layout_changed: RefCell::default(),
                drag: Cell::new(None),
            }
        })
    }

    fn deactivate(&self) {
        self.pomodoro.disarm_confirmation();
        self.stopwatch.disarm_confirmations();
        if self.drag.take().is_some_and(|drag| drag.preview.is_some()) {
            self.layout();
        }
    }

    fn resize(&self, index: usize, event: DividerEvent) -> bool {
        let width = self.size.get().width;
        if width < COLUMN_THRESHOLD {
            return false;
        }
        match event {
            DividerEvent::Begin(start_x) => {
                self.drag.set(Some(Drag {
                    index,
                    start_x,
                    preview: None,
                }));
                true
            }
            DividerEvent::Drag(x) => {
                let Some(mut drag) = self.drag.get().filter(|drag| drag.index == index) else {
                    return false;
                };
                let base = ColumnWidths::new(width, self.ratios.get());
                let preview = base.shifted(index, x - drag.start_x);
                if drag.preview != preview {
                    drag.preview = preview;
                    self.drag.set(Some(drag));
                    self.layout();
                }
                true
            }
            DividerEvent::End(x) => {
                let Some(drag) = self.drag.take().filter(|drag| drag.index == index) else {
                    return false;
                };
                let base = ColumnWidths::new(width, self.ratios.get());
                if let Some(ratios) = base.shifted(index, x - drag.start_x) {
                    self.commit_ratios(ratios);
                } else if drag.preview.is_some() {
                    self.layout();
                }
                true
            }
            DividerEvent::Nudge(dx) => {
                let base = ColumnWidths::new(width, self.ratios.get());
                base.shifted(index, dx)
                    .is_some_and(|ratios| self.commit_ratios(ratios))
            }
            DividerEvent::Reset => self.commit_ratios(DEFAULT_RATIOS),
        }
    }

    fn commit_ratios(&self, ratios: [f64; 3]) -> bool {
        let had_preview = self.drag.take().is_some_and(|drag| drag.preview.is_some());
        if self.ratios.replace(ratios) == ratios {
            if had_preview {
                self.layout();
            }
            return false;
        }
        self.layout();
        let handler = self.on_layout_changed.borrow().clone();
        if let Some(handler) = handler {
            handler(ratios);
        }
        true
    }

    fn layout(&self) {
        let size = self.size.get();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let ratios = self
            .drag
            .get()
            .and_then(|drag| drag.preview)
            .unwrap_or_else(|| self.ratios.get());
        let columns =
            (size.width >= COLUMN_THRESHOLD).then(|| ColumnWidths::new(size.width, ratios));
        let widths = columns
            .as_ref()
            .map_or([size.width - GAP; 3], |columns| columns.widths);
        let [pomodoro, stopwatch, movement] =
            widths.map(|width| (width - 2.0 * CARD_INSET).max(0.0));
        let content = [
            self.pomodoro.layout(pomodoro),
            self.stopwatch.layout(stopwatch),
            self.movement.layout(movement),
        ];
        let cards = [
            &self.pomodoro.card,
            &self.stopwatch.card,
            &self.movement.card,
        ];
        let bounds = rect(0.0, 0.0, size.width, size.height);
        if self.viewport.frame() != bounds {
            self.viewport.setFrame(bounds);
        }
        if self.viewport.hasVerticalScroller() == columns.is_some() {
            self.viewport.setHasVerticalScroller(columns.is_none());
        }
        for divider in &self.dividers {
            divider.setHidden(columns.is_none());
        }

        let offset = scroll_y(&self.viewport);
        let mut x = 0.0;
        let mut y = 0.0;
        for (index, ((card, width), content_height)) in
            cards.into_iter().zip(widths).zip(content).enumerate()
        {
            if let Some(columns) = &columns {
                card.arrange(rect(x, 0.0, width, size.height), content_height, true);
                x += width;
                if let Some(divider) = self.dividers.get(index) {
                    divider.place(x, size.height, index, columns);
                    x += DIVIDER_WIDTH;
                }
            } else {
                let height = content_height + 28.0;
                card.arrange(rect(0.0, y, width, height), content_height, false);
                y += height + GAP;
            }
        }
        let content_height = size.height.max(y - GAP);
        self.document
            .setFrame(rect(0.0, 0.0, size.width, content_height));
        scroll_to(&self.viewport, offset.min(content_height - size.height));
    }

    fn reveal(&self, view: &NSView) {
        if !view.isDescendantOf(&self.document) || view.isHiddenOrHasHiddenAncestor() {
            return;
        }
        if self.viewport.hasVerticalScroller() {
            // The card's own clip view is stationary when the outer viewport scrolls.
            let frame = self
                .document
                .convertRect_fromView(view.bounds(), Some(view));
            self.document.scrollRectToVisible(frame);
        } else {
            view.scrollRectToVisible(view.bounds());
        }
    }
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloFocusBoardView"]
    #[ivars = Rc<Board>]
    struct BoardView;

    impl BoardView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(resizeSubviewsWithOldSize:))]
        fn resize_subviews(&self, _old_size: NSSize) {
            let board = self.ivars();
            let size = self.bounds().size;
            board.size.set(size);
            if size.width < COLUMN_THRESHOLD {
                board.drag.set(None);
            }
            board.layout();
        }

        #[unsafe(method(viewWillMoveToSuperview:))]
        fn view_will_move(&self, parent: Option<&NSView>) {
            if parent.is_none() {
                self.ivars().deactivate();
            }
            // SAFETY: Forward AppKit's lifecycle callback to NSView.
            unsafe { msg_send![super(self), viewWillMoveToSuperview: parent] }
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            // SAFETY: Forward AppKit's lifecycle callback to NSView.
            unsafe { msg_send![super(self), viewDidMoveToWindow] }
            if self.window().is_none() {
                self.ivars().deactivate();
            }
        }
    }
);

/// A main-thread, frame-sized view for the shell's Focus content viewport.
/// Keep the same instance across ticks and when switching shell surfaces.
pub struct FocusView {
    root: Retained<BoardView>,
}

impl FocusView {
    /// Emitted timer intents may be dispatched to the shell's FocusController.
    /// The host handles system effects and projects the resulting state with update.
    pub fn new(mtm: MainThreadMarker, action: Rc<dyn Fn(FocusIntent)>) -> Self {
        let board = Board::new(mtm, action);
        let root = BoardView::alloc(mtm).set_ivars(board);
        // SAFETY: NSView's designated initializer and a process-lifetime AppKit appearance name.
        let root: Retained<BoardView> = unsafe {
            let root: Retained<BoardView> = msg_send![super(root), initWithFrame: NSRect::ZERO];
            root.setAppearance(NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua).as_deref());
            root
        };
        root.setAutoresizesSubviews(true);
        root.addSubview(&root.ivars().viewport);
        Self { root }
    }

    pub fn view(&self) -> &NSView {
        &self.root
    }

    /// Clear pending confirmations and any unfinished divider drag when the
    /// shell leaves Focus, including when it keeps the view attached but hidden.
    pub fn deactivate(&self) {
        self.root.ivars().deactivate();
    }

    /// Restore the legacy ratio array in Pomodoro, Stopwatch, Move order.
    /// This is a projection of stored state and does not emit a change.
    pub fn set_layout_ratios(&self, ratios: [f64; 3]) {
        let board = self.root.ivars();
        board.drag.set(None);
        board.ratios.set(normalize(ratios));
        board.layout();
    }

    pub fn layout_ratios(&self) -> [f64; 3] {
        self.root.ivars().ratios.get()
    }

    /// Observe user-committed widths after a drag, arrow adjustment, or reset.
    pub fn on_layout_changed(&self, handler: impl Fn([f64; 3]) + 'static) {
        self.root
            .ivars()
            .on_layout_changed
            .replace(Some(Rc::new(handler)));
    }

    /// Controls in reading order for hosts with a custom key loop.
    pub fn keyboard_controls(&self) -> impl Iterator<Item = &NSControl> {
        let board = self.root.ivars();
        board
            .pomodoro
            .controls()
            .chain([&*board.dividers[0] as &NSControl])
            .chain(board.stopwatch.controls())
            .chain([&*board.dividers[1] as &NSControl])
            .chain(board.movement.controls())
            .filter(|control| {
                control.window().is_some()
                    && control.isEnabled()
                    && !control.isHiddenOrHasHiddenAncestor()
            })
    }

    /// Bring a Focus control into view after the host moves keyboard focus.
    pub fn reveal_control(&self, control: &NSControl) {
        self.root.ivars().reveal(control);
    }

    /// `now_ms` is the shell's Unix-millisecond observation time, ideally the
    /// same sample already dispatched as `FocusAction::Tick`.
    pub fn update(&self, controller: &FocusController, now_ms: u64, movement: &MoveState) {
        let board = self.root.ivars();
        let pomodoro_changed = board.pomodoro.update(controller, now_ms);
        let stopwatch_changed = board.stopwatch.update(controller, now_ms);
        let movement_changed = board.movement.update(movement);
        if pomodoro_changed || stopwatch_changed || movement_changed {
            board.layout();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use halo_focus::FocusController;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAccessibility, NSControl, NSView};

    use super::FocusView;
    use crate::MoveState;

    fn find_control_enabled(view: &NSView, id: &str) -> Option<bool> {
        if view
            .accessibilityIdentifier()
            .is_some_and(|value| value.to_string() == id)
            && let Some(control) = view.downcast_ref::<NSControl>()
        {
            return Some(control.isEnabled());
        }
        for subview in view.subviews() {
            if let Some(enabled) = find_control_enabled(&subview, id) {
                return Some(enabled);
            }
        }
        None
    }

    #[test]
    fn update_enables_primary_focus_controls() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let focus = FocusView::new(mtm, Rc::new(|_| {}));
        focus.update(
            &FocusController::default(),
            1_700_000_000_000,
            &MoveState::Ready,
        );
        for id in [
            "focus-pomodoro-start",
            "focus-pomodoro-skip",
            "focus-settings-toggle",
            "focus-stopwatch-start",
        ] {
            assert_eq!(
                find_control_enabled(focus.view(), id),
                Some(true),
                "control {id} should exist and be enabled"
            );
        }
    }
}
