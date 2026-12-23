# Development Commands

All commands run from the repository root on macOS.

## Verification

```bash
# Format check, locked compile, and tests across all 11 native Cargo roots
pnpm check
# Equivalent:
apps/native/verify.sh check

# List all native Cargo roots
apps/native/verify.sh roots

# Print deterministic SHA-256 source manifest
apps/native/verify.sh manifest
```

## Strict Clippy & Formatting

```bash
# Format a workspace/crate
cargo fmt --manifest-path apps/native/Cargo.toml --all

# Strict Clippy (zero warnings allowed)
cargo clippy --locked --manifest-path apps/native/Cargo.toml --workspace --all-targets -- -D warnings
cargo clippy --locked --manifest-path apps/native/crates/halo-system/Cargo.toml --all-targets -- -D warnings
cargo clippy --locked --manifest-path apps/native/crates/halo-system-ui/Cargo.toml --all-targets -- -D warnings
cargo clippy --locked --manifest-path apps/native/crates/halo-focus-ui/Cargo.toml --all-targets -- -D warnings
cargo clippy --locked --manifest-path apps/native/crates/halo-setup/Cargo.toml --all-targets -- -D warnings
```

## AppKit Smoke & Visual Render Captures

```bash
# Integrated AppKit smoke test + fresh-process persistence verification
pnpm test:smoke

# Offscreen shell regression (320pt & 1040pt contrast, keyboard navigation, collapsed wings)
cargo run --locked --manifest-path apps/native/Cargo.toml --package halo-app --example render-shell -- /tmp/halo-shell-captures

# Isolated panel render smokes
cargo run --locked --manifest-path apps/native/crates/halo-system-ui/Cargo.toml --example render-smoke -- /tmp/halo-system-captures
cargo run --locked --manifest-path apps/native/crates/halo-focus-ui/Cargo.toml --example render-smoke -- /tmp/halo-focus-captures
cargo run --locked --manifest-path apps/native/crates/halo-setup/Cargo.toml --example render-smoke -- /tmp/halo-setup-captures
```

## Build, Validate, and Install

```bash
# Build and validate a signed local Agent Halo.app bundle under apps/native/target/
pnpm desktop:build

# Validate an installed bundle
apps/native/packaging/preview.sh validate "/Applications/Agent Halo.app"

# Build, replace /Applications/Agent Halo.app, register with LaunchServices, and launch
pnpm desktop:install
```
