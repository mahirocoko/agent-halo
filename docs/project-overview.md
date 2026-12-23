# Project Overview

## Tech Stack

- **App / Runtime**: Pure native Rust (Edition 2024) + macOS AppKit via `objc2` / `objc2-app-kit` / `objc2-foundation`.
- **Packaging**: Single-binary macOS menu-bar accessory bundle (`Agent Halo.app`, `com.mahirocoko.agent-halo`, `LSUIElement = true`). No WebView, no Electron/Tauri, no Node runtime, no local bridge helper.
- **Vision / Camera**: On-device macOS `AVFoundation` + `Vision` (`halo-movement`) for opt-in Movement Break pose tracking.
- **Notifications**: Native `UserNotifications` (`halo-focus`) for Pomodoro completion alerts.
- **Power**: Native macOS `IOKit` power assertions, battery threshold sleep, and closed-lid test (`halo-power`).
- **Process & Quota Sampling**: Direct macOS `libproc` process discovery, listening port scanning, and local official provider readers (`halo-system`).
- **Persistence**: Atomic private JSON settings & bounded usage caches under `~/Library/Application Support/com.mahirocoko.agent-halo/` (`halo-store` + `halo-app`).

## Supported Official Providers & Hosts

- **Codex** (`codexHost`)
- **Antigravity** (`agyHost`)
- **Claude Code** (`claudeHost`)
- **Cursor** (`cursorHost`)

Retired third-party/legacy tools (`Herdr`, `Letta`, `Pi`) and legacy Tauri migration paths are removed.

## Crate Architecture

`apps/native/` contains 11 Cargo roots:

- **Workspace root (`apps/native/Cargo.toml`)**:
  - `halo-app`: macOS app lifecycle, menu-bar status item, notch shell wiring, background host polling, persistence writers, and AppKit smoke tests.
  - `halo-ui`: Notch shell chrome (`ShellView`), header navigation, collapsed ambient wings, and route mounting.
  - `halo-platform`: Display enumeration, hardware-notch geometry, and `NSPanel` positioning.
- **Standalone domain & UI crates (`apps/native/crates/*`)**:
  - `halo-focus` & `halo-focus-ui`: Pomodoro, Stopwatch, Movement Break cards, and resizable 3-card tray.
  - `halo-system` & `halo-system-ui`: Usage provider readers, `libproc` official-host discovery, local services scanner/controls, and the Usage / Runtime / Services panels.
  - `halo-setup`: Setup UI (`Permissions`, `Pet`, `Display`) and typed settings bindings.
  - `halo-pet` & `halo-companion`: Halo Bot / Haloform sprite composition and floating passive Pet window.
  - `halo-movement`: On-device camera & Vision pose detection.
  - `halo-power`: Display/system awake assertions (`On` / `Agent` / `Off`), low-battery sleep, and closed-lid test.
  - `halo-store`: Private locked JSON store with atomic writes.

## Runtime & Safety Boundaries

- **Fail-closed Services protection**: `discover_official_agent_hosts()` returns `Option<Vec<DiscoveredAgentHost>>`, re-verifies `PROC_PIDTBSDINFO` start times against PID reuse, and fails closed (`None`) on scan errors or cap overflow. `ServiceAccess::replace_session_hosts` atomically updates hosts, generation, and trust under one mutex lock.
- **CPU-gated Agent Awake**: `KeepAwakeMode::Agent` and Pet `Working` state measure cross-poll CPU% deltas (`>= 5%` CLI, `>= 15%` GUI app) so idle desktop apps (`Cursor.app`, `Claude.app`, `Antigravity.app`, `Codex.app`) do not block macOS idle sleep.
- **Local-first privacy**: All usage caches and settings are stored with `0600`/`0700` permissions and symlink protection (`O_NOFOLLOW`). Camera frames are ephemeral and never recorded or uploaded.
