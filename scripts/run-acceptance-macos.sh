#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Run macOS acceptance: automated gate + headless G9 + live (--ignored) tests.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

echo "========== G9.10 workspace gate =========="
bash scripts/gate.sh

echo ""
echo "========== G9.1 / G9.6 / G9.7 (headless) =========="
cargo test -p ice-box --lib 'g9_' -- --nocapture

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "Skip live macOS tests (not Darwin)"
  exit 0
fi

if [[ ! -x third_party/sing-box/darwin-aarch64/sing-box && ! -x third_party/sing-box/darwin-x86_64/sing-box ]]; then
  echo "ERROR: sing-box binary missing — run ./scripts/fetch-singbox.sh" >&2
  exit 1
fi

echo ""
echo "========== G4.3 then G4.4 (proxy roundtrip) =========="
cargo test -p ice-proxy-sys g4_3 -- --ignored --nocapture
cargo test -p ice-proxy-sys g4_4 -- --ignored --nocapture

echo ""
echo "========== G9 live (sing-box + proxy) =========="
cargo test -p ice-box --lib 'live::' -- --ignored --nocapture

echo ""
echo "========== G4.3 restore check (after live tests) =========="
cargo test -p ice-proxy-sys g4_3 -- --ignored --nocapture

echo ""
echo "========== Manual only (not automated) =========="
echo "  G9.9  Hide on close / quit from the tray / tray menu proxy toggle, mode switch, subscription switch, and node switch (nested submenus) / live speed readout beside the icon (two rows, refresh every second while the proxy service is running; after stop show 0.0 in grey instead of disappearing; also grey when only the core is running; no leading zeros; fixed width so it does not jitter) / the three Settings system-tray-icon modes (icon + speed, icon only, speed only) apply immediately and persist — needs a GUI; confirm visually with npm run dev"
echo "  G8.4  Launch the packaged .app — open target/release/bundle/macos/ice-box.app"
echo ""
echo "macOS acceptance run: OK (automated + live)"
