#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/check-nsis-languages.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/scripts/check-nsis-languages.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-nsis-lang-XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

fail() {
  echo "test-check-nsis-languages: $*" >&2
  exit 1
}

KEYS="addOrReinstall alreadyInstalled alreadyInstalledLong appRunning appRunningOkKill chooseHowToInstall chooseMaintenanceOption createDesktop deleteAppData dontUninstall dontUninstallDowngrade failedToKillApp newerVersionInstalled noPermissionToCloseApp older olderOrUnknownVersionInstalled silentDowngrades unableToUninstall uninstallApp uninstallBeforeInstalling unknown"

write_repo() {
  local root="$1"
  local languages="$2"
  local identifier="$3"
  local skip_key="${4:-}"
  mkdir -p "$root/apps/desktop/src-tauri/nsis"
  printf '{\n  "bundle": {"windows": {"nsis": {\n    "languages": [%s],\n    "customLanguageFiles": {"English": "nsis/English.nsh"}\n  }}}\n}\n' \
    "$languages" >"$root/apps/desktop/src-tauri/tauri.windows.conf.json"
  {
    printf '; fixture\n\n'
    local key
    for key in $KEYS; do
      [[ "$key" == "$skip_key" ]] && continue
      # shellcheck disable=SC2016 # literal NSIS variable syntax
      printf 'LangString %s ${%s} "text"\n' "$key" "$identifier"
    done
  } >"$root/apps/desktop/src-tauri/nsis/English.nsh"
}

expect_ok() {
  local name="$1"
  local root="$2"
  if ! "$SCRIPT" "$root" >/dev/null 2>&1; then
    echo "test-check-nsis-languages: $name: expected success" >&2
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

echo "== happy path =="
write_repo "$TMP/ok" '"English", "SimpChinese"' LANG_ENGLISH
expect_ok "single-file" "$TMP/ok"

echo "== unknown language =="
write_repo "$TMP/unknown" '"English", "Klingon"' LANG_ENGLISH
expect_fail "unknown-language" "$TMP/unknown" "not a language tauri-bundler ships"

echo "== missing template key =="
write_repo "$TMP/missing" '"English"' LANG_ENGLISH noPermissionToCloseApp
expect_fail "missing-key" "$TMP/missing" "LangString noPermissionToCloseApp is defined 0 times"

echo "== duplicated key =="
write_repo "$TMP/dup" '"English"' LANG_ENGLISH
# shellcheck disable=SC2016 # literal NSIS variable syntax
printf 'LangString deleteAppData ${LANG_ENGLISH} "again"\n' \
  >>"$TMP/dup/apps/desktop/src-tauri/nsis/English.nsh"
expect_fail "duplicate" "$TMP/dup" "LangString deleteAppData is defined 2 times"

echo "== custom file not in languages =="
write_repo "$TMP/orphan" '"English"' LANG_ENGLISH
python3 - "$TMP/orphan/apps/desktop/src-tauri/tauri.windows.conf.json" <<'PY'
import json
import sys

path = sys.argv[1]
conf = json.load(open(path))
conf["bundle"]["windows"]["nsis"]["customLanguageFiles"] = {"German": "nsis/German.nsh"}
open(path, "w").write(json.dumps(conf))
PY
expect_fail "orphan-file" "$TMP/orphan" "has a custom language file but is not listed"

echo "== mixed LANG_ identifiers =="
write_repo "$TMP/mixed" '"English"' LANG_ENGLISH
# shellcheck disable=SC2016 # literal NSIS variable syntax
printf 'LangString extraCopy ${LANG_GERMAN} "mixed"\n' \
  >>"$TMP/mixed/apps/desktop/src-tauri/nsis/English.nsh"
expect_fail "mixed-identifiers" "$TMP/mixed" "mixes LANG_* identifiers"

echo "== installer hooks are skipped =="
write_repo "$TMP/hooks" '"English"' LANG_ENGLISH
printf '!macro NSIS_HOOK_PREINSTALL\n!macroend\n' \
  >"$TMP/hooks/apps/desktop/src-tauri/nsis/installer-hooks.nsh"
expect_ok "hooks-skipped" "$TMP/hooks"

echo "test-check-nsis-languages: OK"
