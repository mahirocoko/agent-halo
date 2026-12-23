#!/bin/bash
set -euo pipefail

packaging_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
native_dir="$(dirname -- "$packaging_dir")"
target_dir="$native_dir/target"
app_name='Agent Halo Native Preview.app'
bundle_id='com.mahirocoko.agent-halo-native-preview'
executable='halo-app'
helper='halo-bridge'
helper_id="$bundle_id.bridge"
minimum_supported_macos='12.0'
icon='agent-halo.icns'

fail() {
  printf '%s\n' "$*" >&2
  exit 1
}

usage() {
  printf 'Usage: %s build | validate <bundle-path> | install <built-bundle-path>\n' "$0" >&2
  exit 2
}

prepare_target() {
  [[ ! -L "$target_dir" ]] || fail "Refusing symlink at $target_dir"
  mkdir -p "$target_dir"
}

plist_value() {
  /usr/libexec/PlistBuddy -c "Print :$1" "$2"
}

executable_deployment() {
  local arch minimum
  [[ -f "$1" && -x "$1" && ! -L "$1" ]] || return 1
  arch="$(xcrun lipo -archs "$1")" || return 1
  case "$arch" in
    arm64|x86_64) ;;
    *) return 1 ;;
  esac

  xcrun otool -hv "$1" | awk '$1 == "MH_MAGIC_64" && $5 == "EXECUTE" { found++ } END { exit (found != 1) }' ||
    return 1
  minimum="$(xcrun vtool -show-build "$1" | awk '
    $1 == "cmd" {
      command = $2
      if (command == "LC_BUILD_VERSION" || command ~ /^LC_VERSION_MIN_/) {
        commands++
        deployment = command
      }
    }
    command == "LC_BUILD_VERSION" && $1 == "platform" {
      platforms++
      macos = (NF == 2 && $2 == "MACOS")
    }
    (command == "LC_BUILD_VERSION" && $1 == "minos") ||
    (command == "LC_VERSION_MIN_MACOSX" && $1 == "version") {
      versions++
      minimum = $2
      if (NF != 2) malformed = 1
    }
    END {
      if (commands != 1 || versions != 1 || malformed) exit 1
      if (deployment != "LC_VERSION_MIN_MACOSX" &&
          (deployment != "LC_BUILD_VERSION" || platforms != 1 || !macos)) exit 1
      if (minimum !~ /^[0-9]+\.[0-9]+(\.[0-9]+)?$/) exit 1
      print minimum
    }
  ')" || return 1
  printf '%s %s\n' "$arch" "$minimum"
}

require_supported_macos() {
  (( 10#${1%%.*} >= 10#${minimum_supported_macos%%.*} )) ||
    fail "Deployment target $1 is below the preview minimum macOS $minimum_supported_macos"
}

verify_signature() {
  local path="$1" identity="$2"
  local signature
  codesign --verify --deep --strict --verbose=2 "$path"
  signature="$(codesign --display --verbose=4 "$path" 2>&1)"
  grep -Fxq 'Signature=adhoc' <<< "$signature" || fail "Expected an ad hoc signature at $path"
  grep -Fxq "Identifier=$identity" <<< "$signature" || fail "Unexpected code signature identity at $path"
}

validate_bundle() {
  local bundle="$1"
  local expected_deployment="${2:-}"
  local plist="$bundle/Contents/Info.plist"
  local macos_dir="$bundle/Contents/MacOS"
  local version app_deployment helper_deployment minos

  [[ -d "$bundle" && ! -L "$bundle" ]] || fail "Expected an app directory at $bundle"
  [[ -s "$bundle/Contents/Resources/$icon" ]] || fail "Missing bundle icon: $icon"
  plutil -lint "$plist" >&2
  [[ "$(plist_value CFBundleIdentifier "$plist")" == "$bundle_id" ]] || fail 'Unexpected bundle identity.'
  [[ "$(plist_value CFBundleExecutable "$plist")" == "$executable" ]] || fail 'Unexpected bundle executable.'
  [[ "$(plist_value CFBundleIconFile "$plist")" == "$icon" ]] || fail 'Unexpected bundle icon.'
  [[ "$(plist_value CFBundlePackageType "$plist")" == APPL ]] || fail 'Unexpected bundle package type.'
  [[ "$(plist_value CFBundleDisplayName "$plist")" == "${app_name%.app}" ]] || fail 'Unexpected app display name.'
  [[ "$(plist_value LSUIElement "$plist")" == true ]] || fail 'Expected a menu-bar agent bundle.'
  [[ -n "$(plist_value NSCameraUsageDescription "$plist")" ]] || fail 'Missing camera usage description.'

  version="$(plist_value CFBundleShortVersionString "$plist")"
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && "$(plist_value CFBundleVersion "$plist")" == "$version" ]] ||
    fail 'Expected matching numeric bundle versions.'
  app_deployment="$(executable_deployment "$macos_dir/$executable")" ||
    fail "Expected a single-architecture macOS Mach-O executable at $macos_dir/$executable"
  helper_deployment="$(executable_deployment "$macos_dir/$helper")" ||
    fail "Expected a single-architecture macOS Mach-O executable at $macos_dir/$helper"
  [[ "$app_deployment" == "$helper_deployment" ]] ||
    fail "App and bridge architecture or deployment targets differ: $app_deployment and $helper_deployment"
  [[ -z "$expected_deployment" || "$app_deployment" == "$expected_deployment" ]] ||
    fail "Linked architecture or deployment target $app_deployment differs from build target $expected_deployment"
  minos="${app_deployment#* }"
  require_supported_macos "$minos"
  [[ "$(plist_value LSMinimumSystemVersion "$plist")" == "$minos" ]] ||
    fail 'Bundle minimum macOS version differs from the executable.'

  verify_signature "$macos_dir/$helper" "$helper_id"
  verify_signature "$bundle" "$bundle_id"
}

build_bundle() {
  local host arch deployment cargo_target_dir pkgid version release_dir build_dir bundle plist

  prepare_target
  cd -- "$native_dir"
  host="$(rustc -vV | awk '$1 == "host:" { print $2 }')"
  case "$host" in
    aarch64-apple-darwin) arch=arm64 ;;
    x86_64-apple-darwin) arch=x86_64 ;;
    *) fail "Unsupported Rust host target: $host" ;;
  esac
  export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-$minimum_supported_macos}"
  deployment="$(rustc --print deployment-target --target "$host")"
  [[ "$deployment" =~ ^MACOSX_DEPLOYMENT_TARGET=[0-9]+\.[0-9]+(\.[0-9]+)?$ ]] ||
    fail "Unexpected Rust deployment target: $deployment"
  deployment="${deployment#*=}"
  require_supported_macos "$deployment"
  export MACOSX_DEPLOYMENT_TARGET="$deployment"
  # Cargo can reuse a cached executable after the deployment target changes.
  cargo_target_dir="$target_dir/native-preview-cargo-$deployment"
  [[ ! -L "$cargo_target_dir" ]] || fail "Refusing symlink at $cargo_target_dir"

  pkgid="$(cargo pkgid --locked -p "$executable")"
  version="${pkgid##*#}"
  version="${version##*@}"
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "Expected a numeric Cargo version: $version"

  # Keep host proc macros loadable on macOS 27 with older Rust toolchains.
  export CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_STRIP="${CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_STRIP:-none}"
  cargo build --locked --release --package "$executable" --bin "$executable" \
    --target "$host" --target-dir "$cargo_target_dir" >&2
  cargo build --locked --release --manifest-path "$native_dir/crates/$helper/Cargo.toml" \
    --package "$helper" --bin "$helper" --target "$host" --target-dir "$cargo_target_dir" >&2
  release_dir="$cargo_target_dir/$host/release"

  build_dir="$(mktemp -d "$target_dir/native-preview.XXXXXXXX")"
  bundle="$build_dir/$app_name"
  plist="$bundle/Contents/Info.plist"
  mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
  /usr/bin/install -m 0755 "$release_dir/$executable" "$release_dir/$helper" "$bundle/Contents/MacOS"
  /usr/bin/install -m 0644 "$packaging_dir/$icon" "$bundle/Contents/Resources/$icon"
  /usr/bin/install -m 0644 "$packaging_dir/Info.plist" "$plist"
  /usr/libexec/PlistBuddy -c "Add :CFBundleShortVersionString string $version" "$plist"
  /usr/libexec/PlistBuddy -c "Add :CFBundleVersion string $version" "$plist"
  /usr/libexec/PlistBuddy -c "Add :LSMinimumSystemVersion string $deployment" "$plist"
  codesign --force --sign - --identifier "$helper_id" "$bundle/Contents/MacOS/$helper"
  codesign --force --sign - "$bundle"
  validate_bundle "$bundle" "$arch $deployment"
  printf '%s\n' "$bundle"
}

install_bundle() {
  local source="$1"
  local source_dir install_dir bundle

  prepare_target
  [[ "${source##*/}" == "$app_name" ]] || fail "Expected a $app_name build."
  source_dir="$(cd -- "$(dirname -- "$source")" && pwd -P)"
  [[ "${source_dir%/*}" == "$target_dir" && "${source_dir##*/}" == native-preview.???????? ]] ||
    fail "Expected a bundle built in this checkout's $target_dir"
  source="$source_dir/$app_name"
  validate_bundle "$source"

  install_dir="$target_dir/native-preview-test-install"
  mkdir -m 0700 "$install_dir" || fail "Cannot create a fresh install directory at $install_dir"
  bundle="$install_dir/$app_name"
  ditto "$source" "$bundle"
  validate_bundle "$bundle"
  printf '%s\n' "$bundle"
}

[[ "$(uname -s)" == Darwin ]] || fail 'Native preview packaging requires macOS.'
case "${1:-}" in
  build) [[ $# == 1 ]] || usage; build_bundle ;;
  validate) [[ $# == 2 ]] || usage; validate_bundle "$2" ;;
  install) [[ $# == 2 ]] || usage; install_bundle "$2" ;;
  *) usage ;;
esac
