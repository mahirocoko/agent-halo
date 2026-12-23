# Stopwatch contract

Agent Halo includes one local Stopwatch beside Pomodoro in the **Focus** tab (`halo-focus` + `halo-focus-ui`). The two tools are independent and may run at the same time without sharing phase, completion, Pet, notification, or Keep awake state.

## Current run

Stopwatch state is persisted in `~/Library/Application Support/com.mahirocoko.agent-halo/state.json` via `halo-core`:

- **Start** begins a new run or resumes a paused run.
- **Pause** commits only the active elapsed interval to `accumulatedMs`.
- **Finish** records one history entry and returns the Stopwatch to idle.
- Confirmed **Discard** returns the Stopwatch to idle without saving history.

A running Stopwatch stores `runningSince` as an absolute Unix timestamp plus `accumulatedMs`, so sleep, backgrounding, or app relaunch never loses elapsed time and paused time is never counted.

## History

Finished entries store an id, start timestamp, finish timestamp, and active duration:

- Ordered newest first and bounded to 500 entries.
- Grouped by local finish date with daily active totals.
- Survives panel close and app relaunch.
- Removable via a two-step **Clear history** action without affecting an active run.

## Native boundary

Stopwatch has no completion deadline and never requests or schedules macOS notifications (`UNUserNotificationCenter`).
