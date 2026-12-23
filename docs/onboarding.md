# Agent Halo Onboarding

## 1. Prerequisites

- macOS 12.0+ with Xcode Command Line Tools
- Stable Rust (`cargo`, `rustc`, `rustfmt`, `clippy`)
- Node.js 22+ and `pnpm` (for `pnpm desktop:install`)

## 2. First Verification Run

```bash
pnpm check
```

This runs `apps/native/verify.sh check` across all 11 native Cargo roots (`cargo fmt --check`, `cargo check --locked --all-targets`, and `cargo test --locked`).

## 3. Build & Install Locally

```bash
pnpm desktop:install
```

This compiles the release single-binary `halo-app`, packages and ad-hoc signs `Agent Halo.app` (`com.mahirocoko.agent-halo`), stops any prior instance, replaces `/Applications/Agent Halo.app`, registers it with LaunchServices, and launches it.

## 4. Where to Work

- **Shell & Navigation**: `apps/native/crates/halo-ui/src/`
- **App Wiring & Discovery**: `apps/native/crates/halo-app/src/`
- **Focus (Pomodoro, Stopwatch, Move)**: `apps/native/crates/halo-focus/` & `halo-focus-ui/`
- **Usage, Runtime, Services**: `apps/native/crates/halo-system/` & `halo-system-ui/`
- **Setup (Permissions, Pet, Display)**: `apps/native/crates/halo-setup/`
- **Floating Pet & Camera**: `apps/native/crates/halo-pet/`, `halo-companion/`, `halo-movement/`
- **Power Controls**: `apps/native/crates/halo-power/`
- **Design System & Visual Guidelines**: [docs/design-system.md](design-system.md)

## 5. Key Rules

- All AppKit mutations happen on the main thread (`MainThreadMarker`); blocking I/O, network requests, and `libproc` scans run on background worker threads and return via channels/callbacks.
- Never trust an incomplete process scan for `Services` Stop/Force controls (fail closed).
- Visually inspect rendered AppKit captures (`render-shell` / `render-smoke`) whenever UI layout, icons, or styling change.
