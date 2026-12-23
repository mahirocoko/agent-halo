# Native migration baseline

The legacy comparison point is Agent Halo 0.1.26 at `7420211d00fdea70c83a4acdb733d28997bb3b28`. The capture covers the browser demo, the existing protocol-v2 TypeScript projection, and the standalone bridge benchmark. Native desktop metrics remain open.

## Reproduce

Run from the repository root with the pinned pnpm version and Chrome available to the existing Playwright harness.

```sh
rtk proxy git rev-parse HEAD
rtk proxy pnpm check
rtk proxy pnpm test:hooks
rtk proxy pnpm test:demo
rtk proxy pnpm test:performance
rtk proxy pnpm exec node scripts/native-baseline/capture.mjs
```

When other work adds untracked demo specs, select the same legacy suite from the tracked paths.

```sh
rtk proxy git ls-files -z -- 'apps/desktop/tests/*.spec.ts' |
  rtk proxy xargs -0 rtk proxy env CI=1 pnpm test:demo --reporter=dot
```

If the performance chain stops at the session budget, the bridge check can run independently with `rtk proxy pnpm exec node scripts/benchmark-bridge.mjs --events=5000 --assert`. The capture script archives the pinned revision into private scratch, checks the installed pnpm virtual store against the archived lockfile, runs both replay assertions, and writes PNGs and a SHA-256 manifest under a fresh ignored `tests/native-baseline/test-results/native-baseline-capture-*/` directory. It starts its own strict-port loopback Vite server and opens a fresh headless Chrome context. The browser tests block requests outside that server and reject camera acquisition.

The screenshots use the existing demo UI and selectors. The harness substitutes fixture names, paths, workspace labels and service titles in memory before rendering. It fixes the date, viewport, locale, timezone and reduced-motion preference. The pixel reference is tied to the reported browser and host fonts. The manifest identifies the worktree candidate by hashing the ordered JSON array of repository-relative paths and per-file SHA-256 values. The camera-off views cover the chooser and exercise shells. Across two captures on this host, 17 PNGs matched byte for byte and the other three differed by at most five pixels each. These figures cover the earlier wide capture. The current capture adds eight narrow views at 320 CSS pixels. Native camera feed, display geometry, permissions, motion and filesystem persistence need separate native evidence.

## Observed results

Apple Silicon, macOS 27.2.1, Node 24.22.1 and pnpm 10.33.0. The full demo used the existing Playwright config and its default six workers.

| Check | Result |
| --- | --- |
| `pnpm check` | Passed repository and desktop TypeScript checks. |
| `pnpm test:hooks` | 9 passed, 0 failed. |
| `pnpm test:demo` | 208 passed, 1 failed. `demo-dismiss.spec.ts` timed out waiting for “Waiting for Letta Code”. An isolated rerun of that file with one worker passed all 3 tests. Later full reruns were interrupted by a demo-server shutdown and changes to legacy source in the shared checkout. |
| Production web bundle | Passed both runs. Core dist 588,778 bytes, JavaScript gzip 109,558 bytes, CSS gzip 17,391 bytes. |
| Session benchmark | Merge p95 2.90 ms on the first run exceeded its 2.50 ms budget. The full rerun passed with merge/summary/group p95 of 1.60/0.20/1.00 ms. |
| Phase 0 capture | The archived capture passed all 12 tests in headless Chrome 159.0.8154.113, with 28 synthetic PNGs across wide, narrow and companion viewports. |
| Standalone bridge, 5,000 events | Independent run passed at 20,054 events/s and 18.77 ms ready. The full performance rerun passed at 29,897 events/s and 15.34 ms ready. Both wrote 2,504,421 bytes to a temporary-home log. |

Standalone timing measures bridge readiness. Native app timing uses the separate launch-to-paint method below.

## Visual and interaction inventory

| Surface | Captured states | Behavior to carry forward |
| --- | --- | --- |
| Notch | Collapsed with active sessions | Keyboard/hover open, Escape/close and focus return, truthful status wings and timer context, selected screen with Primary fallback. |
| Sessions | Grouped overview and session detail | Distinct active/done/inactive rows, workspace grouping, sticky completion, bounded recent events, guarded local clear, exact Herdr focus with Ghostty fallback, Pi task status under its owning Main session. |
| Focus | Pomodoro, Stopwatch and Move on one board plus timer settings | Independent timers and their pause/resume/reset flows, custom phases, history/save/discard, silent notifications and exact exercise launch. |
| Usage | Four-card board and full settings page | Provider visibility and card widths across remount/reload, refresh and last-good status, quota/reset preferences, keyboard resizing, layout reset and narrow stacking. |
| Runtime | Process overview and detail board | Read-only CPU/RAM sampling, shared host attribution, unavailable and ended states, refresh and live-status reconciliation. |
| Services | Listener board and expanded service details | Web evidence versus other listeners, guarded browser-open, disclose exact identity, confirm stop and revalidate before force, protect bridge/OS listeners. |
| Setup | Connection, Pet, Display | Diagnostics and explicit provider hook setup, Pet/preview/size controls, display and system On/Agent/Off, battery sleep and guarded closed-lid behavior, target display selection. |
| Pet | Completion, completion actions, manual actions and setup preview | Separate passive surface, validated projection/navigation, Start break/Later/Close and notification handoff, manual companion until Hide, dismiss-only preview. |
| Movement | Chooser and Squat/Reach with camera off | Explicit exercise selection and camera permission, one local stream, pose tracking and reps, finish/cancel cleanup, independent manual movement and optional Focus completion handoff. |

The desktop parity pass should exercise persisted preferences and card layouts as A → B → panel unmount/remount → B, then relaunch the installed native app with the same fixture profile. Browser captures cover a 1100 × 800 main viewport, a 320 × 700 narrow main viewport and the small Pet and Movement viewports. The narrow set includes notch, Sessions, detail, Focus, Usage, Runtime, Services and Setup.

## Storage and integration inventory

| Owner | Legacy location or keys | Compatibility surface |
| --- | --- | --- |
| Session history | WebView localStorage `agent-halo.session-events`, `agent-halo.dismissed-sessions`, `agent-halo.deleted-sessions` | Registry is keyed by conversation and keeps 32 activity events plus one Pi task snapshot. Preserve default-lane normalization and separate local dismiss/delete tombstones. |
| Runtime liveness | `agent-halo.runtime-ended-identities` | Schema v1, bounded PID/start/conversation tombstones. Missing or reused PID makes working/attention inactive for that exact identity. |
| Focus | `agent-halo.pomodoro`, `agent-halo.pomodoro-settings`, `agent-halo.stopwatch`, `agent-halo.stopwatch-history` | Retain active timing and deadlines, configured durations and bounded local history. The main renderer owns notification scheduling and completion. |
| Usage | `agent-halo.usage-settings`, `agent-halo.usage-visibility.v1`, `agent-halo.usage-layout.v1`, `agent-halo.usage-snapshots.v1` | Retain configuration and last-good cache semantics. Provider reads and credentials stay native. |
| Other stored card layouts | `agent-halo.session-detail-layout.v1`, `agent-halo.focus-layout.v1`, `agent-halo.runtime-layout.v1`, `agent-halo.services-layout.v1`, `agent-halo.setup-layout.v1` | Preserve validated relative ratios and reset behavior where stored. |
| Pet and Move | `agent-halo.pet` with legacy `agent-halo.mascot`, `agent-halo.halo-bot-loadout`, `agent-halo.pet-motion-map`, `agent-halo.completion-pet-enabled`, `agent-halo.completion-pet-size`, `agent-halo.movement-break-enabled` | Preserve normalization, defaults and motion overrides. Native Pet position is separate from the in-memory summon/projection. |
| Keep awake | `agent-halo.keep-awake-mode`, `agent-halo.system-keep-awake-mode`, legacy `agent-halo.keep-awake-while-working` | Preserve independent display/system modes and the legacy display migration. |
| Tauri app configuration | `display-preference.json`, `pet-window-state.json`, `battery-sleep-preference.json`, `battery-power-owner.lock` | Native display identity/fallback, Pet position and battery setting. The power-owner file coordinates exclusive ownership. |
| Bridge and mod | `~/.letta/mods/agent-halo.config.json`, `agent-halo.events.ndjson`, `agent-halo.ingest-token` | Preserve loopback-only ownership and endpoints, NDJSON v2, configured log and trusted runtime metadata boundary. Token contents stay in the owning local installation. |
| Provider producers | Installed Letta mod/relay and configured AGY, Cursor and Codex hooks, plus the optional Pi extension | Preserve lifecycle fan-in, adapter ownership, and independently managed provider configuration. Task snapshots belong to Pi Main. |
| Usage publication and service configuration | Sanitized `cursor.json` under `~/.letta/mods/mahiro-usage/` or the configured absolute cache directory, plus `~/.config/agent-halo/local-web-frontends.v1.json` | Keep the successful Cursor read/publication contract and explicit frontend registry. Exclude credentials, raw provider payloads and account metadata from migration fixtures. |

These are migration inventory entries. This capture uses no live values from those stores.

## Rust replay contract

`tests/native-baseline/replay-input.json` is the language-neutral input. It contains literal protocol-v2 envelopes for Letta, AGY, Cursor, Codex and Pi. All IDs, times, paths, hosts and event details are fixtures. Each checkpoint holds a UTC time, event IDs in delivery order and any simulated native sample outcomes. `projection-expected.json` records the actual legacy reducer, registry, session and liveness-selector results for those inputs. Its registry values are newest-first activity IDs followed by the Pi snapshot ID when present. Workspace group ordering and primary session IDs are part of the expected result. Ended identity strings have the form `pid:startMs:conversationId`.

The cases cover interleaved provider activity, question and approval attention, continuation, legacy and current completion, provider error, Pi task snapshot retention and abort projection, normalization of legacy default IDs, an unscoped event, PID reuse with a new start time, unavailable native samples, duplicate/older events and timeout boundaries. Attention remains pending across the generic age threshold. Synthetic PID samples supply missing/reused outcomes to the TypeScript liveness projection.

`reconnect-expected.json` is produced by mounting the original presence hook with controlled snapshot promises and EventSource signals. An SSE event received during snapshot fetch keeps live presence/recent precedence while the snapshot merges into session history. Reopen recovers missed events, duplicate snapshot IDs remain deduplicated in history, and malformed JSON reports an error without changing the last valid projection. The controlled transport exercises callback ordering and state, with browser retry timing, TCP and server restart behavior outside this fixture.

Regenerate JSON only when intentionally recapturing the legacy contract from a clean checkout at the pinned commit. Verify that the selected test port is unoccupied before running these commands.

```sh
rtk proxy env NATIVE_BASELINE_PORT=47623 NATIVE_BASELINE_UPDATE=1 pnpm exec playwright test --config tests/native-baseline/playwright.config.ts replay.spec.ts
rtk proxy env NATIVE_BASELINE_PORT=47623 pnpm exec playwright test --config tests/native-baseline/playwright.config.ts replay.spec.ts
```

## Native performance gates

Use matched release builds, hardware, display refresh rate, power mode and synthetic profile. Separate collapsed idle, panel-open idle and the exercised transition workload. Record the build hashes, sample counts and process inclusion for both runs. Keep a synthetic bridge/profile isolated from the installed app, with matched standalone bridge ownership where the legacy desktop owns the Node fallback.

| Gate | Measurement |
| --- | --- |
| At least 40% RSS reduction | Compare median summed RSS across 61 samples at one-second intervals after warmup in collapsed idle. Include each desktop-owned process once, including attributable WebKit helpers and an app-owned bridge. Require native median ≤ 0.60 × legacy median. |
| Idle CPU < 0.5% | Use total attributable CPU-time delta divided by elapsed wall time on a one-core scale over the same idle interval. Sample both collapsed and panel-open idle and evaluate each separately. |
| Startup < 500 ms | Take 20 cold process launches with the same fixture profile. Record process launch to first usable collapsed-notch paint using a shared monotonic clock. Require p95 < 500 ms. |
| Event to UI p95 < 50 ms | Replay 100 state-changing synthetic events with unique IDs after warmup. Measure local ingress to first presented UI frame carrying the event's state using an instrumented monotonic timestamp. |
| 60 fps | Trace panel open/close, tab changes, Pet motion and Movement transitions. Each scenario needs at least 60 presented intervals and one second of active trace, summed across clips with at least five presented frames each on a 59.9–60.1 Hz display. Require at least 59.9 measured frames/s per scenario, zero missed refreshes and no frame intervals outside the display period ±0.5 ms. |
| Zero WebView/Node desktop | Inspect release link dependencies, bundle contents and app-owned processes through launch and the interaction sweep. Require zero WebView surfaces or helpers and zero Node runtimes or owned Node bridge processes. Externally owned provider integrations stay outside this desktop process count. |

## Isolated macOS measurement

Run the standalone probe on macOS with the pinned workspace dependencies and an offline Cargo cache. It builds the Rust bridge from copied package sources with the lockfile and runs both bridges from private scratch. The legacy process gets a synthetic home and the native process gets an explicit synthetic mod directory. Each uses a fresh loopback port, and the driver waits for the child it spawned to announce binding before sending fixture events.

```sh
rtk proxy pnpm exec node scripts/native-baseline/bridge-probe.mjs
rtk proxy pnpm exec node --test tests/native-baseline/desktop-evidence.test.mjs
```

The standalone run records five starts to the process readiness line, 11 one-second idle process samples after the event workload, and 100 correlated driver POST-to-SSE deliveries. The report includes the pinned legacy Git tree and archive hashes, native source inventory and executable hash. Bridge-only evidence collected on Apple Silicon macOS 27.2.1 is shown below.

| Owned bridge | Run | Median RSS | Idle CPU, one core | Startup to ready p50 | POST-to-SSE p95 |
| --- | --- | ---: | ---: | ---: | ---: |
| Node at `7420211` | First | 41,392 KiB | 0.10% | 123.25 ms | 15.18 ms |
| Rust release bridge | First | 2,016 KiB | 0.00% at `ps` resolution | 4.67 ms | 1.88 ms |
| Node at `7420211` | Repeat | 48,336 KiB | 0.10% | 98.11 ms | 20.03 ms |
| Rust release bridge | Repeat | 1,968 KiB | 0.00% at `ps` resolution | 4.17 ms | 21.45 ms |

Each bridge probe measured one owned process. Reports under `tests/native-baseline/test-results/` are `native-bridge-probe-hoXLbg/metrics.json` and `native-bridge-probe-rElQ27/metrics.json`. The first Rust start took 149.09 ms. The bridge transport p95 varied between repeats on this shared host. Bridge startup excludes renderer initialization, and SSE arrival measures transport. The app gates require separate desktop evidence.

### Desktop capture workflow

1. Prepare a checked-in legacy archive and fixture profiles with `rtk proxy pnpm exec node scripts/native-baseline/desktop-evidence.mjs prepare`. The private output includes the archive tree hash and synthetic replay input. Use the same clean snapshot of a disposable macOS GUI guest for both builds, with a fresh guest account, no provider credentials or hooks, and network access disabled for the benchmark. Build the pinned legacy archive and the chosen integrated native revision with locked dependencies before capturing. Keep the copied app bundles inside the synthetic fixture root and record their source and executable hashes. The pinned Tauri frontend and its native bridge use 47621 inside that guest. A native fixture driver can use its own loopback port. A scratch `HOME` on the host cannot guarantee detached macOS Keychain, WebView storage or GUI state.
2. Launch only the fixture build in its own process group in the guest. For collapsed idle and then panel-open idle, pass a JSON request with `isolatedFixture: true`, the group leader `pid`, absolute `fixtureRoot` and `binary` paths, and `attributedHelpers` as an array of PIDs. Include a WebKit XPC helper only when the guest trace ties it to this exact fixture, and pass an empty array when all owned processes are in the group. `rtk proxy pnpm exec node scripts/native-baseline/desktop-evidence.mjs collect-idle request.json` prints 61 timestamped RSS and cumulative CPU samples. It uses macOS `proc_pidpath` through system Python 3 to verify the root executable, includes the owned process group and any declared fixture helpers once, and rejects changes in member identity or CPU counter resets.
3. Record the app's launch and the first usable presented frame with the App Launch instrument or equivalent presentation trace. Drive the panel, tabs, Pet motion and Movement transitions from the guest fixture. Instruments on this host has the App Launch and Animation Hitches templates. Keep only normalized timestamp records from the synthetic app and its attributed compositor events. Use a shared monotonic clock for launch, ingress and frame markers. Correlate each state-changing event ID with the first presented frame carrying it. Widget updates, SSE receipt, animation callbacks and compositor presentation are distinct measurements.
4. Assemble one JSON file per build. Include `schemaVersion: 1`, `build` as `legacy` or `native`, the legacy `commit`, `sourceSha256`, `binarySha256`, `isolatedFixture: true`, and the same synthetic `comparisonKey` describing hardware, refresh, workload and profile. Put the idle arrays under `idle.collapsed` and `idle.panel`, launch pairs under `startups` as `{startMs, presentMs}`, and event pairs under `events` with an additional unique `id` beginning `fixture-`. Put presentation timestamps under `animations` as `{scenario, refreshHz, framesMs}` with scenarios `panel-toggle`, `tab-change`, `pet-motion` and `movement-transition`. Use a single timebase within each launch or trace. Empty sample arrays leave their gate open.
5. Run `rtk proxy pnpm exec node scripts/native-baseline/desktop-evidence.mjs compare legacy.json native.json`. The summarizer computes matched RSS ratio, one-core CPU, launch and event p95, and frame intervals and missed refreshes. The `summarize` command processes a single build. Inspect release link dependencies and the guest's trace process inventory separately for the WebView/Node gate.

Keep repeated transitions as separate active clips in `animations`. Every submitted clip must report a display refresh rate in the inclusive 59.9–60.1 Hz range. The summarizer rejects the submission if any clip is outside that range, even when the other clips provide complete nominal coverage. The summarizer adds intervals and elapsed time within each clip, so idle gaps between repetitions do not count toward coverage. Incomplete coverage leaves the gate open. The 59.9 frames/s floor accommodates nominal 59.94 Hz displays. Export monotonic presentation timestamps at 0.1 ms resolution or finer. The 0.5 ms interval tolerance accommodates timestamp rounding and small refresh variation, and the same tolerance applies at the one-second coverage boundary. For an interval near two or more refresh periods, estimate missed refreshes by rounding down the interval plus tolerance to whole periods and subtracting one. The separate interval check also detects late presentation gaps shorter than a full missed refresh, including a sustained 20 ms cadence.

Desktop RSS, CPU, startup, event-to-paint and cadence remain unmeasured. The host is an active user session with no provisioned disposable macOS GUI guest. The legacy app fixes its bridge address and uses OS-managed WebView state and native power ownership. The integrated preview's synthetic backend isolates bridge/settings work but its AppKit smoke still presents and manipulates windows in the current GUI. The pinned desktop and integrated preview lack a common marker linking event IDs to compositor presentations. The probe ran no desktop app, used no provider configuration, and collected no display pixels.
