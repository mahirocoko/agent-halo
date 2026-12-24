# Pomodoro contract

Agent Halo includes one local Pomodoro timer inside the **Focus** tab (`halo-focus` + `halo-focus-ui`). It is independent from Stopwatch (`docs/stopwatch.md`), Usage tracking, and Keep awake assertions. Pomodoro and Stopwatch may run simultaneously without sharing cycle or notification state.

## Cycle

- **Focus:** 25 minutes by default (customizable 1–120 minutes)
- **Short break:** 5 minutes by default (customizable 1–60 minutes)
- **Long break:** 15 minutes by default (customizable 1–120 minutes)
- **Long break cadence:** every 4 naturally completed Focus phases by default (customizable 2–12)
- The next phase is prepared on completion and waits for deliberate start (never auto-starts).
- Skipping Focus never increments completed Focus count.

## Interactive Time Tape & Progressive Disclosure

- While idle, dragging horizontally or scrolling on the warm-amber Time Tape (`draw_time_tape_dial`) scrubs the active phase's duration (`1–120m` for Focus/Long break, `1–60m` for Short break) with faded minute labels and alignment haptics (`NSHapticFeedbackManager`).
- A single-row action bar pairs the primary `Start` / `Pause` / `Resume` capsule with circular `Restart` (hidden when fresh) and `Skip` icon buttons, plus a circular `Settings` gear icon and bottom cycle footer (`Reset progress` hidden when already fresh at `0`).
- **Stopwatch** hides `Finish`, `Discard`, `Clear history`, and the `Ready` badge when idle/empty; **Move** groups `Squat · 10x`, `Reach · 10x`, and `Show Pet` tightly inside the compact `332pt` Focus surface.

## Persistence and reconciliation

State and custom settings are persisted durably in `~/Library/Application Support/com.mahirocoko.agent-halo/state.json` via `halo-core`. A running phase stores an absolute `endsAt` Unix timestamp so remaining time is derived from wall-clock time across sleep, suspend, and relaunch.

- Editing durations updates an idle phase immediately without mutating a running or paused countdown.
- **Restart** resets only the current phase while keeping cycle progress.
- Confirmed **Reset all** stops the cycle, returns to idle Focus with zero completed sessions, clears pending completion state, and preserves custom durations.
- On overdue recovery after sleep or relaunch, the phase transitions once without replaying stale Pet summons.

## Collapsed-notch precedence

1. Active, paused, or recently completed Pomodoro
2. Active or paused Stopwatch
3. Active ephemeral **Timed Stay Awake** override (`Awake · <remaining>`)
4. Active working official agent host(s) (`Working · <host>` or `<count> active`)
5. Idle (clean hidden wings)

When both Pomodoro and Stopwatch run together, Pomodoro remains the primary countdown and Stopwatch elapsed time appears as secondary context.

## macOS notifications

Starting a phase schedules one silent, non-repeating local notification via `UNUserNotificationCenter` (`halo-notify`), requesting alert permission only when needed (never sound, badge, or critical alerts).

- When Completion Pet is disabled, the notification fires at the exact deadline.
- When Completion Pet is enabled, the notification is scheduled 5 seconds past the deadline as a fallback; a successful Pet summon inside the 3-second handoff window cancels it cleanly.
- Pause, Restart, Reset all, and Skip cancel the `agent-halo.pomodoro` request under a monotonic revision guard. Permission denial never blocks local countdown or Pet completion.
