#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Check that the Windows installer's install identity is frozen.
#
# The NSIS template remembers the install directory under
# `HKCU\Software\<manufacturer>\<productName>`, where `manufacturer` is
# `bundle.publisher` and otherwise the second segment of the identifier. Moving
# either value makes the next installer look under a fresh key, miss the
# previous directory, and install *beside* it: releases stop replacing each
# other and two versions share one `Uninstall\ice-box` key. That is what
# shipped in 0.4.2 (publisher went from the identifier default to "ice-box").
#
# The installer hooks adopt the pre-0.4.2 keys, but no hook can recover an
# identity that moves again. Changing these values needs a migration plan.
#
# Usage: scripts/check-nsis-install-identity.sh [repo-root]
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"
CONF="$ROOT/apps/desktop/src-tauri/tauri.conf.json"
WINDOWS_CONF="$ROOT/apps/desktop/src-tauri/tauri.windows.conf.json"

# Frozen installer identity. Points at the install directory key and the
# `Uninstall\ice-box` key every release since 0.4.2 writes.
EXPECTED_MANUFACTURER="ice-box"
EXPECTED_PRODUCT="ice-box"

fail() {
  echo "check-nsis-install-identity: $*" >&2
  exit 1
}

[[ -f "$CONF" ]] || fail "missing $CONF"
command -v python3 >/dev/null 2>&1 || fail "python3 is required"

read -r manufacturer product < <(python3 - "$CONF" <<'PY'
import json
import sys

conf = json.load(open(sys.argv[1]))
manufacturer = conf["bundle"].get("publisher") or conf["identifier"].split(".")[1]
print(manufacturer, conf["productName"])
PY
) || fail "cannot read the bundle identity from $CONF"

[[ "$manufacturer" == "$EXPECTED_MANUFACTURER" ]] ||
  fail "publisher resolves to '$manufacturer' (expected '$EXPECTED_MANUFACTURER'); the NSIS install directory key would move to Software\\$manufacturer\\$product"
[[ "$product" == "$EXPECTED_PRODUCT" ]] ||
  fail "productName is '$product' (expected '$EXPECTED_PRODUCT'); the NSIS install directory and uninstall keys would move"

# The hooks only run under the names tauri-bundler expands. `customInstall` /
# `customUnInstall` are never inserted, so a hook written that way does nothing.
hook_rel="$(python3 - "$WINDOWS_CONF" <<'PY'
import json
import sys

print(json.load(open(sys.argv[1]))["bundle"]["windows"]["nsis"]["installerHooks"])
PY
)" || fail "cannot read installerHooks from $WINDOWS_CONF"
hook="$ROOT/apps/desktop/src-tauri/${hook_rel#./}"
[[ -f "$hook" ]] || fail "installerHooks points at a missing file: $hook_rel"

for macro in NSIS_HOOK_PREINSTALL NSIS_HOOK_POSTINSTALL NSIS_HOOK_PREUNINSTALL; do
  grep -q "^!macro $macro\$" "$hook" ||
    fail "$hook_rel does not define $macro; tauri-bundler never runs that hook"
done

for dead in customInstall customUnInstall; do
  if grep -q "^!macro $dead\$" "$hook"; then
    fail "$hook_rel defines $dead, which tauri-bundler never expands; use NSIS_HOOK_* instead"
  fi
done

printf 'check-nsis-install-identity: OK (Software\\%s\\%s)\n' "$manufacturer" "$product"
