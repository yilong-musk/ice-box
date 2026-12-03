#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Verify a Tauri macOS bundle before it is uploaded or published.
# Usage: scripts/verify-macos-bundle.sh --bundle-dir DIR [--release --version X]
#
# Always checks the app layout, embedded helper, ad-hoc signature, and arm64
# architecture. With --release it also checks the DMG name and updater archive
# and signature, so CI and the release pipeline cannot drift.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"

usage() {
  cat >&2 <<'EOF'
usage: scripts/verify-macos-bundle.sh --bundle-dir DIR [--release --version X]

  --bundle-dir  target/release/bundle (contains macos/ and dmg/)
  --release     also require the DMG name and updater .app.tar.gz + .sig
  --version     release version used in the DMG name; required with --release
EOF
}

BUNDLE_DIR=""
RELEASE=0
VERSION=""
while (($# > 0)); do
  case "$1" in
  --bundle-dir)
    BUNDLE_DIR="${2:-}"
    shift 2 || { usage; exit 2; }
    ;;
  --release)
    RELEASE=1
    shift
    ;;
  --version)
    VERSION="${2:-}"
    shift 2 || { usage; exit 2; }
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    echo "unknown argument: $1" >&2
    usage
    exit 2
    ;;
  esac
done

[[ -n "$BUNDLE_DIR" ]] || { usage; exit 2; }
if [[ "$RELEASE" == 1 && -z "$VERSION" ]]; then
  echo "--release needs --version" >&2
  usage
  exit 2
fi

APP_DIR="$BUNDLE_DIR/macos"
DMG_DIR="$BUNDLE_DIR/dmg"
[[ -d "$APP_DIR" ]] || {
  echo "macOS bundle directory not found: $APP_DIR" >&2
  exit 1
}

count_matches() {
  local dir="$1"
  shift
  find "$dir" -maxdepth 1 "$@" | wc -l | tr -d ' '
}

require_one() {
  local count="$1" label="$2"
  if [[ "$count" != 1 ]]; then
    echo "expected exactly one $label, found $count" >&2
    exit 1
  fi
}

app_count="$(count_matches "$APP_DIR" -type d -name '*.app')"
require_one "$app_count" "macOS .app bundle"
APP="$(find "$APP_DIR" -maxdepth 1 -type d -name '*.app' -print -quit)"
test -n "$APP"
test -x "$APP/Contents/Resources/ice-helper"
echo "helper embedded: $APP/Contents/Resources/ice-helper"
bash "$ROOT/scripts/verify-macos-code-sign.sh" "$APP"

BIN="$APP/Contents/MacOS/ice-box"
test -x "$BIN"
archs="$(lipo -archs "$BIN")"
echo "app architectures: $archs"
case " $archs " in
*" arm64 "*) ;;
*)
  echo "expected an arm64 binary, got: $archs" >&2
  exit 1
  ;;
esac
case " $archs " in
*" x86_64 "*)
  echo "unexpected x86_64 slice: $archs" >&2
  exit 1
  ;;
esac

if [[ "$RELEASE" == 0 ]]; then
  echo "macOS bundle verified: $APP"
  exit 0
fi

[[ -d "$DMG_DIR" ]] || {
  echo "DMG directory not found: $DMG_DIR" >&2
  exit 1
}
dmg_count="$(count_matches "$DMG_DIR" -type f -name '*.dmg')"
require_one "$dmg_count" "DMG"
dmg="$(find "$DMG_DIR" -maxdepth 1 -type f -name '*.dmg' -print -quit)"
expected="ice-box_${VERSION}_aarch64.dmg"
if [[ "$(basename "$dmg")" != "$expected" ]]; then
  echo "unexpected DMG name: $dmg (expected $expected)" >&2
  exit 1
fi
echo "release DMG: $dmg"

updater_count="$(count_matches "$APP_DIR" -type f -name '*.app.tar.gz')"
require_one "$updater_count" "updater .app.tar.gz"
updater="$(find "$APP_DIR" -maxdepth 1 -type f -name '*.app.tar.gz' -print -quit)"
sig_count="$(count_matches "$APP_DIR" -type f -name '*.app.tar.gz.sig')"
require_one "$sig_count" "updater .app.tar.gz.sig"
sig="$(find "$APP_DIR" -maxdepth 1 -type f -name '*.app.tar.gz.sig' -print -quit)"
test -s "$sig"
echo "updater archive: $updater"
echo "updater signature: $sig"
echo "macOS release bundle verified: $APP"