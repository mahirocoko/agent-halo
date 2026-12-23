# Agent Halo Agent Rules

## Project Reality

- Agent Halo is a standalone, single-binary native Rust / macOS AppKit menu-bar and notch companion (`Agent Halo.app`, bundle ID `com.mahirocoko.agent-halo`) for official AI coding agents: **Codex**, **Antigravity**, **Claude Code**, and **Cursor**.
- There is no WebView, no Tauri/React frontend, no Node runtime, and no local event bridge (`halo-bridge`). Retired integrations (`Herdr`, `Letta`, `Pi`) are unsupported.
- Start with `README.md`, `apps/native/README.md`, and `docs/` for product, architecture, design system, and domain context.
- Preserve local/generated state: `.agent-state/`, `.letta/`, `.cocoindex_code/`, and `target/` are ignored local state.
- Use `pnpm` only for root convenience scripts (`packageManager: pnpm@10.33.0`). Do not add npm/yarn lockfiles.
- After native UI or behavior changes, run the crate tests, strict Clippy, offscreen/smoke renders, and verify the installed `/Applications/Agent Halo.app` bundle before claiming persistence or live macOS behavior.
- For persisted UI settings or layouts (Usage visibility/widths, Focus card split, Setup preferences), verify the real `A → B → unmount/remount → B` and fresh-process reopen lifecycle (`halo-app --smoke`), not just in-memory state.
- Do not commit or push unless explicitly asked.

## Codebase Search

- Start with a known crate, symbol, or surface under `apps/native/crates/`. Use `rg --files` for paths and `rg` for exact strings/imports; read selected source before making behavior claims.
- Do not open suspected secret contents or local auth files during discovery.

## Validation Commands

- Full native workspace verification (fmt, locked check, tests across all 12 Cargo roots): `pnpm check` or `apps/native/verify.sh check`
- Integrated AppKit smoke & persistence relaunch test: `pnpm test:smoke` or `apps/native/verify.sh smoke`
- Strict Clippy on app workspace: `cargo clippy --locked --manifest-path apps/native/Cargo.toml --workspace --all-targets -- -D warnings`
- Offscreen shell regression render: `cargo run --locked --manifest-path apps/native/Cargo.toml --package halo-app --example render-shell`
- Build signed macOS bundle: `pnpm desktop:build` or `apps/native/packaging/preview.sh build`
- Build, replace, register, and launch `/Applications/Agent Halo.app`: `pnpm desktop:install`

## Docs Map

- `README.md` — product overview, surfaces, and quick install/verify commands
- `apps/native/README.md` — native crate structure, build, smoke, and bundle commands
- `docs/onboarding.md` — first-run setup and verification path
- `docs/project-overview.md` — native Rust/AppKit architecture and runtime boundaries
- `docs/development-commands.md` — verified Rust, Clippy, smoke, and bundle commands
- `docs/file-organization.md` — crate ownership and resource layout
- `docs/design-system.md` — native AppKit design system, tokens, shared primitives, and surface rules
- `docs/best-practices.md` — AppKit main-thread, persistence, process safety, and verification guidance
- `docs/commit-guide.md` — commit conventions and safety checks
- Domain contracts: `docs/architecture.md`, `docs/battery-sleep.md`, `docs/closed-lid-test.md`, `docs/keep-display-awake.md`, `docs/movement-break.md`, `docs/pet.md`, `docs/pomodoro.md`, `docs/runtime-monitor.md`, `docs/stopwatch.md`.
