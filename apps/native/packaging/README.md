# Agent Halo Native macOS Bundle

This directory packages the single-binary native Rust AppKit application as `Agent Halo.app` (`com.mahirocoko.agent-halo`).

## Commands

Build and validate a signed local `.app` bundle under `apps/native/target/`:

```bash
apps/native/packaging/preview.sh build
```

Validate an existing bundle:

```bash
apps/native/packaging/preview.sh validate "/Applications/Agent Halo.app"
```

Build, replace `/Applications/Agent Halo.app`, register with LaunchServices, and launch:

```bash
pnpm desktop:install
```
