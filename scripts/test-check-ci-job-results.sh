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

run_ci() {
  MODE=ci \
    WEBSITE_ONLY="$1" \
    DOCS_ONLY="$2" \
    RESULT_CHANGES="$3" \
    RESULT_GATE="$4" \
    RESULT_LINUX="$5" \
    RESULT_ANDROID="$6" \
    RESULT_MACOS_TEST="$7" \
    RESULT_MACOS_BUILD="$8" \
    RESULT_WINDOWS_TEST="$9" \
    RESULT_WINDOWS_BUILD="${10}" \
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

full_ok=(success success success success success success success success)

echo "== ci =="
expect_ok "full" run_ci false false "${full_ok[@]}"
expect_fail "full linux skipped" "Linux builds was skipped" run_ci false false success success skipped success success success success success
expect_fail "full macos failed" "test (macOS) result is failure" run_ci false false success success success success failure success success success

expect_ok "website" run_ci true false success success skipped skipped skipped skipped skipped skipped
expect_fail "website gate failed" "gate (linux) result is failure" run_ci true false success failure skipped skipped skipped skipped skipped skipped
expect_fail "website linux failed" "Linux builds result is failure" run_ci true false success success failure skipped skipped skipped skipped skipped

expect_ok "docs" run_ci false true success success success success skipped skipped skipped skipped
expect_fail "docs linux skipped" "Linux builds was skipped" run_ci false true success success skipped success skipped skipped skipped skipped
expect_ok "website and docs" run_ci true true success success skipped skipped skipped skipped skipped skipped

echo "== audit =="
expect_ok "audit full" env MODE=audit WEBSITE_ONLY=false WEBSITE_DEPS=false RESULT_SCOPE=success RESULT_DENY=success RESULT_BOUNDARIES=success RESULT_NPM=success bash "$SCRIPT"
expect_fail "audit full npm skipped" "npm audit was skipped" env MODE=audit WEBSITE_ONLY=false WEBSITE_DEPS=false RESULT_SCOPE=success RESULT_DENY=success RESULT_BOUNDARIES=success RESULT_NPM=skipped bash "$SCRIPT"
expect_ok "audit website" env MODE=audit WEBSITE_ONLY=true WEBSITE_DEPS=false RESULT_SCOPE=success RESULT_DENY=skipped RESULT_BOUNDARIES=skipped RESULT_NPM=skipped bash "$SCRIPT"
expect_fail "audit website npm failed" "npm audit result is failure" env MODE=audit WEBSITE_ONLY=true WEBSITE_DEPS=false RESULT_SCOPE=success RESULT_DENY=skipped RESULT_BOUNDARIES=skipped RESULT_NPM=failure bash "$SCRIPT"
expect_fail "audit website deps npm failed" "npm audit result is failure" env MODE=audit WEBSITE_ONLY=true WEBSITE_DEPS=true RESULT_SCOPE=success RESULT_DENY=skipped RESULT_BOUNDARIES=skipped RESULT_NPM=failure bash "$SCRIPT"
expect_fail "audit website deps npm skipped" "npm audit was skipped" env MODE=audit WEBSITE_ONLY=true WEBSITE_DEPS=true RESULT_SCOPE=success RESULT_DENY=skipped RESULT_BOUNDARIES=skipped RESULT_NPM=skipped bash "$SCRIPT"
expect_fail "audit deny skipped" "cargo deny was skipped" env MODE=audit WEBSITE_ONLY=false WEBSITE_DEPS=false RESULT_SCOPE=success RESULT_DENY=skipped RESULT_BOUNDARIES=success RESULT_NPM=success bash "$SCRIPT"
expect_fail "audit deny failed" "cargo deny result is failure" env MODE=audit WEBSITE_ONLY=true WEBSITE_DEPS=false RESULT_SCOPE=success RESULT_DENY=failure RESULT_BOUNDARIES=skipped RESULT_NPM=skipped bash "$SCRIPT"

echo "test-check-ci-job-results: OK"
