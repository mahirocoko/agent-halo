# Git Commit Guide

## Commit Message Format

Use a conventional type and concise imperative subject:

```text
feat: add standalone official-agent discovery
fix: wake native AppKit loop on runtime snapshot updates
docs: align documentation with native AppKit architecture
refactor: consolidate shared native UI primitives
```

## Commit Types

- **feat**: new user-facing capability
- **fix**: bug or regression fix
- **docs**: documentation-only change
- **refactor**: code restructuring without intended behavior change
- **test**: test coverage or fixture change
- **build**: packaging, Cargo, or tooling change
- **chore**: maintenance work

## Checks Before Commit

```bash
pnpm check
cargo clippy --locked --manifest-path apps/native/Cargo.toml --workspace --all-targets -- -D warnings
```

Add `pnpm test:smoke` and `pnpm desktop:build` (or `pnpm desktop:install`) when changing native UI, persistence, or packaging.

## Scope and Safety

- Do not commit secrets, local credentials, `.agent-state/`, `.letta/`, screenshots, or `target/` build output.
- Do not include AI attribution or co-author trailers.
- Do not commit or push unless explicitly requested.
