# Native Setup

`halo-setup` is a standalone crate for the AppKit Setup route. It uses the shared `halo-design` Native macOS Liquid Glass tokens, the `halo-store` schema, and the native Pet catalog. The mounted view renders over the shell's vibrancy backdrop and provides compact tabs or a wider resizable split view.

## Mounting and runtime ownership

Construct `SetupView::new(mtm, Rc<Store>, on_action)` on the main thread, mount `view()` inside the existing Setup route, and keep the handle alive while mounted. Use a weak host reference in the callback if the host also retains the view. On route teardown, remove the view and release its handle. A new mount reads the current store and defaults to Connection. The view resizes with its parent. A shell with its own key handling can include `keyboard_controls()` in its traversal and let AppKit deliver text, menu, and segmented-control input.

- Call `set_status(SetupStatus)` with the latest display inventory and fallback, bridge and installer outcomes, permission queries, assertion states, and Pet preview state. Capability and error states affect the presentation independently of the saved preferences.
- Handle `PreferenceSaved { edit, settings }` after a durable preference edit. Apply display placement, Pet projection, and idle-assertion policy in the respective owners. `DisplayPreference::macos_id()` is optional so a migrated display can still match by fingerprint. `SetupSettings::read(&store)` is also available outside the route for startup. If reading fails, the view reports the error and disables edits until reload.
- Handle `SetBatterySleepThreshold` and `SetBatterySleepArmed` in the power owner's serialized transaction. `BatteryPreference::save` writes the validated threshold/armed pair using the current `halo-store` revision. This path also supports the owner's durable one-shot disarm. Publish the confirmed `BatteryStatus` with `set_battery_status` after each request, including an unchanged result on rejection. Call `reload_settings()` after external writes when the route needs to see the new store revision.
- The host owns hook installation, bridge checks, permission settings navigation, the floating Pet preview, and closed-lid authorization/restoration. Setup emits typed intents for those operations. Starting closed-lid keep-awake has an in-view confirmation before the host's authorization flow. Camera access remains with the exercise flow.

## Migration

Handle `ChooseLegacyImport` by obtaining an explicit legacy renderer export and any authorized named native files. Decode the bytes with `LegacyImport::decode`, then call `stage_legacy_import(decoded, renderer_issue_count)` to show the review at the top of Connection. Publish input errors through `MigrationCapability::Failed`. The import confirmation uses the reviewed revision. `halo-store` fills missing values and saves the first pre-import checkpoint in the same atomic operation. Existing native values and explicit resets win conflicts.

The backup row reports the checkpoint revision and saved-value count after inspection. Rollback restores pre-import settings, undoes later preference edits, and consumes the checkpoint. Explicit session deletions made after import still apply. After a confirmed import or rollback, the host receives `SettingsReplaced` and should reconcile all affected owners against the store before applying runtime behavior. Imported power preferences are data for that reconciliation. Setup itself makes no power or permission calls.

## Isolated checks

```sh
cargo test --manifest-path apps/native/crates/halo-setup/Cargo.toml
cargo run --manifest-path apps/native/crates/halo-setup/Cargo.toml --example render-smoke
```

The smoke opens an offscreen AppKit fixture, sends native control actions, and reopens a newly constructed view and store against temporary data. Pass an existing output directory after `--` to capture AppKit PNGs. It uses synthetic runtime statuses and does not invoke machine power, camera, installers, or real config.
