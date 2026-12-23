# Halo Runtime

The native host owns one `RuntimeController` for its application lifetime.
Pass the bundled `halo-bridge` executable and the application's dedicated
settings directory to `RuntimeConfig::production`. The controller resolves
the existing bridge configuration, runs `halo-bridge supervise --parent-stdio`,
and consumes the verified loopback bridge's snapshot and event stream.

- Poll `drain()` from the main run loop at `DRAIN_INTERVAL`. Updates coalesce
  into the latest snapshot. Its session rows and optional detail are ready
  for Sessions, and its notch projection carries a replay identity for
  animation. Feed `has_working_activity` to Agent mode for both display and
  system keep-awake. Working in another session can keep power active while
  the notch shows attention.
- `recent` and detail events expose redacted activity. Map
  `TrustedSessionTargets::Unknown` to the Runtime and Services panels'
  unknown-population state. `Complete` may contain zero targets. For explicit
  focus, look up the visible session with `trusted_session_target` and verify
  its Herdr pane at dispatch.
- Pass the selected conversation to `select_session`. Map confirmed Sessions
  selections into `HistoryTarget` values and call `dismiss_completed` or
  `delete_history`. Poll the action's receiver with `try_recv`. A group or
  clear-all action uses the same batch API and checks each row's timestamp and
  status. The host owns confirmation and terminal focus.
- After Setup commits a settings import or rollback, call `reload_settings`
  and poll its receipt. The worker applies the new tombstones and recovers
  history released by a rollback from bounded bridge replay while SSE continues.
  A failed reload leaves host ownership unknown until an explicit reload succeeds.
- Call `request_shutdown()` during AppKit termination and return from the
  termination callback. Use `is_stopped()` before replying to a deferred
  AppKit quit. The worker closes the supervisor's stdin lease and reaps it.
  A bridge owned by another process stays available. `shutdown_and_wait()`
  is available for callers outside the main thread.

The local cache keeps up to 128 sessions, subject to a four-MiB disk budget
and the presence store's per-session activity limit. History retains bounded
scope and structured activity without prompt previews or free-form hook,
question, and error messages. Deletion writes a halo-store cutoff before
removing the associated history from the runtime cache. That cutoff applies
to future bridge replays, including after a newer turn reopens the session.
The producer's shared event log remains an independent source. Runtime uses
the same halo-store formats for dismissal and ended-process tombstones.

Host targets require a complete bridge snapshot, current live identity, and a
fresh native PID, process-start and working-directory match. Snapshot-only
identity cannot authorize focus or Services attribution. Reconnect and
inconclusive process observations invalidate the available population until
the required evidence is present again. Duplicate IDs cannot establish live
identity. Incomplete replay leaves the population unknown even if corruption
reduced the reported row count below 500. A live claim conflicting with an exact
ended-process tombstone leaves ownership unknown until native sampling confirms
the old process identity ended or a settings reload removes the tombstone.
Runtime records the PID and start time from the shipped Letta mod's unscoped
`bridge_ready` event for deny-only Services protection across ports. Session
ownership and terminal focus still require a scoped event and native proof.

## Isolated test

Run these commands from this crate's directory. The test chooses an OS-assigned
loopback port, uses a temporary fixture for the bridge and settings, and runs
a small synthetic Codex host for macOS process sampling.

```sh
rtk proxy cargo build --locked --manifest-path ../halo-bridge/Cargo.toml --target-dir target/fixture-bridge
HALO_BRIDGE_TEST_BINARY="$PWD/target/fixture-bridge/debug/halo-bridge" \
  rtk proxy cargo test --locked -- --include-ignored --nocapture
rtk proxy cargo test --locked
rtk proxy cargo clippy --locked --all-targets -- -D warnings
```
