# Halo Bridge

`halo-bridge` is the standalone native protocol-v2 bridge and presence-hook relay. It reads the existing Agent Halo config and token under `~/.letta/mods`, shares the NDJSON log with the existing Letta bridge, and binds only to IPv4 loopback. It does not install hooks or edit provider settings.

## Running

- `halo-bridge serve --parent-stdio` starts a standalone owner. Standard-input EOF, SIGTERM, or SIGINT shuts it down.
- `halo-bridge supervise --parent-stdio` starts a supervisor suitable for an AppKit parent that holds the subprocess's stdin pipe open. The supervisor reuses a healthy Letta or standalone owner. Only a refused connection allows it to start its own child. It stops and reaps the child it owns.
- `halo-bridge probe` reports `healthy` (0), `occupied` (2), or `offline` (3).
- `halo-bridge hook <agy|cursor|codex|letta> [--event NAME]` reads one JSON payload from stdin. Presence delivery is best effort. AGY and Cursor pre-tool hooks allow the tool, Codex writes an empty JSON object, and the Letta relay has no stdout output.

All commands take `--mod-dir PATH` and `--port PORT` for explicit configuration. `serve` and `supervise` accept `--log-file PATH`. Port 0 is available for `serve` and selects a loopback port assigned by the OS.

Rust callers can use `BridgeConfig::from_home` or `BridgeConfig::from_mod_dir`, `probe(port).await`, `Bridge::bind(config).await` with `serve(shutdown_future).await`, or `BridgeSupervisor::start(binary_path, config)`. The supervisor handle stops on `stop()` or drop.

The bridge serves `/health`, `/snapshot`, `/events`, `/ingest`, `/hook/stop`, and `/hook/attention`. It keeps 500 recent NDJSON rows for hydration and sends subsequent events over SSE. `/snapshot` adds `replayIncomplete: true` if the replay reached its limit, skipped corrupt rows, or could not scan the entire log. The shared ingest token authenticates runtime metadata. Events without a trusted token remain compatible and have their runtime cleared before publication. Native provider relays require a compatible bridge health response on the same connection before posting. Runtime identity comes from a verified matching process ancestor and is absent when the host cannot be resolved.

Attention events carry scope, signal kind, and tool metadata. The hook relay drops attention message text before sending. The bridge applies the same redaction to live and replayed events, including raw arguments and results on AskUserQuestion tool events. Malformed runtime or Herdr values become empty objects so ownership consumers can recognize the diagnostic without receiving the original data. Replay redacts in memory. The logger appends only the projected events.

Owners that close the health connection remain healthy for supervision. The hook command reports incomplete delivery to stderr in that case and still returns its normal provider response. Each relay stays bound to its verified connection. Rust callers get the separate outcome in `hooks::HookResult::delivery`.

## Tests

From this directory, run:

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
node --test tests/parity.test.mjs
```

The parity suite uses Node.js, a C compiler for the synthetic process fixture, synthetic payloads, temporary mod directories, and OS-assigned loopback ports. It exercises the existing Letta mod through its public event callbacks in both owner and forwarding roles.
