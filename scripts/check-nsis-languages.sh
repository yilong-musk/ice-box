#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Check the NSIS installer's language configuration against the bundled
# tauri-bundler template.
#
# Every message key the template uses must be defined by every custom language
# file, and every language in `languages` must be one tauri-bundler ships
# installer strings for. A missing key or an unknown language name builds an
# installer with blank pages or an English-only wizard.
#
# Usage: scripts/check-nsis-languages.sh [repo-root]
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"
CONF="$ROOT/apps/desktop/src-tauri/tauri.windows.conf.json"
NSIS_DIR="$ROOT/apps/desktop/src-tauri/nsis"

# Languages tauri-bundler ships installer strings for. A name outside this set
# either falls back to English pages or fails the bundle step.
TAURI_LANGUAGES="Arabic Bulgarian Dutch English Farsi French German Hebrew Italian Japanese Korean Norwegian Portuguese PortugueseBR Russian SimpChinese Spanish SpanishInternational Swedish TradChinese Turkish Ukrainian Vietnamese"

# LangString keys the bundled template consumes. `chooseHowToInstall` is the
# current spelling; the misspelled `choowHowToInstall` is only a fallback.
TEMPLATE_KEYS="addOrReinstall alreadyInstalled alreadyInstalledLong appRunning appRunningOkKill chooseHowToInstall chooseMaintenanceOption createDesktop deleteAppData dontUninstall dontUninstallDowngrade failedToKillApp newerVersionInstalled noPermissionToCloseApp older olderOrUnknownVersionInstalled silentDowngrades unableToUninstall uninstallApp uninstallBeforeInstalling unknown"

fail() {
  echo "check-nsis-languages: $*" >&2
  exit 1
}

[[ -f "$CONF" ]] || fail "missing $CONF"
command -v python3 >/dev/null 2>&1 || fail "python3 is required"

languages="$(python3 - "$CONF" <<'PY'
import json
import sys

conf = json.load(open(sys.argv[1]))
for name in conf["bundle"]["windows"]["nsis"]["languages"]:
    print(name)
PY
)" || fail "cannot read nsis languages from $CONF"
[[ -n "$languages" ]] || fail "no nsis languages configured"

# One language per line for the membership tests below.
tauri_languages="$(tr ' ' '\n' <<<"$TAURI_LANGUAGES")"

while IFS= read -r language; do
  [[ -n "$language" ]] || continue
  grep -qx -- "$language" <<<"$tauri_languages" ||
    fail "$language is not a language tauri-bundler ships installer strings for"
done <<<"$languages"

custom="$(python3 - "$CONF" <<'PY'
import json
import sys

conf = json.load(open(sys.argv[1]))
for name in conf["bundle"]["windows"]["nsis"].get("customLanguageFiles", {}):
    print(name)
PY
)" || fail "cannot read customLanguageFiles from $CONF"

while IFS= read -r language; do
  [[ -n "$language" ]] || continue
  grep -qx -- "$language" <<<"$languages" ||
    fail "$language has a custom language file but is not listed in languages"
done <<<"$custom"

shopt -s nullglob
files=("$NSIS_DIR"/*.nsh)
[[ "${#files[@]}" -gt 0 ]] || fail "no .nsh files under $NSIS_DIR"

for file in "${files[@]}"; do
  name="$(basename "$file")"
  # `installer-hooks.nsh` is not a translation bundle.
  [[ "$name" == installer-*.nsh ]] && continue
  for key in $TEMPLATE_KEYS; do
    count="$(grep -c "^LangString $key " "$file" || true)"
    [[ "$count" == "1" ]] ||
      fail "$name: LangString $key is defined $count times (expected 1)"
  done
  identifiers="$(grep -o 'LANG_[A-Z]*' "$file" | sort -u)"
  identifier_count="$(grep -c . <<<"$identifiers" || true)"
  [[ "$identifier_count" == "1" ]] ||
    fail "$name: mixes LANG_* identifiers ($(tr '\n' ' ' <<<"$identifiers"))"
done

echo "check-nsis-languages: OK (${#files[@]} language files)"
