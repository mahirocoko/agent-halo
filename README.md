# Agent Halo

A standalone, single-binary native **Rust + macOS AppKit** notch and menu-bar companion for official AI coding agents (**Codex**, **Antigravity**, **Claude Code**, and **Cursor**).

Zero WebView, zero Node runtime, and zero background bridge daemon.

## Surfaces

| Tab | What it does |
| --- | --- |
| **Focus** | Resizable 3-card board with **Pomodoro** timer, **Stopwatch** with session history, and **Movement Break** (Squat & Overhead Reach via on-device AVFoundation + Vision) |
| **Usage** | Quota & rate-limit dashboard for **Codex**, **Antigravity**, **Claude Code**, and **Cursor** with cached snapshots, provider visibility toggles, and resizable cards |
| **Runtime** | Standalone macOS (`libproc`) process discovery and CPU / memory pressure monitoring for official agent hosts |
| **Services** | Local listening port inventory, web frontend detection, and confirmed `Stop` / `Force kill` controls with fail-closed protection for official agent hosts |
| **Setup** | **Permissions** (Camera & Notifications), **Pet** (Halo Bot / Haloform loadout & passive Floating Pet preview), and **Display** (Target display, Keep display/system awake `On / Agent / Off`, Low-battery sleep, Closed-lid test) |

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
