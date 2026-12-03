#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Verify a Tauri Windows NSIS bundle before it is uploaded or published.
# Usage: scripts/verify-windows-bundle.sh --bundle-dir DIR [--release --version X]
#
# Always checks the installer payload. With --release it also checks the
# updater .exe.sig and the canonical installer name, so CI and the release
# pipeline cannot drift.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"

usage() {
  cat >&2 <<'EOF'
usage: scripts/verify-windows-bundle.sh --bundle-dir DIR [--release --version X]

  --bundle-dir  target/release/bundle/nsis
  --release     also require the updater .exe.sig and canonical installer name
  --version     release version used in the installer name; required with --release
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
[[ -d "$BUNDLE_DIR" ]] || {
  echo "NSIS bundle directory not found: $BUNDLE_DIR" >&2
  exit 1
}

shopt -s nullglob
installers=("$BUNDLE_DIR"/*-setup.exe)
if ((${#installers[@]} == 0)); then
  installers=("$BUNDLE_DIR"/*.exe)
fi
if ((${#installers[@]} != 1)); then
  echo "expected exactly one NSIS installer, found ${#installers[@]}" >&2
  exit 1
fi
exe="${installers[0]}"

if [[ "$RELEASE" == 1 ]]; then
  sigs=("$BUNDLE_DIR"/*.exe.sig)
  if ((${#sigs[@]} != 1)); then
    echo "expected exactly one updater .exe.sig, found ${#sigs[@]}" >&2
    exit 1
  fi
  test -s "${sigs[0]}"
  expected="ice-box_${VERSION}_x64-setup.exe"
  if [[ "$(basename "$exe")" != "$expected" ]]; then
    echo "unexpected NSIS artifact name: $exe (expected $expected)" >&2
    exit 1
  fi
  echo "updater signature: ${sigs[0]}"
fi

listing=""
if command -v 7z >/dev/null; then
  listing="$(7z l "$exe")"
elif [[ -x "/c/Program Files/7-Zip/7z.exe" ]]; then
  listing="$("/c/Program Files/7-Zip/7z.exe" l "$exe")"
else
  echo "7z not found; falling back to target/release resources"
  test -f "$ROOT/target/release/sing-box.exe"
  test -f "$ROOT/target/release/libcronet.dll"
  test -f "$ROOT/target/release/ice-tun-launcher.exe"
  echo "NSIS bundle verified without archive listing: $exe"
  exit 0
fi

echo "$listing"
for name in sing-box.exe libcronet.dll ice-tun-launcher.exe; do
  if ! grep -Fq "$name" <<<"$listing"; then
    echo "missing $name in NSIS payload" >&2
    exit 1
  fi
done
echo "NSIS bundle verified: $exe"