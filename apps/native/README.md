# Agent Halo (Native macOS AppKit)

Pure single-binary Rust/AppKit macOS menu-bar companion for official AI coding agents (**Codex**, **Antigravity**, **Claude Code**, and **Cursor**). No WebView, no Node runtime, and no local bridge helper.

## Requirements

- macOS 12.0 or newer (Apple silicon or Intel)
- Stable Rust toolchain (`cargo`, `rustc`, `rustfmt`, `clippy`) and Xcode Command Line Tools

## Verify

Run from the repository root:

```sh
apps/native/verify.sh roots
apps/native/verify.sh check
apps/native/verify.sh smoke
```

## Build and Install

```sh
pnpm desktop:build
pnpm desktop:install
```

`pnpm desktop:install` builds the signed `Agent Halo.app` (`com.mahirocoko.agent-halo`), replaces `/Applications/Agent Halo.app`, registers it with LaunchServices, and launches it.

## Included Surfaces

| Surface | Capabilities |
| --- | --- |
| **Focus** | Pomodoro timer, Stopwatch with history, and Movement Break (Squat / Overhead Reach via AVFoundation + Vision) with resizable cards |
| **Usage** | Quota & rate-limit tracking for Codex, Antigravity, Claude Code, and Cursor with cached snapshots, visibility toggles, and resizable cards |
| **Runtime** | Standalone macOS process discovery and CPU/memory pressure monitoring for official agent hosts |
| **Services** | Local listening port inventory, web frontend detection, and confirmed Stop/Force controls protecting official agent hosts |
| **Setup** | Camera & notification permissions, Halo Bot / Floating Pet preview and customization, Target display, Keep display/system awake (`On` / `Agent` / `Off`), automatic sleep at 15% or less on battery, optional one-shot Low-battery sleep, and Closed-lid test |
