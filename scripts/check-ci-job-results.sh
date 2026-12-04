#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Decide whether the `ci` aggregate, the only required check on main, passed.
#
# Docs-only and website-only pull requests skip packaging and the Rust audits;
# a docs-only pull request skips `audit` too, while a website-only pull request
# skips `audit` unless the website manifest or lockfile changed. A skipped job
# is accepted only in those cases. Every push to main sets the flags false, so
# every listed job has to succeed.
#
# Usage: scripts/check-ci-job-results.sh
# Env:
#   WEBSITE_ONLY    true or false
#   WEBSITE_DEPS    true or false. `audit` may be skipped on a website-only PR
#                   only when WEBSITE_DEPS=false. Empty does not allow that skip.
#   DOCS_ONLY       true or false. Website-only wins when both are true, which
#                   is a website change that is also documentation.
#   RESULT_*        success, failure, cancelled, or skipped
set -euo pipefail

website="${WEBSITE_ONLY:-false}"
website_deps="${WEBSITE_DEPS:-}"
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

linux_skip=no
android_skip=no
desktop_skip=no
audit_skip=no
if [[ "$website" == "true" ]]; then
  linux_skip=yes
  android_skip=yes
  desktop_skip=yes
  if [[ "$website_deps" == "false" ]]; then
    audit_skip=yes
  fi
elif [[ "$docs" == "true" ]]; then
  linux_skip=yes
  android_skip=yes
  desktop_skip=yes
  audit_skip=yes
fi

require "changes" "${RESULT_CHANGES:-}" no
require "gate (linux)" "${RESULT_GATE:-}" no
require "audit" "${RESULT_AUDIT:-}" "$audit_skip"
require "Linux builds" "${RESULT_LINUX:-}" "$linux_skip"
require "build (Android debug apk)" "${RESULT_ANDROID:-}" "$android_skip"
require "test (macOS)" "${RESULT_MACOS_TEST:-}" "$desktop_skip"
require "build (macOS dmg)" "${RESULT_MACOS_BUILD:-}" "$desktop_skip"
require "test (Windows)" "${RESULT_WINDOWS_TEST:-}" "$desktop_skip"
require "build (Windows nsis)" "${RESULT_WINDOWS_BUILD:-}" "$desktop_skip"

if [[ "$failed" != 0 ]]; then
  exit 1
fi
echo "check-ci-job-results: OK"
