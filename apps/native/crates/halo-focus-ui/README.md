# Native Focus view

Mount `FocusView::view()` as the shell's Focus content viewport and assign its frame. Keep one `FocusView` across surface changes. The viewport lays out Pomodoro, Stopwatch, and Move side by side when there is room and stacks them into one scrolling document at narrower widths.

Call `deactivate()` when hiding the Focus route to clear pending confirmations and cancel any unfinished resize. Detaching the view clears those controls automatically.

Use `set_layout_ratios()` to restore the three-number array stored under `FOCUS_LAYOUT_STORAGE_KEY`, in Pomodoro, Stopwatch, Move order. Save new ratios from `on_layout_changed()`. The wide dividers support dragging and the Left and Right arrow keys. Double-click or press Home on either divider to restore defaults. The stacked layout keeps the saved ratios for the next wide view.

Call `FocusView::update(&controller, now_ms, &move_state)` after dispatching actions and observing time. The shell owns the controller, clock and effects. The view renders current model state, keeps the settings draft and confirmation controls local, and emits typed `FocusIntent` values. Only the two exercise buttons emit `StartMovement`. **Show Pet** emits the camera-free `ShowCompanion` intent. Feed launch progress or failure back through `MoveState`.

The controls use AppKit target-action and accessibility. A host that handles Tab itself can include `keyboard_controls()` in its traversal and call `reveal_control()` after setting first responder. For a focused settings input, AppKit's first responder is the field editor returned by `currentEditor()`.

The standalone smoke uses a synthetic clock and a real in-memory controller. It captures the AppKit viewport as PNGs and checks timer actions, editing through ticks, history, and companion intents.

```sh
cargo test --manifest-path apps/native/crates/halo-focus-ui/Cargo.toml
cargo run --manifest-path apps/native/crates/halo-focus-ui/Cargo.toml --example render-smoke -- /tmp/halo-focus-ui-smoke
```
