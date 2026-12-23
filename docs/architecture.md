# Agent Halo Architecture

## Goal

Agent Halo is a standalone, single-binary native **Rust + macOS AppKit** companion for official AI coding agents (**Codex**, **Antigravity**, **Claude Code**, and **Cursor**). It lives in the MacBook hardware notch and menu bar with zero WebView, zero Node runtime, and zero background bridge daemon.

## Architecture Overview

```text
macOS System & Local Sources
  ├─ libproc process inventory      (official agent discovery & CPU/memory sampling)
  ├─ lsof / loopback HTTP probes    (local listening services & web frontends)
  ├─ Official provider auth/CLIs    (Codex, Antigravity, Claude Code, Cursor quotas)
  ├─ AVFoundation + Vision          (on-device Movement Break pose tracking)
  ├─ UserNotifications              (Pomodoro completion alerts)
  └─ IOKit power assertions         (Keep awake On/Agent/Off, low-battery sleep, lid test)
                │
                ▼
     halo-app (single Mach-O binary, LSUIElement=true)
       ├─ halo-platform   Display geometry, hardware-notch metrics, NSPanel window
       ├─ halo-ui         Notch shell chrome, header tabs, ambient wings, route host
       ├─ halo-focus-ui   Focus board (Pomodoro, Stopwatch, Move) + halo-focus
       ├─ halo-system-ui  Usage, Runtime, and Services boards + halo-system
       ├─ halo-setup      Setup board (Permissions, Pet, Display) + halo-store
       ├─ halo-companion  Passive Floating Pet window + halo-pet + halo-movement
       └─ halo-power      Display/system awake, low-battery sleep, closed-lid test
```

## Core Boundaries

- **Main-thread AppKit discipline**: All `NSView`, `NSWindow`, `NSPanel`, `NSButton`, `NSImage`, and `NSTimer` mutations stay on the main thread (`MainThreadMarker`). Blocking OS calls (`libproc`, HTTP probes, provider CLI/API reads, disk writes) execute on background threads and deliver results via bounded channels.
- **Standalone Official-Host Discovery (`halo-system`)**:
  - `discover_official_agent_hosts()` scans current-UID processes on macOS for Codex, Claude Code, Cursor, and Antigravity (`agy` / `antigravity-acp`).
  - Nested Electron helpers (`.app/Contents/Frameworks/`, `" helper"`) and retired tools (`Herdr`, `Letta`, `Pi`) are excluded.
  - Process identity (`PROC_PIDTBSDINFO` `pbi_pid`, `pbi_uid`, `start_time_ms`) is re-verified after reading `proc_pidpath`, `cwd`, and `rusage` to defend against PID reuse.
  - Discovery returns `Option<Vec<DiscoveredAgentHost>>` and fails closed (`None`) on `scan_pids` failure or host-cap overflow.
- **Fail-Closed Services Protection (`halo-app` + `halo-system`)**:
  - `ServiceAccess::replace_session_hosts` atomically updates protected host identities, generation counter, and trust flag under one mutex lock.
  - When discovery fails closed (`None`), trust is revoked immediately and `Services` refuses destructive `Stop` / `Force kill` actions.
- **CPU-Gated Agent Awake (`halo-app` + `halo-power`)**:
  - `KeepAwakeMode::Agent` and Pet `Working` state evaluate cross-poll CPU% deltas (`>= 5%` CLI, `>= 15%` GUI app) so idle desktop apps (`Cursor.app`, `Claude.app`, `Antigravity.app`, `Codex.app`) do not block macOS sleep indefinitely.
- **Private Local Storage (`halo-store` + `halo-app`)**:
  - Persisted settings, focus state, and bounded provider usage caches live under `~/Library/Application Support/com.mahirocoko.agent-halo/` with `0700`/`0600` permissions, atomic temp-file replacement, and symlink rejection (`O_NOFOLLOW`).
- **Floating Pet & Movement Break (`halo-companion` + `halo-pet` + `halo-movement`)**:
  - Dedicated `NonactivatingPanel` renders Halo Bot / Haloform sprites embedded under `apps/native/resources/mascots/agent-halo-roster/`.
  - Movement Break camera capture is strictly opt-in (after explicit Squat or Overhead Reach selection), ephemeral, on-device, and never recorded or uploaded.

## Domain Contracts

- [docs/design-system.md](design-system.md) — shared native AppKit visual tokens, primitives, and surface layout rules
- [docs/pomodoro.md](pomodoro.md) & [docs/stopwatch.md](stopwatch.md) — Focus timer contracts
- [docs/pet.md](pet.md) & [docs/movement-break.md](movement-break.md) — Floating Pet and Movement Break pose tracking
- [docs/runtime-monitor.md](runtime-monitor.md) — Runtime sampling and pressure heuristics
- [docs/keep-display-awake.md](keep-display-awake.md), [docs/battery-sleep.md](battery-sleep.md), & [docs/closed-lid-test.md](closed-lid-test.md) — macOS power management
