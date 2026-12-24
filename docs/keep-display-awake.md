# Keep display and system awake

**Setup → Display** owns two independent persisted controls: **Keep display awake** and **Keep system awake**. Both are independent of Focus timers and Low-battery sleep.

Each control exposes an **On | Agent | Off** selector, with one active mode selected. Changing one control never changes the other.

- **On:** prevent the corresponding user-idle sleep continuously while Agent Halo is running.
- **Agent:** prevent the corresponding user-idle sleep while an active official agent host process is detected. Idle hosts and Focus tools do not hold the assertion.
- **Off:** follow normal macOS idle sleep settings for that assertion.

Display's fresh default is **Off**. System's fresh default is **Agent**, allowing background agent work to continue while the display sleeps. A system assertion does not keep the display lit; a display assertion may also influence system idle policy on macOS.

## Persistence

`halo-core` owns durable storage under `~/Library/Application Support/com.mahirocoko.agent-halo/state.json`, and `halo-setup` reads/updates controlled values without holding independent shadow truth across panel unmount/remount:

- Display stores `keepAwakeMode` (`on` | `agent` | `off`, default `off`).
- System stores `systemKeepAwakeMode` (`on` | `agent` | `off`, default `agent`).
- Malformed or missing values fail closed to safe defaults.

## Native lifetime

- Display assertion acquires/releases macOS `PreventUserIdleDisplaySleep` via IOKit (`halo-power`).
- System assertion independently acquires/releases macOS `PreventUserIdleSystemSleep` via IOKit (`halo-power`).
- **Timed Stay Awake** adds an ephemeral `30m / 1h / 2h` (+ `Cancel`) override in **Setup → Display** and a tray quick item (`Stay Awake 1 Hour` / `Cancel Timed Awake`) without mutating persisted `keepAwakeMode` or `systemKeepAwakeMode`. The override clears automatically on expiry or relaunch.
- When collapsed and idle with no active timers, mounted panels, or awake overrides, the main product `NSTimer` parks at `distantFuture` and uses coalesced main-queue wakeups (`dispatch_async_f`) plus adaptive timer tolerances (`1s` active timer, `5s` mounted Runtime/Services, `15s` collapsed `Agent` awake, `30s` collapsed Timed Stay Awake).
- App shutdown and state drop release both assertions cleanly; cleanup always attempts both releases even if one fails.
- Neither idle control uses `PreventSystemSleep`, `caffeinate`, lock bypass, or timer-specific assertions. By themselves they do not override manual sleep, lid-close sleep, screen locking, or Low-battery sleep. The separate [Keep awake with lid closed](closed-lid-test.md) switch applies a temporary machine-wide override without modifying either idle preference.

Implementation owners: `apps/native/crates/halo-core` (schema/persistence), `apps/native/crates/halo-power` (IOKit assertions), `apps/native/crates/halo-setup` (Setup → Display UI), and `apps/native/crates/halo-app` (lifecycle coordination).

## Verification

- `cargo test --locked --manifest-path apps/native/Cargo.toml -p halo-power -p halo-core -p halo-setup`
- `apps/native/verify.sh smoke` verifies `A → B → unmount/remount → B` and fresh-process persistence across Setup views.
