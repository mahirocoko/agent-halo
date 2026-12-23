# Battery sleep contract

Agent Halo includes an optional one-shot **Low-battery sleep** safeguard inside **Setup → Display** (`halo-power` + `halo-setup`).

## Behavior

- **Default:** Off, with a **10%** threshold.
- **Threshold:** native-persisted whole percentage from **1–100%**, editable only while Off. Editing alone never arms monitoring or triggers sleep; invalid drafts cannot arm.
- **Trigger:** when armed, triggers macOS system sleep strictly when:
  1. The Mac is on **battery power** (not AC/external power).
  2. Battery charge is strictly **below** the saved threshold (`percentage < thresholdPercent`).
- **Already-low on arm:** arming while already on battery below the threshold triggers sleep immediately.
- **One-shot disarm:** before calling native sleep, `halo-power` durably writes `armed: false` to disk. If disk persistence fails, sleep is aborted to prevent repeat sleep loops on wake.
- **Sleep failure:** state stays disarmed with a visible error message; rearming requires explicit user action.

## Native macOS implementation

- `halo-power` owns durable persistence (`battery-sleep-preference.json` under `~/Library/Application Support/com.mahirocoko.agent-halo/`) and IOKit power monitoring (`IOPSNotificationCreateRunLoopSource` attached to the main run loop while armed).
- Sleep execution uses trusted IOKit `IOPMSleepSystem`. A per-account owner lock prevents duplicate Agent Halo instances from running conflicting monitors.
- When [Keep awake with lid closed](closed-lid-test.md) is active alongside armed Low-battery sleep, dropping below the saved threshold on battery disarms first, revokes the closed-lid lease, waits for normal sleep restoration, and rechecks power/sleep timestamps before requesting sleep.
- On Macs without a battery (desktops) or unsupported environments, the control fails closed and reports unsupported.

## Verification

- `cargo test --locked --manifest-path apps/native/Cargo.toml -p halo-power` covers one-shot transitions, persistence-failure aborts, threshold bounds, and fake sleep dependencies.
- Actual hardware sleep at the threshold remains a supervised hardware verification step.
