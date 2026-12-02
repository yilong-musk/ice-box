#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/check-nsis-install-identity.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/scripts/check-nsis-install-identity.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-nsis-identity-XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

fail() {
  echo "test-check-nsis-install-identity: $*" >&2
  exit 1
}

HOOKS='!macro NSIS_HOOK_PREINSTALL
!macroend
!macro NSIS_HOOK_POSTINSTALL
!macroend
!macro NSIS_HOOK_PREUNINSTALL
!macroend
'

write_repo() {
  local root="$1"
  local publisher="${2:-}"
  local product="${3:-ice-box}"
  local identifier="${4:-com.yilong-musk.icebox}"
  local hooks="${5:-$HOOKS}"
  mkdir -p "$root/apps/desktop/src-tauri/nsis"
  python3 - "$root/apps/desktop/src-tauri/tauri.conf.json" "$publisher" "$product" "$identifier" <<'PY'
import json
import sys

path, publisher, product, identifier = sys.argv[1:5]
bundle = {}
if publisher:
    bundle["publisher"] = publisher
conf = {"identifier": identifier, "productName": product, "bundle": bundle}
open(path, "w").write(json.dumps(conf))
PY
  printf '{\n  "bundle": {"windows": {"nsis": {"installerHooks": "./nsis/installer-hooks.nsh"}}}\n}\n' \
    >"$root/apps/desktop/src-tauri/tauri.windows.conf.json"
  printf '%s' "$hooks" >"$root/apps/desktop/src-tauri/nsis/installer-hooks.nsh"
}

expect_ok() {
  local name="$1"
  local root="$2"
  if ! "$SCRIPT" "$root" >/dev/null 2>&1; then
    echo "test-check-nsis-install-identity: $name: expected success" >&2
    "$SCRIPT" "$root" >&2 || true
    exit 1
  fi
}

expect_fail() {
  local name="$1"
  local root="$2"
  local needle="$3"
  local err
  if err="$("$SCRIPT" "$root" 2>&1)"; then
    fail "$name: expected failure"
  fi
  grep -Fq -- "$needle" <<<"$err" ||
    fail "$name: expected '$needle', got: $err"
}

echo "== frozen identity =="
write_repo "$TMP/ok" "ice-box"
expect_ok "publisher-set" "$TMP/ok"

echo "== identifier default resolves to the same manufacturer =="
write_repo "$TMP/default" "" "ice-box" "com.ice-box.icebox"
expect_ok "publisher-default" "$TMP/default"

echo "== dropping the publisher moves the key (the 0.4.1 layout) =="
write_repo "$TMP/dropped" "" "ice-box" "com.yilong-musk.icebox"
expect_fail "dropped-publisher" "$TMP/dropped" "publisher resolves to 'yilong-musk'"

echo "== moved publisher =="
write_repo "$TMP/moved" "supreulu"
expect_fail "moved-publisher" "$TMP/moved" "the NSIS install directory key would move"

echo "== moved product name =="
write_repo "$TMP/renamed" "ice-box" "ice-box-next"
expect_fail "renamed-product" "$TMP/renamed" "productName is 'ice-box-next'"

echo "== identifier that resolves to another manufacturer =="
write_repo "$TMP/identifier" "" "ice-box" "com.other.icebox"
expect_fail "moved-identifier" "$TMP/identifier" "publisher resolves to 'other'"

echo "== hook file missing =="
write_repo "$TMP/nohooks" "ice-box"
rm "$TMP/nohooks/apps/desktop/src-tauri/nsis/installer-hooks.nsh"
expect_fail "missing-hooks" "$TMP/nohooks" "installerHooks points at a missing file"

echo "== legacy macro names are reported =="
write_repo "$TMP/legacy" "ice-box" "ice-box" "com.yilong-musk.icebox" '!macro NSIS_HOOK_PREINSTALL
!macroend
!macro NSIS_HOOK_POSTINSTALL
!macroend
!macro NSIS_HOOK_PREUNINSTALL
!macroend
!macro customInstall
!macroend
'
expect_fail "legacy-macro" "$TMP/legacy" "defines customInstall, which tauri-bundler never expands"

echo "== missing postinstall hook =="
write_repo "$TMP/nopost" "ice-box" "ice-box" "com.yilong-musk.icebox" '!macro NSIS_HOOK_PREINSTALL
!macroend
'
expect_fail "missing-hook" "$TMP/nopost" "does not define NSIS_HOOK_POSTINSTALL"

echo "test-check-nsis-install-identity: OK"
