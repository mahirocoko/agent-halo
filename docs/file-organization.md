# File Organization

## Repository Layout

```text
agent-halo/
├── apps/
│   └── native/
│       ├── Cargo.toml             # Top-level workspace (halo-app, halo-ui, halo-platform)
│       ├── Cargo.lock             # Locked dependency graph for top-level workspace
│       ├── verify.sh              # Multi-root fmt/check/test/smoke verifier
│       ├── packaging/             # Info.plist, agent-halo.icns, bundle/validate script
│       ├── resources/             # Embedded PNG icons, provider masks, and mascot sprites
│       │   ├── app-icon.png
│       │   ├── tray-icon.png
│       │   ├── provider-icons/    # codex.png, antigravity.png, claude.png, cursor.png
│       │   └── mascots/agent-halo-roster/
│       └── crates/
│           ├── halo-app/          # App entry, tray icon, product orchestration, smoke tests
│           ├── halo-ui/           # Notch shell view, header bar, ambient bar
│           ├── halo-platform/     # Display geometry & NSPanel window wrapper
│           ├── halo-focus/        # Pomodoro & Stopwatch domain logic
│           ├── halo-focus-ui/     # Focus surface (Pomodoro, Stopwatch, Move)
│           ├── halo-system/       # Usage readers, official-host discovery, local services
│           ├── halo-system-ui/    # Usage, Runtime, and Services surfaces
│           ├── halo-setup/        # Setup surface (Permissions, Pet, Display)
│           ├── halo-pet/          # Sprite composer & companion state machine
│           ├── halo-companion/    # Floating Pet AppKit window & Movement coordinator
│           ├── halo-movement/     # AVFoundation + Vision pose tracker
│           ├── halo-power/        # IOKit awake assertions, battery sleep, closed-lid test
│           └── halo-store/        # Locked atomic JSON settings store
├── scripts/
│   └── install-desktop.mjs        # Native build -> replace /Applications/Agent Halo.app -> launch
├── docs/                          # Architecture, design system, and domain docs
├── AGENTS.md                      # Repository agent rules
├── README.md                      # Project overview
└── package.json                   # Convenience pnpm scripts
```

## Ownership Rules

- **Domain vs UI separation**: Pure Rust domain/OS crates (`halo-focus`, `halo-system`, `halo-pet`, `halo-power`, `halo-store`, `halo-movement`) stay independent of AppKit views. UI crates (`halo-ui`, `halo-focus-ui`, `halo-system-ui`, `halo-setup`, `halo-companion`) own AppKit layout and event dispatch.
- **Shared visual primitives**: Follow [docs/design-system.md](design-system.md) instead of duplicating raw AppKit `NSView`/`NSButton`/color helpers across UI crates.
- **Assets**: All runtime icons and sprites live under `apps/native/resources/` (embedded via `include_bytes!`) or `apps/native/packaging/agent-halo.icns`.
- **Ignored local state**: `.agent-state/`, `.letta/`, `.cocoindex_code/`, and `target/` are never committed.
