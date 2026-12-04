#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Run the workspace cargo-deny audit and the three crate dependency boundary
# checks. Every check runs even when an earlier one fails, so one run reports
# them all.
#
# Usage: scripts/cargo-deny-audit.sh
# Install the pinned binary with scripts/install-cargo-deny.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if ! command -v cargo-deny >/dev/null 2>&1; then
  echo "cargo-deny-audit: cargo-deny is not installed (scripts/install-cargo-deny.sh)" >&2
  exit 1
fi

failed=()
run_check() {
  local label="$1"
  shift
  echo "== $label =="
  if ! cargo-deny --log-level warn "$@"; then
    failed+=("$label")
  fi
}

run_check "cargo deny" \
  --manifest-path Cargo.toml --all-features \
  check advisories bans licenses sources

# deny/headless.toml keeps Tauri and GUI toolkits out of the headless crates;
# deny/ice-app.toml keeps Tauri and desktop capture out of ice-app.
run_check "dependency boundaries (ice-runtime)" \
  --manifest-path crates/ice-runtime/Cargo.toml --config deny/headless.toml \
  check bans

run_check "dependency boundaries (ice-cli)" \
  --manifest-path crates/ice-cli/Cargo.toml --config deny/headless.toml \
  check bans

run_check "dependency boundaries (ice-app)" \
  --manifest-path crates/ice-app/Cargo.toml --config deny/ice-app.toml \
  check bans

if [[ "${#failed[@]}" -gt 0 ]]; then
  printf 'cargo-deny-audit: failed checks:\n' >&2
  printf '  - %s\n' "${failed[@]}" >&2
  exit 1
fi
