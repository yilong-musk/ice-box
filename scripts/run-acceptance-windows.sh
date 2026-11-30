#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Run Windows acceptance (Git Bash): automated gate + headless acceptance + live (--ignored) tests.
# Live steps mutate the real WinInet Internet Settings and spawn real sing-box;
# run only on a Windows host you are willing to let the script restore.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
# shellcheck source=scripts/cargo-test-lib.sh
source "$ROOT/scripts/cargo-test-lib.sh"

echo "========== workspace gate =========="
bash scripts/gate.sh

echo ""
echo "========== headless acceptance =========="
cargo_test_selected -p ice-runtime --lib acceptance::tests:: -- --nocapture

if [[ "${OS:-}" != "Windows_NT" ]]; then
  echo "Skip live Windows tests (not Windows)"
  exit 0
fi

if [[ ! -x third_party/sing-box/windows-x86_64/sing-box.exe ]]; then
  echo "ERROR: sing-box.exe missing — run ./scripts/fetch-singbox.sh win" >&2
  exit 1
fi

echo ""
echo "========== WinInet proxy roundtrip =========="
cargo_test_selected -p ice-proxy-sys backup_apply_restore_roundtrip -- --ignored --nocapture
cargo_test_selected -p ice-proxy-sys restore_preserves_prior_user_proxy -- --ignored --nocapture

echo ""
echo "========== live acceptance (sing-box + mode switching via Clash API) =========="
cargo_test_selected -p ice-runtime --lib acceptance::live:: -- --ignored --nocapture

echo ""
echo "========== WinInet restore check (after live tests) =========="
cargo_test_selected -p ice-proxy-sys backup_apply_restore_roundtrip -- --ignored --nocapture

echo ""
echo "========== Manual only (not automated) =========="
echo "  Installer: npm run build:win → NSIS; sing-box.exe must land in the install dir"
echo "  Tray / hide on close / tray menu proxy toggle, mode switch, subscription switch, and node switch (nested submenus) — confirm visually after npm run dev:win"
echo "  System proxy on/off from UI; mode switch while downloading"
echo ""
echo "Windows acceptance run: OK (automated + live)"
