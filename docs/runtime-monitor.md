# Runtime Monitor & Services

Agent Halo exposes two native macOS system-observation tabs powered by `halo-runtime`, `halo-services`, and `halo-system-ui`:

- **Runtime** — read-only CPU and memory pressure monitoring for active official AI coding agent hosts (**Codex**, **Antigravity**, **Claude Code**, **Cursor**) and their bounded descendant subprocesses.
- **Services** — local TCP `LISTEN` port inventory, fail-closed web-frontend classification, and guarded current-user Stop/Force controls that protect official agent hosts and Agent Halo itself.

## Runtime Monitor contract

- Discovery runs standalone directly from native macOS process tables (`libproc`: `proc_listallpids`, `PROC_PIDTBSDINFO`, `PROC_PIDVNODEPATHINFO`, `proc_pid_rusage(RUSAGE_INFO_V4)`) with no external bridge daemon or provider hooks.
- Only official agent hosts (**Codex**, **Antigravity**, **Claude Code**, **Cursor**) are matched via strict process identity rules. Nested Electron helpers (`.app/Contents/Frameworks/`, `" helper"`) and retired tools are excluded.
- On Apple Silicon, `rusage_info_v4` user/system ticks are scaled via `mach_timebase_info` before computing delta CPU percentages over wall time (`100%` = one saturated logical core, matching Activity Monitor).
- Descendant traversal is bounded to 32 levels and 512 descendants per host; at most the 5 largest descendant names are surfaced (never full command-line arguments or environment variables).
- Runtime is strictly read-only and never kills, suspends, or signals host processes.
- Sampling runs on a 5-second cadence only while the Runtime tab is visible.

### Pressure levels

| Level | Current sample threshold |
| --- | --- |
| **Critical** | Host footprint ≥ 3 GiB, child footprint ≥ 3 GiB, or child CPU ≥ 250% |
| **High** | Host ≥ 1.5 GiB, children ≥ 1.5 GiB, child CPU ≥ 150%, or ≥ 20 descendants |
| **Elevated** | Host ≥ 1.2 GiB, children ≥ 768 MiB, child CPU ≥ 80%, or ≥ 10 descendants |
| **Normal** | Below observed thresholds |

## Services contract

- Enumerates local TCP `LISTEN` sockets via bounded `lsof` + `libproc` inspection (capped at 64 listeners, 256 KiB output cap, 1.5s budget).
- Paints the listener list immediately, then runs bounded parallel local HTTP anatomy probes (at most 8 concurrent, 120 ms per request, 8 KiB response cap) to classify web frontends without guessing from ports or process names.
- Groups rows without duplication into:
  1. **Detected web frontends** — strong browser-app HTML/Vite/Next/Nuxt evidence or explicit local registry match (`~/.config/agent-halo/local-web-frontends.v1.json`, fail-closed `0600` regular file, max 32 entries, expiry ≤ 15 min).
  2. **Agent services** — non-web listeners whose bounded parent ancestry matches a live official agent host (exact PID + start-time match within 2 seconds).
  3. **Other listeners** — remaining local HTTP/TCP services.
- Every HTTP listener exposes an **Open in browser** action validated to safe `http(s)` URLs.

### Guarded Stop / Force kill controls

- **Stop process** (`SIGTERM`) is available only when the listener has a nonzero start identity, all real/effective/saved UIDs match the current non-root user, and the process is not PID 1, Agent Halo or its ancestors, or a protected official agent host.
- Revalidates exact PID, start time, UID, bind address, and port immediately before signaling; never signals process groups.
- If the process remains alive and the exact listener stays open after the grace period, a short-lived one-shot **Force kill** (`SIGKILL`) confirmation becomes available and repeats full revalidation before signaling. If only the selected listener closed, Force kill is never unlocked.

## Privacy and verification

- All Runtime samples and Service inventories stay in local memory only; nothing is written to disk or sent over the network.
- Verify with `cargo test --locked --manifest-path apps/native/Cargo.toml -p halo-runtime -p halo-services -p halo-system-ui` and `apps/native/verify.sh check`.
