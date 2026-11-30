#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Run macOS acceptance: automated gate + headless acceptance + live (--ignored) tests.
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

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "Skip live macOS tests (not Darwin)"
  exit 0
fi

if [[ ! -x third_party/sing-box/darwin-aarch64/sing-box && ! -x third_party/sing-box/darwin-x86_64/sing-box ]]; then
  echo "ERROR: sing-box binary missing — run ./scripts/fetch-singbox.sh" >&2
  exit 1
fi

echo ""
echo "========== system proxy roundtrip =========="
cargo_test_selected -p ice-proxy-sys backup_apply_restore_roundtrip -- --ignored --nocapture
cargo_test_selected -p ice-proxy-sys restore_preserves_prior_user_proxy -- --ignored --nocapture

echo ""
echo "========== live acceptance (sing-box + proxy) =========="
cargo_test_selected -p ice-runtime --lib acceptance::live:: -- --ignored --nocapture

echo ""
echo "========== system proxy restore check (after live tests) =========="
cargo_test_selected -p ice-proxy-sys backup_apply_restore_roundtrip -- --ignored --nocapture

echo ""
echo "========== Manual only (not automated) =========="
echo "  Tray: hide on close / quit from the tray / tray menu proxy toggle, mode switch, subscription switch, and node switch (nested submenus) / live speed readout beside the icon (two rows, refresh every second while the proxy service is running; after stop show 0.0 in grey instead of disappearing; also grey when only the core is running; no leading zeros; fixed width so it does not jitter) / the three Settings system-tray-icon modes (icon + speed, icon only, speed only) apply immediately and persist — needs a GUI; confirm visually with npm run dev"
echo "  Bundle: launch the packaged .app — open target/release/bundle/macos/ice-box.app"
echo ""
echo "macOS acceptance run: OK (automated + live)"
