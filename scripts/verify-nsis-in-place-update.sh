#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Prove the Windows installer replaces an existing install in place.
#
# 0.4.2 changed `bundle.publisher`, which moved the `HKCU\Software\<manufacturer>\
# <productName>` key the NSIS template reads the previous install directory from.
# The installer then missed the old directory and installed beside it. This runs
# the built installer with `/S /UPDATE` against a fake pre-0.4.2 layout and fails
# unless the new files land in that directory.
#
# Usage: scripts/verify-nsis-in-place-update.sh <installer.exe>
#
# Windows only; elsewhere it exits 0 without checking (NSIS is a Windows-only
# artifact).
set -euo pipefail

INSTALLER="${1:-}"

case "$(uname -s)" in
MINGW* | MSYS* | CYGWIN*) ;;
*)
  echo "verify-nsis-in-place-update: skipped (not Windows)"
  exit 0
  ;;
esac

[[ -f "$INSTALLER" ]] || {
  echo "verify-nsis-in-place-update: missing installer: ${INSTALLER:-<none>}" >&2
  exit 1
}

powershell() { command powershell.exe -NoProfile -NonInteractive -Command "$1"; }

LEGACY_KEY='HKCU:\Software\yilong-musk\ice-box'
IDENTITY_KEY='HKCU:\Software\ice-box\ice-box'
UNINSTALL_KEY='HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\ice-box'

WORK="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-nsis-inplace-XXXXXX")"
OLD="$WORK/legacy install"
mkdir -p "$OLD"
OLD_WIN="$(cygpath -w "$OLD")"

cleanup() {
  # Leave no install or key behind on the runner.
  powershell "
    foreach (\$k in @('$UNINSTALL_KEY','$IDENTITY_KEY','$LEGACY_KEY')) {
      Remove-Item -Path \$k -Recurse -Force -ErrorAction SilentlyContinue
    }
  " >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

# A previous release in a directory the current identity does not resolve to.
printf 'stale-placeholder\n' >"$OLD/ice-box.exe"
powershell "New-Item -Path '$LEGACY_KEY' -Force | Out-Null; Set-ItemProperty -Path '$LEGACY_KEY' -Name '(default)' -Value '$OLD_WIN'"
powershell "Remove-Item -Path '$IDENTITY_KEY' -Recurse -Force -ErrorAction SilentlyContinue"

echo "== install over a pre-0.4.2 layout =="
# `/S` silent and `/UPDATE` are the modes the in-app updater uses. MSYS must not
# rewrite `/S` and `/UPDATE` into paths.
MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' "$INSTALLER" /S /UPDATE

if grep -qx 'stale-placeholder' "$OLD/ice-box.exe" 2>/dev/null; then
  echo "verify-nsis-in-place-update: $OLD still holds the placeholder binary" >&2
  echo "the installer did not replace the previous installation" >&2
  exit 1
fi
[[ -s "$OLD/ice-box.exe" ]] || {
  echo "verify-nsis-in-place-update: no ice-box.exe in $OLD" >&2
  exit 1
}
[[ -f "$OLD/uninstall.exe" ]] || {
  echo "verify-nsis-in-place-update: no uninstall.exe written to $OLD" >&2
  exit 1
}

recorded="$(powershell "(Get-Item '$IDENTITY_KEY').GetValue('')" | tr -d '\r')"
if [[ "${recorded,,}" != "${OLD_WIN,,}" ]]; then
  echo "verify-nsis-in-place-update: install directory recorded as '$recorded' (expected '$OLD_WIN')" >&2
  exit 1
fi

# A second copy means the installer lost the previous directory again.
second="$(powershell "(Join-Path \$env:LOCALAPPDATA 'ice-box')")"
if [[ -d "$(cygpath -u "$(printf '%s' "$second" | tr -d '\r')")" ]]; then
  echo "verify-nsis-in-place-update: a second copy appeared in $second" >&2
  exit 1
fi

echo "verify-nsis-in-place-update: OK (replaced $OLD in place)"
