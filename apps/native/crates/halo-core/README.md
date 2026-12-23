# Halo Core

Agent Halo's protocol-v2 event reader and presence model. The standalone Cargo package uses the same bridge as the desktop app.

## Native consumer

1. Create a `BridgeClient` with `BridgeOptions::default()`. Run `client.run(sender)` on a Tokio runtime using a bounded `tokio::sync::mpsc` channel. Pass a configured bridge port through `BridgeOptions` when it differs from 47621. Dropping the receiver stops the reader.
2. Receive `BridgeUpdate` values in order and pass each value to `update.apply_to(&mut store)`. The connected update starts a hydration window. Use connection updates and warnings for bridge status and diagnostics.
3. Call `store.project(now_ms, home)` after input or on the UI tick. The clock is Unix time in milliseconds. Use `sessions::workspace_groups` for the full list or separately for current and completed rows. Use `store.session_detail` for the selected conversation.
4. Sample `store.liveness_targets(now_ms)` at the five-second runtime cadence while targets exist. Call `store.liveness_mut().begin_sample()` before dispatching each asynchronous batch. Submit each result against its original `LivenessTarget` and sample token with `record_status_for_sample` for validated native results or `observe_for_sample` for raw process observations. The raw API expects both paths in the same form. The synchronous `record_status` and `observe` methods use arrival order.
5. For persistence, serialize the events from `store.history()` and restore them with `import_history`. Use `ended_identities` and `restore_ended` for liveness tombstones. The app owns storage and can omit persistence.

The reader subscribes to `/events`, fetches `/snapshot` while the stream is open, and repeats the subscription and hydration after a disconnect. It accepts quiet streams because the existing bridge sends no heartbeat. Requests stay on IPv4 loopback, with bounded response sizes and timeouts for the snapshot and SSE handshake.

`Event::has_invalid_runtime_metadata()` identifies malformed optional host metadata that reached the decoder. Those events still project activity. The diagnostic is kept outside the serialized event and lets consumers keep ownership unknown.

`BridgeSnapshot::replay_incomplete` carries the bridge's optional replay coverage diagnostic. Available events still hydrate activity when the bridge reports incomplete coverage.

The merge uses event timestamps and IDs. If a live frame arrives during hydration, the snapshot backfills the session registry and can correct the order of already-live frames with the same timestamp. A quiet reconnect can also backfill presence and recent activity. Stream-only events preserve their arrival order. The global reducer folds older events into a checkpoint. Each session retains up to 32 activity entries and a separate latest Pi task observation. A bounded task ID history rejects replayed observations.

A live unscoped attention request takes ambient priority over older working rows. Those rows still contribute to the working signal used by power controls.

## Checks

```sh
cargo test --locked
cargo check --locked
```

From the repository checkout, run `cargo test --locked --test baseline_differential -- --ignored` to compare with the TypeScript projection and reconnect fixtures.
