# Halo settings migration

The standalone `halo-store` crate persists native desktop settings on Unix. The renderer helper in `apps/desktop/src/native-settings-export.ts` serializes a versioned snapshot from the legacy Tauri app's main webview. It reads a fixed list of keys and never writes to localStorage.

## Inventory

Renderer keys in the table carry the `agent-halo.` prefix.

| Owner | Legacy keys | Version 1 transfer |
| --- | --- | --- |
| Resizable cards | `session-detail-layout.v1`, `focus-layout.v1`, `runtime-layout.v1`, `services-layout.v1`, `setup-layout.v1`, `usage-layout.v1` | Ratio arrays in legacy card order. Usage can have one to four visible cards. |
| Usage | `usage-visibility.v1`, `usage-settings` | Ordered provider IDs, refresh interval, usage and reset modes, time format. Partial settings inherit legacy defaults for missing fields. Unknown fields are discarded. |
| Pet and movement | `pet`, `mascot`, `halo-bot-loadout`, `pet-motion-map`, `completion-pet-enabled`, `completion-pet-size`, `movement-break-enabled` | `mascot` is a fallback when `pet` is absent. The export uses the structured motion map and canonical lowercase loadout. |
| Keep awake | `keep-awake-mode`, `keep-awake-while-working`, `system-keep-awake-mode` | Separate display and system modes. The old display boolean is a fallback when the display mode is absent. An absent system setting uses the app's Agent default. A malformed or unreadable system mode exports Off and reports the source issue. |
| Timers | `pomodoro-settings`, `pomodoro`, `stopwatch`, `stopwatch-history` | Pomodoro state versions 1 and 2 retain timestamps and completion information for startup reconciliation. Stopwatch uses the legacy duration cap and keeps valid history rows when others are malformed. |
| Sessions and Runtime | `dismissed-sessions`, `deleted-sessions`, `runtime-ended-identities` | Valid records survive malformed neighbors. Runtime identities keep the legacy 512 UTF-16 code-unit limit. An old dismissal array becomes an ID-to-zero timestamp map. Workspace-based identities can contain the exact local path. |
| Legacy Tauri config | `display-preference.json`, `pet-window-state.json`, `battery-sleep-preference.json` | Named Rust inputs for selected display, normalized Pet placement, and battery sleep preference. The decoder fills historical defaults for a missing display name or battery threshold. The Pet position version and the battery threshold use the legacy integer JSON format. |

The transfer excludes `agent-halo.session-events`, `agent-halo.usage-snapshots.v1`, provider account caches, credentials, hooks, and bridge logs. The legacy app retains those sources. For old session activity, the receiving app will have whatever its bridge replay can recover. The active tab, main Sessions tray ratios, scroll offsets, and temporary UI state have no persisted keys to export.

## Integration

1. Run `exportNativeSettings()` inside the legacy main webview using its existing storage origin. For synthetic data, pass an object implementing `getItem`. The result contains `json` and a list of issues by key. A missing key is normal. Parse errors, oversized values, and read failures are reported without the raw value. Surface the issues before describing the migration as complete.
2. Pass the returned JSON bytes to `LegacyImport::decode(renderer_export, LegacyNativeFiles { ... })`. The integration supplies any authorized bytes from the three named Tauri config files. The library has no legacy path discovery. The renderer document uses `{"schemaVersion":1,"values":{...}}`. A malformed renderer document fails as a whole. A malformed native file yields an issue for that file and leaves the other inputs usable. The store records preferences only. The app owns startup reconciliation for timers, notices, and power behavior.
3. Use `Store::open(dedicated_absolute_directory)` under an existing trusted parent and read `snapshot()`. Review `LegacyImport::values()` and `native_file_issues()` before applying. Use `import_legacy(snapshot.revision, &legacy)` to insert missing values. The report lists imported, identical, and conflicting keys plus native file issues. An existing value or explicit native reset takes precedence for the entire key. Retrying at the current revision leaves identical values and reset entries alone.
4. Read the current snapshot on native startup and call `apply(expected_revision, changes)` for a native batch. Map each `SettingKey` to `Some(json_value)` for a write or `None` for an explicit reset. Reload after a stale revision or unconfirmed durability error before retrying. The normal product defaults belong in the receiving app.
5. Use `migration_backup()` to inspect the pre-import checkpoint. Explicit rollback calls `restore_migration_backup(expected_revision)`. It restores pre-import settings, undoes later preference edits, consumes the checkpoint, and increases the revision. Deletion records introduced by the import are rolled back. The store merges explicit native session deletions made after import into the restored snapshot. Offer rollback through a deliberate action. The old Tauri app can still use its original data after a rollback.

Settings and the first pre-import checkpoint share one atomic document. The private directory and files use modes `0700` and `0600`. Writes take an exclusive lock, sync a temporary file, replace the state file, and sync the directory. The checkpoint provides logical rollback and shares the fate of the state document if that file is lost or corrupted. The reader rejects corrupt or unsupported documents and leaves them available for recovery.

Verify the transfer with the shared synthetic wire fixtures and export from an isolated legacy WebKit profile. Use the [AppKit Setup fixture](../halo-setup/README.md#isolated-checks) to check `A → B → unmount/remount → B` and rollback. Validate the signed bundle and launch a [checkout-local test install](../../packaging/README.md) with a disposable profile. For production acceptance, verify export from the intended legacy profile, then use the production Setup picker in the installed build to review the export and check import and rollback.
