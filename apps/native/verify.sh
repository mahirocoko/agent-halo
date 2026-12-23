#!/bin/bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."
repo="$(pwd -P)"
native=apps/native

usage() {
  printf 'Usage: %s [check|roots|manifest|smoke]\n' "$0"
}

fail() {
  printf 'native verify: %s\n' "$*" >&2
  exit 1
}

require() {
  command -v "$1" >/dev/null || fail "Required command unavailable: $1"
}

manifest() {
  # Keep this list aligned with external include_bytes!, fixtures, and parity tests.
  node --input-type=module - <<'NODE'
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { lstatSync, readFileSync, realpathSync } from 'node:fs';
import { resolve } from 'node:path';

const inputs = [
  'apps/native',
  'README.md',
  'docs/development-commands.md',
  'apps/desktop/public/mascots/agent-halo-roster',
  'apps/desktop/src/native-settings-export.ts',
  'apps/desktop/src-tauri/src/legacy_settings_export.rs',
  'adapters/bridge/agent-halo-bridge.mjs',
  'hooks/agent-halo-hook.mjs',
  'mods/agent-halo.js',
  'package.json',
  'packages/protocol',
  'scripts/native-baseline',
  'tests/native-baseline',
  'rust-toolchain', 'rust-toolchain.toml', '.cargo/config', '.cargo/config.toml',
  'rustfmt.toml', '.rustfmt.toml',
];
const generated = new Set([
  'target', 'node_modules', 'dist', 'build', 'coverage', 'test-results',
  'playwright-report', '.agent-state', '.letta',
]);
const listed = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(execFileSync('git', [
  'ls-files', '--cached', '--others', '--exclude-standard', '-z', '--', ...inputs,
], { maxBuffer: 16 * 1024 * 1024 }));
const paths = [...new Set(listed.split('\0'))]
  .filter(path => path && !path.split('/').some(part => generated.has(part)))
  .sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const rows = [];
for (const path of paths) {
  const stat = lstatSync(path, { throwIfNoEntry: false });
  if (!stat) continue; // Removed tracked inputs disappear from the working-tree manifest.
  if (!stat.isFile() || realpathSync(path) !== resolve(path)) {
    throw new Error(`Expected a regular source file without symlinks: ${JSON.stringify(path)}`);
  }
  rows.push(`${sha(readFileSync(path))}  ${JSON.stringify(path)}\n`);
}
const body = rows.join('');
process.stdout.write(`sha256 ${sha(body)}\n${body}`);
NODE
}

roots() {
  git ls-files --cached --others --exclude-standard -z -- ':(glob)apps/native/**/Cargo.toml' |
    while IFS= read -r -d '' candidate; do
      case "$candidate" in
        */target/*|*/dist/*|*/build/*|*/node_modules/*|*/coverage/*|*/test-results/*|*/playwright-report/*|*/.agent-state/*|*/.letta/*) continue ;;
      esac
      [[ -f "$candidate" ]] || continue
      workspace="$(cargo locate-project --workspace --message-format plain --manifest-path "$candidate")" ||
        exit 1
      case "$workspace" in
        "$repo/$native/"*) printf '%s\n' "${workspace#"$repo/"}" ;;
        *) fail "Workspace resolved outside apps/native: $workspace" ;;
      esac
    done | LC_ALL=C sort -u
}

start_fixture() {
  # Short paths leave room for fixtures that use macOS Unix-domain sockets.
  fixture="$(mktemp -d /tmp/halo-verify.XXXXXXXX)"
  trap 'rm -rf -- "$fixture"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  mkdir -p "$fixture/home" "$fixture/tmp"
  target="$fixture/target"
  # Retain Rust tooling and its dependency cache. Do not inherit app/provider settings.
  isolated_env=(/usr/bin/env -i "PATH=$PATH" "HOME=$fixture/home" "TMPDIR=$fixture/tmp"
    "CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}" "RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}")
  if [[ -n "${RUSTUP_TOOLCHAIN:-}" ]]; then
    isolated_env+=("RUSTUP_TOOLCHAIN=$RUSTUP_TOOLCHAIN")
  fi
  if [[ -n "${DEVELOPER_DIR:-}" ]]; then
    isolated_env+=("DEVELOPER_DIR=$DEVELOPER_DIR")
  fi
  host="$("${isolated_env[@]}" rustc -vV | awk '$1 == "host:" { print $2 }')"
  case "$host" in
    aarch64-apple-darwin|x86_64-apple-darwin) ;;
    *) fail "Expected a macOS Rust host, got: $host" ;;
  esac
  bridge="$target/$host/debug/halo-bridge"
}

cargo_at() {
  local command="$1" manifest_path="$2"
  shift 2
  (
    cd -- "$(dirname -- "$manifest_path")"
    "${isolated_env[@]}" "CARGO_TARGET_DIR=$target" "CARGO_BUILD_JOBS=1" "HALO_BRIDGE_TEST_BINARY=$bridge" \
      cargo "$command" --locked --target "$host" "$@"
  )
}

verify_root() {
  local manifest_path="$1"
  printf '\n== %s ==\n' "$manifest_path"
  [[ -f "${manifest_path%/*}/Cargo.lock" ]] || fail "Missing lockfile for $manifest_path"
  "${isolated_env[@]}" cargo fmt --manifest-path "$manifest_path" --all --check
  cargo_at check "$manifest_path" --workspace --all-targets
  case "$manifest_path" in
    "$native/crates/halo-sessions-ui/Cargo.toml")
      # Its manifest marks the windowed render-smoke example as test = true.
      cargo_at test "$manifest_path" --workspace --lib -- --test-threads=1 ;;
    *)
      cargo_at test "$manifest_path" --workspace -- --test-threads=1 ;;
  esac
  if [[ "$manifest_path" == "$native/crates/halo-sessions-ui/Cargo.toml" ]]; then
    cargo_at test "$manifest_path" --workspace --doc -- --test-threads=1
  fi
}

build_bridge() {
  cargo_at build "$native/crates/halo-bridge/Cargo.toml" --bin halo-bridge
}

check() {
  local workspace_roots manifest_path
  workspace_roots="$(roots)"
  [[ -n "$workspace_roots" ]] || fail 'No Cargo workspace roots found.'
  while IFS= read -r manifest_path; do
    verify_root "$manifest_path"
  done <<< "$workspace_roots"

  build_bridge
  cargo_at test "$native/crates/halo-core/Cargo.toml" --test baseline_differential -- --ignored --test-threads=1
  cargo_at test "$native/crates/halo-runtime/Cargo.toml" --test native_runtime -- --ignored --test-threads=1
  "${isolated_env[@]}" "HALO_BRIDGE_TEST_BINARY=$bridge" node --test --test-concurrency=1 \
    "$native/crates/halo-bridge/tests/parity.test.mjs" \
    "$native/crates/halo-integrations/tests/letta-relay.test.mjs"
}

[[ $# -le 1 ]] || { usage >&2; exit 2; }
case "${1:-check}" in
  -h|--help) usage ;;
  manifest) require git; require node; manifest ;;
  roots) require git; require cargo; roots ;;
  check|smoke)
    [[ "$(uname -s)" == Darwin ]] || fail 'Native verification requires macOS.'
    require cargo
    require rustc
    if [[ "${1:-check}" == check ]]; then
      require git
      require node
      start_fixture
      check
    else
      start_fixture
      build_bridge
      cargo_at build "$native/Cargo.toml" --package halo-app --bin halo-app
      "${isolated_env[@]}" "$target/$host/debug/halo-app" --smoke --bridge "$bridge"
    fi ;;
  *) usage >&2; exit 2 ;;
esac
