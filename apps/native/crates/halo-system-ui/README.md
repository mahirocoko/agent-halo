# Halo System UI

`halo-system-ui` provides the AppKit Runtime, Services, and Usage boards for the Agent Halo shell. It is a standalone macOS library.

## Shell integration

1. Construct one `SystemPanels::new(main_thread, bridge_port, preferences, on_event)` per shell. The bridge port lets the native Services backend protect the application's own listener.
2. Mount `panels.view(Panel::Runtime)`, `panels.view(Panel::Services)`, or `panels.view(Panel::Usage)` in the shell's content area. Call `panels.layout(panel, frame)` with the available content frame after mounting and on resize. The views own their scroll regions.
3. Call `panels.set_active(Some(panel))` on navigation and `panels.set_active(None)` when the shell hides or navigates elsewhere. The selected board starts its own background refresh. Production Usage also follows its configured cadence while the shell is closed. Retain the controller across view detach and remount to preserve scroll and disclosure state.
4. Pass trusted session metadata via `panels.set_session_targets(targets)`. Supply the latest trusted event for each conversation, with the native process start time. Runtime additionally requires a working directory. Services observes listeners while session identities are unknown and enables process controls only after a trusted target population has been sampled. Call `clear_session_targets()` when the trusted population becomes unavailable. Records sharing one process identity produce one Runtime row. Runtime remains observational. The shell owns presence and liveness reconciliation.
5. Save `PanelEvent::PreferencesChanged` and restore that value into the constructor or through `apply_preferences`. The four Usage widths and visibility flags are in `USAGE_PROVIDERS` order, including slots for hidden providers. When importing a width array from a board with hidden cards, map each saved ratio to its visible provider slot. A host can serialize successful `UsageUpdated` snapshots through `encode_usage_cache` and restore them through `seed_usage_cache` before the first refresh for a dated last-known display at startup. The Usage backend owns Cursor quota publication.
6. For an explicit shell key loop, call `focus_active_panel(reverse)` when traversal enters the board. While `focus_is_in_active_panel()` is true, `advance_panel_focus(reverse)` steps within the board and returns false at its boundary. Call `cancel_active_confirmation()` before routing Escape to shell navigation.

`SystemPanels::with_backend` accepts an injected `SystemBackend` for isolated UI verification. Runtime, listener discovery, HTTP evidence, and each provider load on independent background jobs. Confirmed process controls use the same native Services state as listener discovery.

## Synthetic AppKit smoke

From the repository root, run on macOS.

```sh
cargo run --manifest-path apps/native/crates/halo-system-ui/Cargo.toml \
  --example render-smoke -- apps/native/crates/halo-system-ui/target/smoke
```

The example mounts each board in an offscreen AppKit window and captures PNGs. The injected backend supplies all process and provider observations, records requests for process control and links, and exercises the Usage remount with restored preferences. All fixture data stays local.
