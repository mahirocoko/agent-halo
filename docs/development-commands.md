# Development Commands

Commands below are verified from the repository scripts and current README.

## Quick Start

```bash
pnpm install
pnpm quality
```

## Development

```bash
pnpm desktop:web       # Browser-only Vite demo on 127.0.0.1:47622
pnpm desktop:dev       # Tauri desktop development app
pnpm viewer             # Terminal SSE viewer
pnpm mod:tail           # Tail the local bridge NDJSON log
```

The browser demo uses `?demo=1` and optional `demoScenario` query values. It is useful for deterministic UI checks, not proof of native macOS behavior.

## Building

```bash
pnpm desktop:web:build  # Frontend production build
pnpm desktop:build      # Tauri native build
pnpm desktop:install    # Build/install the macOS app
```

Run Rust checks for the existing Tauri crate without launching the app:

```bash
cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml
```

## AppKit Native Preview

Use the separate native verifier from the checkout root on macOS.

```bash
apps/native/verify.sh roots      # List Cargo workspace manifests once each
apps/native/verify.sh manifest   # Print the source digest and per-file hashes
apps/native/verify.sh check      # Check formatting, locked builds/checks, and synthetic tests
apps/native/verify.sh smoke      # Explicitly run the integrated AppKit fixture in a GUI session
```

The native workspace has three members. Its standalone sibling crates have separate lockfiles and need their own checks. The verifier discovers both kinds of roots and runs tests serially with temporary fixture state. The [native preview guide](../apps/native/README.md) covers requirements, component demos, checkout-local packaging, coverage limits, and rollback. The existing Tauri install commands above still target the daily-use app.

## Linting and Formatting

```bash
pnpm format             # Biome format + import organization for biome.json, package.json, and apps/desktop/src
pnpm format:check       # Check the same source scope
pnpm lint               # Clean scoped lint gate for the refactored shared/Usage owners
pnpm lint:desktop       # Inventory all desktop-source findings; legacy findings remain
pnpm quality            # format:check + lint + check
```

The broader source lint inventory is intentionally separate from the clean scoped gate while the existing codebase is migrated. `format:all`, `format:check:all`, and `lint:all` cover the repository-wide scope when a deliberate migration is approved.

## Type Checking

```bash
pnpm check
```

This runs the root protocol TypeScript check and the desktop TypeScript check.

## Testing

```bash
pnpm test:demo
pnpm test:hooks
pnpm test:performance
```

Use one Playwright worker during local iteration when possible. Native bridge, display, camera, notification, Ghostty, and menu-bar behavior still needs a native app check.

## Dependency Management

```bash
pnpm install
pnpm add <package>
pnpm add -D <package>
```

Use pnpm only and keep the workspace lockfile authoritative.

## Verification Cadence

For normal source changes:

```bash
pnpm quality
```

For visible desktop changes, add:

```bash
pnpm test:demo
```

For Tauri bridge or native changes, add the relevant Tauri Rust, build, or install check. For AppKit preview changes, run `apps/native/verify.sh check` and use the opt-in smoke for integrated fixture coverage when appropriate. Hardware and live integrations require separate verification.
