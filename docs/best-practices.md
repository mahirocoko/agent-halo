# Best Practices

## Always Verify Before Handoff

```bash
pnpm check
cargo clippy --locked --manifest-path apps/native/Cargo.toml --workspace --all-targets -- -D warnings
```

For UI changes, run the relevant `render-smoke` / `render-shell` example and visually inspect the rendered PNGs. For persistence or packaging changes, run `pnpm test:smoke` and `pnpm desktop:install` (or `preview.sh build` + `validate`).

## AppKit & Rust Safety

- Keep every AppKit (`NSView`, `NSWindow`, `NSButton`, `NSImage`, `NSTimer`) call strictly on the main thread (`MainThreadMarker`).
- Run `libproc` scans, HTTP/provider usage fetches, and filesystem writes off the main thread; hop results back cleanly and invalidate timers on shutdown.
- Guard macOS version-dependent APIs (`NSImageSymbolConfiguration`, `contentTintColor`) with availability checks or safe fallbacks.
- Keep `unsafe` FFI blocks minimal, documented with `// SAFETY:` comments, and bounded (fixed buffer sizes, `read == expected_size`, `O_NOFOLLOW` on private files).

## Process & Service Control Safety

- Re-verify `PROC_PIDTBSDINFO` (`pbi_pid`, `pbi_uid`, `start_time_ms`) after reading path/cwd/rusage to prevent PID-reuse misattribution.
- Fail closed (`None` → revoke `ServiceAccess` trust atomically under one mutex lock) whenever process discovery fails or exceeds the host cap.
- Exclude nested Electron helpers (`.app/Contents/Frameworks/`, `" helper"`) from official host discovery and gate `KeepAwake::Agent` on cross-poll CPU% deltas rather than idle app presence.

## Design System & UI Consistency

- Follow [docs/design-system.md](design-system.md) for all colors, corner radii, spacing, typography, icons, buttons, pills, and cards.
- Reuse shared primitives instead of re-implementing `Canvas`, `Button`, `divider`, or `symbol_icon` per crate.
- Always test both wide (`1040pt`) and narrow/compact (`320pt`–`590pt`) layouts so labels, icons, and `"Refreshing…"` indicators never overlap.

## Persistence Lifecycle

- Every persisted setting (Usage visibility/widths, Focus split ratios, Setup preferences) must survive `A → B → unmount/remount → B` and a fresh process relaunch.
- Store local files under `~/Library/Application Support/com.mahirocoko.agent-halo/` with `0700`/`0600` permissions and symlink rejection.
