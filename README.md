# Agent Halo

A standalone, single-binary native **Rust + macOS AppKit** notch and menu-bar companion for official AI coding agents (**Codex**, **Antigravity**, **Claude Code**, and **Cursor**).

Zero WebView, zero Node runtime, and zero background bridge daemon.

## Surfaces

| Tab | What it does |
| --- | --- |
| **Focus** | Compact `332pt` resizable 3-card board with interactive scrubbable **Time Tape Pomodoro** (`1–120m` drag/scroll + haptics), progressive-disclosure **Stopwatch** with history, and compact **Movement Break** (`Squat` & `Overhead Reach` via on-device AVFoundation + Vision) |
| **Usage** | Compact `292pt` quota & rate-limit ring deck for **Codex**, **Antigravity**, **Claude Code**, and **Cursor** with Quota Pace Bars, click-to-detail view, zero-scroll horizontal Settings, and offline local **AI Receipt** (`[ Quota | Receipt ]`) |
| **Runtime** | Standalone macOS (`libproc`) process discovery and CPU / memory pressure monitoring for official agent hosts, feeding priority **Ambient Live Wings** when collapsed |
| **Services** | Local listening port inventory, web frontend detection, and confirmed `Stop` / `Force kill` controls with fail-closed protection for official agent hosts |
| **Setup** | **Permissions** (Camera & Notifications), **Pet** (Halo Bot / Haloform loadout & passive Floating Pet preview), and **Display** (Target display, lean **OLED Black** default with Low Power Mode / Reduce Transparency fallback, Keep display/system awake `On / Agent / Off`, ephemeral **Timed Stay Awake** `30m / 1h / 2h`, automatic sleep at 15% or less on battery, optional one-shot Low-battery sleep, Closed-lid test, and opt-in **File Tray** toggle) |
| **Tray** | Opt-in (`agent-halo.file-tray-enabled`, default off) `240pt` Notch File Tray for drag-in staging, drag-out to apps, `Copy Path`, `Copy All Paths`, and background `Zip to Desktop` |

## Requirements

- macOS 12.0+ (Apple Silicon or Intel)
- Stable Rust toolchain (`cargo`, `rustc`, `rustfmt`, `clippy`) + Xcode Command Line Tools
- Node.js 22+ and `pnpm` (used only by the lightweight install wrapper `scripts/install-desktop.mjs`)

## Build & Install

```bash
# Build signed Agent Halo.app under apps/native/target/
pnpm desktop:build

# Build, replace /Applications/Agent Halo.app, register with LaunchServices, and launch
pnpm desktop:install
```

## Verify

```bash
# Format check, locked compile, and unit tests across all 11 native Cargo roots
pnpm check

# Integrated AppKit smoke test + fresh-process persistence verification
pnpm test:smoke

# Strict Clippy on the main app workspace
cargo clippy --locked --manifest-path apps/native/Cargo.toml --workspace --all-targets -- -D warnings
```

## Architecture & Docs

- [apps/native/README.md](apps/native/README.md) — native workspace layout, packaging, and crate checks
- [docs/project-overview.md](docs/project-overview.md) — runtime boundaries and crate graph
- [docs/design-system.md](docs/design-system.md) — native AppKit design tokens, shared primitives, and visual guidelines
- [docs/development-commands.md](docs/development-commands.md) — full command reference
- [docs/file-organization.md](docs/file-organization.md) — directory and crate ownership
- [docs/best-practices.md](docs/best-practices.md) — AppKit safety, persistence, and process-control rules
