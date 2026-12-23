# Agent Halo Native Preview

The AppKit/Rust preview lives alongside the [Tauri desktop app](../../README.md). Tauri remains the installed desktop app and the fallback. Native preview development and packaging leave the existing app, provider settings, and hook registration in place.

## Requirements

- macOS on Apple silicon or Intel, with a matching host Rust toolchain. The preview bundle targets macOS 12.0 or newer by default. Running on that minimum needs separate verification.
- Current stable Rust with Cargo, Rust 2024 edition support, and rustfmt. Install/select the Xcode command-line tools for the macOS SDK, compiler, linker, and bundle validation.
- Git and Node.js 22 or newer for source manifests and synthetic relay tests. Use pnpm for the existing JavaScript workspace. The native verifier needs no JavaScript dependency install.
- A logged-in macOS GUI session for the optional AppKit smoke and render examples.

## Verify the native source

Run from the repository root.

```sh
apps/native/verify.sh roots
apps/native/verify.sh manifest > /tmp/agent-halo-native-source.sha256
apps/native/verify.sh check
apps/native/verify.sh smoke
```

- **`roots`** asks Cargo which workspace owns each source manifest and prints each root once. The top-level workspace contains `halo-app`, `halo-ui`, and `halo-platform`. Standalone sibling crates have their own workspaces and lockfiles even when the app uses them as path dependencies. Cargo operating on the top-level workspace alone does not exercise their test suites.
- **`manifest`** hashes current tracked and non-ignored untracked inputs by repository-relative path. It covers the native tree and development docs, the desktop Pet roster and settings exporter, the shared bridge/mod/relay, and the projection baseline sources and fixtures. Generated directories and removed files are excluded. The first line hashes the exact following lines, each of which contains a file-content SHA-256 and a JSON-quoted path, sorted by UTF-8 path bytes. The digest describes file content and paths. Write the manifest outside the source scope and generate it again if inputs change during verification.
- **`check`** checks formatting, then uses `--locked` to check all targets and run the standard tests per workspace. It runs one workspace, compiler job, and test thread at a time. It explicitly runs the fixture-backed model differential and runtime integration tests, plus the bridge and Letta relay Node suites. It compiles the Sessions render example and leaves windowed examples and the feature-gated Companion smoke for manual execution. The verifier uses a temporary home, build directory and fixture data, with OS-assigned loopback ports for network fixtures. It reuses the Rust dependency cache and may download locked dependencies.
- **`smoke`** builds the locked host app and bridge, then runs the app with `--smoke` and the freshly built helper. It exercises the native boards, a synthetic Session, Stopwatch, the passive Pet preview, Escape, and collapse. It changes Usage visibility, card widths, and a Setup preference, checks them after remount, then starts a fresh app process to verify the same preferences and provider cache from disk. Both processes use an isolated fixture backend. The runner removes its temporary profile at exit and keeps any explicitly requested screenshots.

For a focused crate check or isolated render example, use the owning manifest. Each render example has its own fixture assertions. Focus, Pet, Sessions, Setup, and System UI provide `render-smoke` examples. Their crate documentation or source describes the capture argument.

```sh
cargo test --locked --manifest-path apps/native/crates/halo-store/Cargo.toml -- --test-threads=1
capture_dir="$(mktemp -d)"
cargo run --locked --manifest-path apps/native/crates/halo-focus-ui/Cargo.toml \
  --example render-smoke -- "$capture_dir"
cargo test --locked --manifest-path apps/native/crates/halo-companion/Cargo.toml \
  --features smoke --test appkit-smoke
```

## Build the preview bundle

```sh
bundle="$(apps/native/packaging/preview.sh build)"
apps/native/packaging/preview.sh validate "$bundle"
```

Packaging builds the host-architecture app and sibling bridge executable, signs them ad hoc, and validates the signatures, bundle metadata, and linked deployment target under `apps/native/target/`. The preview uses `com.mahirocoko.agent-halo-native-preview`. The packaging script also provides a checkout-local test-copy command described in the [packaging README](packaging/README.md). Build and validation leave the bundle unopened.

## Preview coverage and remaining checks

| Area | Current native implementation |
| --- | --- |
| Notch and Sessions | AppKit accessory shell and display placement, bridge-backed presence, workspace groups, session detail, and guarded history actions. Native terminal focus requires a fresh verified session identity. It tries the exact Herdr pane and can fall back to Ghostty. |
| Focus and Pet | Native Pomodoro and Stopwatch, separate passive Pet window, and explicit Squat and Reach entry points. The native camera path uses AVFoundation and on-device Vision. The notch projects timer context alongside agent presence. |
| Usage, Runtime, and Services | Native boards and local backends for provider usage, process sampling, and listener discovery. Runtime and Services use trusted session targets. Service process control is gated on fresh ownership data and native listener revalidation. |
| Setup and local state | Native settings store with explicit legacy export/import review and pre-import checkpoint, hook status/install actions, and display and power controls. The preview accepts an explicitly chosen Tauri renderer export and imports supported values only where native settings are missing. The export omits credentials, hook registration, provider caches, and bridge logs. |
| Bridge | Native loopback bridge and supervisor, protocol-v2 snapshot/SSE, provider relays, and compatibility with the legacy Letta mod and standalone bridge. |

The fixture gate does not establish production parity. Real display and input behavior, notifications, provider credentials and subscriptions, camera permission and physical tracking/release, real process actions, power transitions, minimum-OS runtime behavior, and release signing need their own verification.

## Fallback and migration rollback

Keep using the existing Tauri app and its existing mod/hooks for daily use. To leave a preview trial, quit the preview and return to Tauri. The test bundle is separate from `/Applications/Agent Halo.app`. A source or bundle check never requires exporting or importing user data.

For a separate migration trial, use **Export settings** in Tauri Setup and select the enclosing export folder in the preview’s Setup. Select the whole folder even if you moved it. For old standalone exports, select the JSON file directly. After a confirmed import, use **Check backup**, **Review rollback…**, then **Restore backup** in native Setup. Rollback restores pre-import settings, undoes later preference edits, and consumes the checkpoint. Session deletions carried over by the import are undone. Sessions you explicitly deleted in the native app after import stay deleted. It leaves Tauri settings in place. Hook registration is separate from native settings migration. If a trial explicitly changed hooks, use the installer backups and the [legacy setup instructions](../../README.md#installation) to restore the prior registrations.
