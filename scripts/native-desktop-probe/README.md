# Native desktop probe

Run on macOS from the repository root with Node, RTK, Xcode command-line tools,
an offline Cargo dependency cache, and an active AppKit session.

```sh
rtk proxy node scripts/native-desktop-probe/prepare.mjs
rtk proxy node scripts/native-desktop-probe/run.mjs <directory printed by prepare.mjs>
```

Both commands write under the ignored `tests/native-baseline/test-results/`
directory. Prepare copies the current native workspace including local changes
and its embedded inputs. It runs the standard release packaging and signature
validation. Run derives a second release bundle by adding the measurement
driver and using inert camera and notification backends in the integrated
`--smoke` mode. The original bundle is static evidence. The derived bundle is
launched directly from its scratch path using a temporary profile and the
bundled Rust bridge on an ephemeral loopback port. The existing smoke mode uses
fake system panels and disallows power ownership, real integrations, and
Movement. The app places its own AppKit windows in the current GUI session.
The probe passes no capture path and uses no screen recording.

| Evidence | Method |
| --- | --- |
| Interaction sweep | Existing integrated smoke driver exercises Sessions detail, Stopwatch, Usage, Runtime, Services, Setup, passive Pet preview, and collapse. The driver inventories the app's process group at roughly 150 ms intervals. Both bundles retain the executable, resource and direct dynamic dependency inventories. |
| Idle | After an isolated synthetic working session appears, wait 5 seconds before collapsed idle and 5 seconds after mounting Sessions before open idle. The stock collector samples the process group's RSS and cumulative CPU 61 times at one-second intervals per state. The probe verifies the held AppKit state at both boundaries and checks process paths before and after each interval. The Rust supervisor and server count as two separate processes. |
| Readiness proxy | Start 20 fresh processes and profiles sequentially. On the driver's monotonic clock, measure spawn request to receipt of the first main-loop callback that confirms the collapsed notch is visible, unmounted and passive. OS caches stay warm across launches. The fixture can reach this point before bridge readiness. |
| AppKit update proxy | After both idle windows and a fresh collapse, alternate 100 unique AskUserQuestion and turn-start events for one conversation. Send each event after observing the prior event's ID and corresponding collapsed AppKit accessibility label, either Question or Working, with a deterministic delay of up to 99 ms to spread arrivals across projection ticks. For each event, the driver clock starts immediately before ending the HTTP `POST /ingest` request on the verified socket and stops when the matching AppKit marker reaches stdout. The interval includes loopback I/O, projection and marker delivery. |

The idle seed and each timed event use a fresh, single-use IPv4 TCP connection
to `127.0.0.1:<fixture port>`. Before sending HTTP bytes the driver verifies the
server-side `ESTABLISHED` endpoint, including the client's ephemeral port,
against the bundled Rust server PID. It rechecks the server and supervisor
process group, parent PIDs, start times and executable paths. The HTTP request
uses that exact socket. An ownership failure or a stale socket aborts the
request. Connection setup and verification are outside the timed interval.

`candidate.json` and `instrumented-source.json` record sorted source paths,
executable flags and SHA-256 digests. The scratch tree retains the compiled
sources and original copies of files changed by instrumentation. Bundle manifests
hash every packaged file and include linked dependencies. Each run retains app
stdout, stderr, owned-group records and raw timing samples. The idle summary uses
the baseline harness with all presentation arrays empty. A failed interaction
sweep still permits the independent measurements to finish. The command then
exits nonzero and retains the sweep failure and any collected measurements.

The shared host, fake system backends and one synthetic session bound the idle
measurements. The process inventory covers the directly attributable process
group and static linkage, with detached XPC and between-sample processes outside
coverage. Startup readiness and AppKit label updates are proxies for separate
presentation measurements. Legacy comparison, production workload, first
presented frame and compositor frame cadence remain open.
