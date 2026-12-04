#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/verify-ci-status.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/scripts/verify-ci-status.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-ci-status-XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
SHA="0123456789abcdef0123456789abcdef01234567"

mkdir -p "$TMP/bin"
cat >"$TMP/bin/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" != api ]]; then
  echo "unexpected gh command: $*" >&2
  exit 2
fi
# Required checks: two from classic branch protection, one from a ruleset
# (deduplicated with the first), unless FAKE_REQUIRED overrides them.
case "$*" in
*"/rules/branches/main "*)
  case "${FAKE_REQUIRED:-default}" in
  default) printf '%s\n' "ci" "gate (linux)" ;;
  none) ;;
  esac
  exit 0
  ;;
*" repos/fixture/repo/branches/main "*)
  case "${FAKE_REQUIRED:-default}" in
  default) printf '%s\n' "gate (linux)" "extra" ;;
  none) ;;
  esac
  exit 0
  ;;
*"/actions/runs?head_sha=0123456789abcdef0123456789abcdef01234567&branch=main&event=push&per_page=100"*)
  case "${FAKE_CI:-}" in
  pr-only) ;;
  error)
    echo "gh: Resource not accessible by integration (HTTP 403)" >&2
    exit 1
    ;;
  *) printf '%s\n' 200 201 ;;
  esac
  exit 0
  ;;
*"/commits/0123456789abcdef0123456789abcdef01234567/check-runs"*) ;;
*)
  echo "unexpected gh command: $*" >&2
  exit 2
  ;;
esac
row() { printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$@"; }
green() {
  row 10 "gate (linux)" completed success 15368 200
  row 11 "extra" completed success 99999 0
  row 12 "ci" completed success 15368 200
  row 13 "test (macOS)" completed success 15368 200
}
case "${FAKE_CI:-}" in
green) green ;;
rerun-green)
  row 5 "gate (linux)" completed failure 15368 200
  green
  ;;
rerun-red)
  green
  row 20 "gate (linux)" completed failure 15368 200
  ;;
pr-only)
  # Check runs from a pull_request suite (100) must not satisfy a push to main.
  row 10 "gate (linux)" completed success 15368 100
  row 11 "extra" completed success 99999 0
  row 12 "ci" completed success 15368 100
  ;;
pr-green-push-red)
  # Even a higher-id PR check run must not mask a failed push run on main.
  row 10 "gate (linux)" completed success 15368 200
  row 11 "extra" completed success 99999 0
  row 12 "ci" completed failure 15368 200
  row 99 "ci" completed success 15368 100
  ;;
pending)
  row 10 "gate (linux)" in_progress "" 15368 200
  row 11 "extra" completed success 99999 0
  row 12 "ci" completed success 15368 200
  ;;
cancelled)
  row 10 "gate (linux)" completed cancelled 15368 200
  row 11 "extra" completed success 99999 0
  row 12 "ci" completed success 15368 200
  ;;
missing)
  row 10 "gate (linux)" completed success 15368 200
  ;;
error)
  echo "gh: Resource not accessible by integration (HTTP 403)" >&2
  exit 1
  ;;
*)
  echo "unexpected FAKE_CI" >&2
  exit 2
  ;;
esac
STUB
chmod +x "$TMP/bin/gh"

fail() {
  echo "test-verify-ci-status: $*" >&2
  exit 1
}

run() {
  PATH="$TMP/bin:$PATH" FAKE_CI="$1" GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" "$SHA"
}

expect_ok() {
  local out
  out="$(run "$1" 2>&1)" || fail "$1: expected success: $out"
}

expect_fail() {
  local out
  if out="$(run "$1" 2>&1)"; then
    fail "$1: expected failure"
  fi
  grep -Fq "$2" <<<"$out" || fail "$1: expected '$2', got: $out"
}

echo "== passing =="
expect_ok green
expect_ok rerun-green

echo "== failures =="
expect_fail rerun-red "concluded 'failure'"
expect_fail pr-only "'ci' has not run on $SHA (push to main)"
expect_fail pr-green-push-red "concluded 'failure'"
expect_fail pending "still in_progress"
expect_fail cancelled "concluded 'cancelled'"
expect_fail missing "has not run"
expect_fail error "HTTP 403"
# A required check that only the ruleset lists must still be verified.
expect_fail missing "'ci' has not run"
# "test (macOS)" is not required, so its absence or failure does not matter.
out="$(FAKE_REQUIRED=none run green 2>&1)" && fail "no-required: expected failure"
grep -Fq "no status checks are required" <<<"$out" ||
  fail "no-required: unexpected output: $out"
if GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" not-a-sha >/dev/null 2>&1; then
  fail "bad-sha: expected failure"
fi

echo "test-verify-ci-status: OK"
