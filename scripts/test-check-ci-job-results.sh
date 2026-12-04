#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/check-ci-job-results.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/scripts/check-ci-job-results.sh"

fail() {
  echo "test-check-ci-job-results: $*" >&2
  exit 1
}

# run <website_only> <docs_only> <website_deps> <changes> <gate> <audit>
#     <linux> <android> <macos-test> <macos-build> <windows-test> <windows-build>
run() {
  WEBSITE_ONLY="$1" \
    DOCS_ONLY="$2" \
    WEBSITE_DEPS="$3" \
    RESULT_CHANGES="$4" \
    RESULT_GATE="$5" \
    RESULT_AUDIT="$6" \
    RESULT_LINUX="$7" \
    RESULT_ANDROID="$8" \
    RESULT_MACOS_TEST="$9" \
    RESULT_MACOS_BUILD="${10}" \
    RESULT_WINDOWS_TEST="${11}" \
    RESULT_WINDOWS_BUILD="${12}" \
    bash "$SCRIPT"
}

expect_ok() {
  local label="$1"
  shift
  local out
  out="$("$@" 2>&1)" || fail "$label: expected success: $out"
}

expect_fail() {
  local label="$1"
  local needle="$2"
  shift 2
  local out
  if out="$("$@" 2>&1)"; then
    fail "$label: expected failure"
  fi
  grep -Fq "$needle" <<<"$out" || fail "$label: expected '$needle', got: $out"
}

ok6=(success success success success success success)
skip6=(skipped skipped skipped skipped skipped skipped)

echo "== full =="
expect_ok "full" run false false false success success success "${ok6[@]}"
expect_fail "full audit skipped" "audit was skipped" run false false false success success skipped "${ok6[@]}"
expect_fail "full audit failed" "audit result is failure" run false false false success success failure "${ok6[@]}"
expect_fail "full linux skipped" "Linux builds was skipped" run false false false success success success skipped success success success success success
expect_fail "full macos failed" "test (macOS) result is failure" run false false false success success success success success failure success success success

echo "== changes did not succeed =="
# Outputs of a failed `changes` job are empty, so no skip is allowed.
expect_fail "changes failed" "changes result is failure" run "" "" "" failure skipped skipped "${skip6[@]}"
expect_fail "changes cancelled" "changes result is cancelled" run "" "" "" cancelled skipped skipped "${skip6[@]}"

echo "== website-only =="
expect_ok "website" run true false false success success skipped "${skip6[@]}"
expect_ok "website audit ran" run true false false success success success "${skip6[@]}"
expect_fail "website gate failed" "gate (linux) result is failure" run true false false success failure skipped "${skip6[@]}"
expect_fail "website linux failed" "Linux builds result is failure" run true false false success success skipped failure skipped skipped skipped skipped skipped
expect_ok "website deps" run true false true success success success "${skip6[@]}"
expect_fail "website deps audit skipped" "audit was skipped" run true false true success success skipped "${skip6[@]}"
expect_fail "website deps audit failed" "audit result is failure" run true false true success success failure "${skip6[@]}"
expect_fail "website unknown deps audit skipped" "audit was skipped" run true false "" success success skipped "${skip6[@]}"

echo "== docs-only =="
expect_ok "docs" run false true false success success skipped "${skip6[@]}"
expect_fail "docs gate failed" "gate (linux) result is failure" run false true false success failure skipped "${skip6[@]}"
expect_fail "docs audit failed" "audit result is failure" run false true false success success failure "${skip6[@]}"
expect_fail "docs linux failed" "Linux builds result is failure" run false true false success success skipped failure skipped skipped skipped skipped skipped
expect_ok "website and docs" run true true false success success skipped "${skip6[@]}"

echo "test-check-ci-job-results: OK"
