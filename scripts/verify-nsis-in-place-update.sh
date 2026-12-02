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
# Usage: scripts/verify-nsis-in-place-update.sh <installer.exe> [--force]
#
# The check drives a real installer, so it needs the real registry keys and
# writes a real install into a temporary directory. Every key it touches is
# snapshotted first and restored on exit. It only runs on CI by default; pass
# `--force` to run it on a development machine, and be aware that it will
# briefly move the current identity key.
set -euo pipefail

INSTALLER=""
FORCE=0
for arg in "$@"; do
  case "$arg" in
  --force) FORCE=1 ;;
  *) INSTALLER="$arg" ;;
  esac
done

case "$(uname -s)" in
MINGW* | MSYS* | CYGWIN*) ;;
*)
  echo "verify-nsis-in-place-update: skipped (not Windows)"
  exit 0
  ;;
esac

if [[ -z "${CI:-}" ]] && [[ "$FORCE" == 0 ]]; then
  echo "verify-nsis-in-place-update: skipped (not CI; pass --force to run)"
  exit 0
fi

[[ -f "$INSTALLER" ]] || {
  echo "verify-nsis-in-place-update: missing installer: ${INSTALLER:-<none>}" >&2
  exit 1
}

# `powershell.exe` exits 1 when a cmdlet writes a non-terminating error, and
# `Remove-Item` does that for a path that does not exist even under
# `-ErrorAction SilentlyContinue`. Callers under `set -e` must not inherit it,
# so every call here is explicit about failure.
ps() {
  command powershell.exe -NoProfile -NonInteractive -Command "\$ErrorActionPreference = 'Stop'; \$ProgressPreference = 'SilentlyContinue'; $1"
}

ps_quiet() {
  command powershell.exe -NoProfile -NonInteractive -Command "\$ErrorActionPreference = 'SilentlyContinue'; \$ProgressPreference = 'SilentlyContinue'; $1" || true
}

# Keys the installer reads or writes. The manufacturer key comes from
# `bundle.publisher`; the identity key is the one the app writes before an
# update and the one `scripts/check-nsis-install-identity.sh` freezes.
LEGACY_KEYS=(
  'HKCU\Software\yilong-musk\ice-box'
  'HKCU\Software\supreulu\ice-box'
)
IDENTITY_KEY='HKCU\Software\ice-box\ice-box'
UNINSTALL_KEY='HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\ice-box'

WORK="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-nsis-inplace-XXXXXX")"
SNAPSHOT="$WORK/registry"
mkdir -p "$SNAPSHOT" "$WORK/legacy install"
OLD="$WORK/legacy install"
OLD_WIN="$(cygpath -w "$OLD")"

# Export a key before touching it. The manifest records which keys existed so
# the restore can delete the rest; a key that never existed is simply removed.
snapshot_key() {
  local key="$1"
  local name="$2"
  if ps_quiet "Test-Path 'Registry::HKEY_CURRENT_USER\\${key#HKCU\\}'" | grep -qi true; then
    local file
    file="$(cygpath -w "$SNAPSHOT/$name.reg")"
    ps "reg.exe export '$key' '$file' /y | Out-Null"
    printf '%s\n' "$key" >>"$SNAPSHOT/present"
  fi
}

restore_keys() {
  ps_quiet "foreach (\$k in @('$UNINSTALL_KEY','$IDENTITY_KEY','${LEGACY_KEYS[0]}','${LEGACY_KEYS[1]}')) {
    if (Test-Path \$k) { Remove-Item -Path \$k -Recurse -Force -ErrorAction SilentlyContinue }
  }"
  [[ -f "$SNAPSHOT/present" ]] || return 0
  local key file
  while IFS= read -r key; do
    [[ -n "$key" ]] || continue
    case "$key" in
    *yilong-musk*) file=legacy-yilong-musk ;;
    *supreulu*) file=legacy-supreulu ;;
    *Uninstall*) file=uninstall ;;
    *) file=identity ;;
    esac
    ps_quiet "reg.exe import '$(cygpath -w "$SNAPSHOT/$file.reg")' 2>&1 | Out-Null"
  done <"$SNAPSHOT/present"
}

cleanup() {
  restore_keys
  rm -rf "$WORK"
}
trap cleanup EXIT

snapshot_key "${LEGACY_KEYS[0]}" "legacy-yilong-musk"
snapshot_key "${LEGACY_KEYS[1]}" "legacy-supreulu"
snapshot_key "$IDENTITY_KEY" "identity"
snapshot_key "$UNINSTALL_KEY" "uninstall"

# A previous release in a directory the current identity does not resolve to.
printf 'stale-placeholder\n' >"$OLD/ice-box.exe"
ps "New-Item -Path 'HKCU:\Software\yilong-musk\ice-box' -Force | Out-Null
Set-ItemProperty -Path 'HKCU:\Software\yilong-musk\ice-box' -Name '(default)' -Value '$OLD_WIN'"
ps_quiet "Remove-Item -Path 'HKCU:\Software\ice-box\ice-box' -Recurse -Force -ErrorAction SilentlyContinue"

# A second copy means the installer lost the previous directory again. Compare
# against the state before the install: the runner may already carry one.
second="$(ps "Join-Path \$env:LOCALAPPDATA 'ice-box'" | tr -d '\r')"
second_unix="$(cygpath -u "$second")"
had_second=0
[[ -d "$second_unix" ]] && had_second=1

echo "== install over a pre-0.4.2 layout =="
# `/S` is silent: the runner has no desktop, so passive `/P` would open a
# progress window and wait for an interaction that never comes. `/ARGS` is what
# the updater forwards, so it is exercised too. `MSYS2_ARG_CONV_EXCL` keeps Git
# Bash from rewriting the flags into paths, and the installer is invoked through
# its path because Git Bash does not search `.`.
case "$INSTALLER" in
*/* | [A-Za-z]:*) INSTALLER_PATH="$INSTALLER" ;;
*) INSTALLER_PATH="./$INSTALLER" ;;
esac
MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' "$INSTALLER_PATH" /S &
installer_pid=$!

# A hung installer must fail the check, not stall the job. `timeout(1)` is not in
# Git Bash, so poll and kill.
deadline=$((SECONDS + 300))
while kill -0 "$installer_pid" 2>/dev/null; do
  if ((SECONDS >= deadline)); then
    echo "verify-nsis-in-place-update: installer did not exit within 300s" >&2
    kill -9 "$installer_pid" 2>/dev/null || true
    exit 1
  fi
  sleep 2
done
wait "$installer_pid" || true

# The installer may hand off to a helper before the files are visible; give it
# a bounded moment instead of racing it.
for _ in $(seq 1 60); do
  [[ -s "$OLD/ice-box.exe" ]] && [[ -f "$OLD/uninstall.exe" ]] && break
  sleep 1
done

if grep -qx 'stale-placeholder' "$OLD/ice-box.exe" 2>/dev/null; then
  echo "verify-nsis-in-place-update: $OLD still holds the placeholder binary" >&2
  echo "the installer did not replace the previous installation" >&2
  echo "installed directory is now: $(ps "(Get-Item 'HKCU:\Software\ice-box\ice-box' -ErrorAction SilentlyContinue).GetValue('')" | tr -d '\r')" >&2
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

recorded="$(ps "(Get-Item 'HKCU:\Software\ice-box\ice-box').GetValue('')" | tr -d '\r')"
if [[ "${recorded,,}" != "${OLD_WIN,,}" ]]; then
  echo "verify-nsis-in-place-update: install directory recorded as '$recorded' (expected '$OLD_WIN')" >&2
  exit 1
fi

if [[ "$had_second" == 0 ]] && [[ -d "$second_unix" ]]; then
  echo "verify-nsis-in-place-update: a second copy appeared in $second" >&2
  exit 1
fi

echo "verify-nsis-in-place-update: OK (replaced $OLD in place)"
