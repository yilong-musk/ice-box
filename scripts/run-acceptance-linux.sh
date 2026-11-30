#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Run Linux acceptance: automated gate + headless acceptance + live (--ignored) tests.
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

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "Skip live Linux tests (not Linux)"
  exit 0
fi

if [[ ! -x third_party/sing-box/linux-x86_64/sing-box && ! -x third_party/sing-box/linux-aarch64/sing-box ]]; then
  echo "ERROR: sing-box binary missing — run ./scripts/fetch-singbox.sh" >&2
  exit 1
fi

if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}${DBUS_SESSION_BUS_ADDRESS:-}" ]]; then
  echo ""
  echo "========== Linux desktop proxy roundtrip =========="
  cargo_test_selected -p ice-proxy-sys backup_apply_restore_roundtrip -- --ignored --nocapture
  cargo_test_selected -p ice-proxy-sys restore_preserves_prior_user_proxy -- --ignored --nocapture
else
  echo "Skip live desktop proxy tests (no graphical/D-Bus session)"
fi

echo ""
echo "========== live acceptance (sing-box + mixed) =========="
cargo_test_selected -p ice-runtime --lib acceptance::live:: -- --ignored --nocapture

echo ""
echo "========== Manual only (not automated) =========="
echo "  - Desktop tray icon / menu actions / window hide-reopen via single-instance"
echo "  - .deb install (sudo apt install ./ice-box_*.deb) -> verify Update shows Download"
echo "  - .AppImage launch -> verify Launch at login writes \$APPIMAGE to ~/.config/autostart/"
echo ""
echo "Linux acceptance run: OK (automated + live)"
