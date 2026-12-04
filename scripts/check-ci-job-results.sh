#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Decide whether a CI aggregate passed.
#
# A website-only pull request skips packaging, cargo deny, and the dependency
# boundary jobs. A docs-only pull request skips macOS and Windows. A skipped
# job is accepted only in those cases. Every push to main sets both flags
# false, so every listed job has to succeed.
#
# Usage: scripts/check-ci-job-results.sh
# Env:
#   MODE            ci (default) or audit
#   WEBSITE_ONLY    true or false
#   DOCS_ONLY       true or false (ci mode)
#   RESULT_*        success, failure, cancelled, or skipped
set -euo pipefail

mode="${MODE:-ci}"
website="${WEBSITE_ONLY:-false}"
docs="${DOCS_ONLY:-false}"
failed=0

require() {
  local name="$1" result="$2" allow_skip="$3"
  case "$result" in
    success) ;;
    skipped)
      if [[ "$allow_skip" != "yes" ]]; then
        echo "check-ci-job-results: $name was skipped" >&2
        failed=1
      fi
      ;;
    "")
      echo "check-ci-job-results: $name has no result" >&2
      failed=1
      ;;
    *)
      echo "check-ci-job-results: $name result is $result" >&2
      failed=1
      ;;
  esac
}

case "$mode" in
ci)
  require "changes" "${RESULT_CHANGES:-}" no
  require "gate (linux)" "${RESULT_GATE:-}" no
  linux_skip=no
  android_skip=no
  desktop_skip=no
  if [[ "$website" == "true" ]]; then
    linux_skip=yes
    android_skip=yes
    desktop_skip=yes
  elif [[ "$docs" == "true" ]]; then
    desktop_skip=yes
  fi
  require "Linux builds" "${RESULT_LINUX:-}" "$linux_skip"
  require "build (Android debug apk)" "${RESULT_ANDROID:-}" "$android_skip"
  require "test (macOS)" "${RESULT_MACOS_TEST:-}" "$desktop_skip"
  require "build (macOS dmg)" "${RESULT_MACOS_BUILD:-}" "$desktop_skip"
  require "test (Windows)" "${RESULT_WINDOWS_TEST:-}" "$desktop_skip"
  require "build (Windows nsis)" "${RESULT_WINDOWS_BUILD:-}" "$desktop_skip"
  ;;
audit)
  deny_skip=no
  if [[ "$website" == "true" ]]; then
    deny_skip=yes
  fi
  require "audit scope" "${RESULT_SCOPE:-}" no
  require "cargo deny" "${RESULT_DENY:-}" "$deny_skip"
  require "dependency boundaries" "${RESULT_BOUNDARIES:-}" "$deny_skip"
  ;;
*)
  echo "check-ci-job-results: unknown MODE $mode (expected ci or audit)" >&2
  exit 2
  ;;
esac

if [[ "$failed" != 0 ]]; then
  exit 1
fi
echo "check-ci-job-results: OK ($mode)"
