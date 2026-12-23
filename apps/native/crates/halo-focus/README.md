# halo-focus

Standalone Rust workspace for Agent Halo's Pomodoro and Stopwatch. Both tools use Unix milliseconds supplied by the shell. Reads such as `remaining_at` and `elapsed_at` derive their values from the original wall-clock anchors.

## Shell integration

1. Restore with `FocusController::from_snapshot_json`, import with `FocusController::from_legacy`, or start fresh with `FocusController::default`. Call `recover(now)` once before dispatching actions. A completed phase advances once on load, and its pending OS alert can deliver normally. Recovery refreshes a still-running phase's stable request using existing authorization.
2. Serially call `dispatch(action, now)` on the owner. Send `Tick` on scheduled updates and wake. Read `pomodoro()`, `stopwatch()`, and `stopwatch_history()` to render. Use `group_stopwatch_history` for local date totals. Dispatch destructive timer/history actions after the corresponding confirmation.
3. Persist changed state using an atomic replacement of the JSON from `to_snapshot_json` before running its effects. An explicit snapshot version covers both timers and history, so one write can persist finishing a Stopwatch session. `to_legacy` exports the exact renderer key/value strings. The shell owns the file path, migration trigger, and write policy.
4. Initialize foreground notifications from the bundled app's main thread, then run each `NotificationEffect` through a shared `NativeNotifications` instance on a worker. Feed its token, outcome, and a fresh timestamp back through `NotificationFinished`. Continue processing shell actions while a macOS permission prompt is open.
5. Check `may_show_pet` before preparing a `ShowPet` effect. After preflight, call `begin_pet_presentation` with fresh time and atomically persist its snapshot before opening the window. Reply with one `PetShown` result, including after a withdrawal. Report whether the surface actually appeared, even if it closed before acknowledgement. Apply `HidePet` only to its matching token and completion ID. Report manual-companion visibility separately. Pass the same token, completion ID, and phase back with a Pet action. Pet identity, size, and placement belong to the shell.

Notification requests use one stable identifier, alert-only authorization, and no sound or badge. A timely Pet handoff cancels the pending fallback before showing the Pet. After confirmed cancellation, a failed presentation queues one replacement alert. A Pet that appears at or after the cutoff closes and counts as delivery. If the process exits before the presentation checkpoint and cancellation was confirmed, recovery can queue a fresh fallback after the original deadline. For an unacknowledged delayed alert, including the running phase's first schedule, recovery uses its recorded deadline and only resubmits while it is still in the future. A crash after the presentation checkpoint or after the deadline of an unacknowledged native request can lose delivery. Recovery avoids replaying a Pet or an alert that may already have appeared.

## Checks

```sh
cargo check --locked
cargo test --locked
```

The tests drive the public controller with fixed timestamps and an in-memory notification adapter. They do not call UserNotifications.
