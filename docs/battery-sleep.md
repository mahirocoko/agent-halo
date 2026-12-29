# Battery sleep contract

Agent Halo requests macOS system sleep at **15% or less on battery** while running. **Setup → Display** also offers an optional **Low-battery sleep** rule that can request sleep earlier.

## Behavior

- The critical floor applies on launch, on battery-level changes, and when unplugging at a low charge. It applies in **On**, **Agent**, **Off**, **Timed Stay Awake**, and **Keep awake with lid closed**. A request or sleep during lid restoration satisfies the floor for the current low-charge episode, including across app relaunches. A confirmed reading above 15% rearms it. Halo can use a higher charge it sees on relaunch, while a recharge and discharge that both happen with Halo closed can go unobserved.
- Both rules require a confirmed reading on battery power. AC power and unavailable readings do not trigger a request.
- The optional rule defaults to Off with a saved **10%** threshold. While Off, enter a whole percentage from **1–100%**. When armed, this rule requests sleep once while on battery **strictly below** the saved threshold, including immediately on arm. If the critical floor already handled the current episode, Setup shows that the newly armed rule waits for a confirmed charge above 15%. Choose **17% or higher** to request sleep earlier than the critical floor.
- The optional rule durably saves Off before triggering. If that write fails, the optional request is skipped and Setup shows the error. The critical floor can still request sleep. If the native sleep request fails, Setup reports the error and the critical floor waits for a confirmed recovery above 15% before another attempt.

## Native macOS implementation

- `halo-power` stores the optional rule in `power/battery-sleep-preference.json` under `~/Library/Application Support/com.mahirocoko.agent-halo/`. IOKit power monitoring runs for the lifetime of the power controller, including when the optional rule is Off. If the run-loop source cannot be created, the controller polls on the main queue.
- Sleep execution uses trusted IOKit `IOPMSleepSystem`. A per-account owner lock prevents duplicate Agent Halo instances from running conflicting monitors.
- When [closed-lid keep-awake](closed-lid-test.md) is active, either trigger revokes the lease and waits for normal sleep to be restored. Halo checks power again and uses the system sleep timestamp or the elapsed difference between macOS clocks that include and exclude sleep. If neither provides evidence after three retries, Halo uses the fresh power reading. With normal sleep already available, missing sleep evidence does not delay a new request.
- Halo journals the critical episode separately in the local `power/critical-battery-episode.json` runtime file. It records a pending request before calling macOS and records completion after the call returns. After an interrupted request, Halo retries if it still sees critical battery power without evidence that the Mac already slept. A process exit just after macOS accepts the request can leave acceptance unobservable. Settings export and import do not carry this state. If Halo cannot write the file, it reports the error and still enforces the critical floor for the running process.
- On Macs without a battery or when a reading is unavailable, Setup reports that the battery status is unavailable.

## Verification

- `cargo test --locked --manifest-path apps/native/crates/halo-power/Cargo.toml` exercises startup, charge changes, awake modes, one-shot persistence, and closed-lid restoration with fake power and sleep dependencies.
- Actual hardware sleep at the threshold remains a supervised hardware verification step.
