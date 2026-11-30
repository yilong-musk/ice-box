#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# macOS TUN live acceptance (`docs/testing.md`).
#
# Two runner modes:
#
# 1. Dev `sudo` runner: the
#    bundled sing-box runs elevated through `sudo -n`, so this mode
#    requires a cached root credential (`sudo -v` in a terminal) or a
#    NOPASSWD rule. No interactive password prompt is issued by the test
#    itself.
#
# 2. Helper path: `--helper` installs the helper
#    daemon (scripts/install-helper-macos.sh), then runs the same enable →
#    traffic → disable roundtrip through the helper IPC, then uninstalls it.
#
# The ordinary gates (scripts/gate-local.sh / gate.sh) stay non-privileged
# and never mutate host routes or proxy settings; this script is the
# explicit, destructive live suite.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
# shellcheck source=scripts/cargo-test-lib.sh
source "$ROOT/scripts/cargo-test-lib.sh"

MODE="sudo"
if [[ "${1:-}" == "--helper" ]]; then
  MODE="helper"
fi

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "TUN live acceptance is macOS-only (Windows gate pending)" >&2
  exit 1
fi

if [[ ! -x third_party/sing-box/darwin-aarch64/sing-box && ! -x third_party/sing-box/darwin-x86_64/sing-box ]]; then
  echo "ERROR: sing-box binary missing — run ./scripts/fetch-singbox.sh" >&2
  exit 1
fi

if [[ "$MODE" == "sudo" ]]; then
  echo "== preflight: sudo -n (cached credential or NOPASSWD) =="
  if ! sudo -n true 2>/dev/null; then
    cat >&2 <<'EOF'
ERROR: the dev sudo runner needs root without an interactive prompt.
Run `sudo -v` once in this terminal (or add a NOPASSWD rule) and retry.
EOF
    exit 1
  fi

  echo ""
  echo "== TUN enable -> mixed curl -> disable -> adapter removal =="
  ICE_BOX_TUN_DEV_SUDO=1 cargo_test_selected -p ice-runtime --lib acceptance::live::live_tun_enable_curl_disable -- --ignored --nocapture
else
  echo "== installing the privileged helper (T5) =="
  DATA_DIR="$HOME/Library/Application Support/com.yilong-musk.icebox"
  mkdir -p "$DATA_DIR"
  cleanup_helper() {
    echo ""
    echo "== uninstalling the privileged helper (cleanup) =="
    bash scripts/uninstall-helper-macos.sh "$DATA_DIR" || true
  }
  trap cleanup_helper EXIT

  bash scripts/install-helper-macos.sh "$DATA_DIR"

  echo ""
  echo "== TUN enable/disable through the helper IPC =="
  ICE_BOX_TUN_LIVE_DATA_DIR="$DATA_DIR" \
  cargo_test_selected -p ice-runtime --lib acceptance::live::live_tun_via_helper -- --ignored --nocapture

  trap - EXIT
  echo ""
  echo "== uninstalling the privileged helper =="
  bash scripts/uninstall-helper-macos.sh "$DATA_DIR"
fi

echo ""
echo "macOS TUN acceptance: OK (mode: $MODE)"
