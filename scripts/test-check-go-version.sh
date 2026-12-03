#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/check-go-version.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/scripts/check-go-version.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-go-version-XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

fail() {
  echo "test-check-go-version: $*" >&2
  exit 1
}

# write_repo <pin>: a fixture repo. The workflow is the function's stdin.
write_repo() {
  rm -rf "$TMP/repo"
  mkdir -p "$TMP/repo/.github/workflows"
  printf '%s\n' "$1" >"$TMP/repo/.go-version"
  cat >"$TMP/repo/.github/workflows/ci.yml"
}

expect_ok() {
  local out
  out="$(bash "$SCRIPT" "$TMP/repo" 2>&1)" || fail "$1: expected success: $out"
}

expect_fail() {
  local out
  if out="$(bash "$SCRIPT" "$TMP/repo" 2>&1)"; then
    fail "$1: expected failure"
  fi
  grep -Fq "$2" <<<"$out" || fail "$1: expected '$2', got: $out"
}

echo "== passing =="
write_repo 1.26.11 <<'EOF'
jobs:
  a:
    steps:
      - uses: actions/setup-go@v7
        with:
          go-version-file: .go-version
          cache: false
      - uses: actions/setup-go@v7
        with:
          go-version-file: ".go-version"
EOF
expect_ok all-forms
bash "$SCRIPT" "$TMP/repo" | grep -Fq "OK (1.26.11, 2 steps)" || fail "all-forms: expected 2 steps"

echo "== failures =="
write_repo 1.26.11 <<'EOF'
jobs:
  a:
    steps:
      - uses: actions/setup-go@v7
        with:
          go-version: "1.26.11"
          cache: false
EOF
expect_fail literal "sets go-version"

write_repo 1.26.11 <<'EOF'
jobs:
  a:
    steps:
      - uses: actions/setup-go@v7
        with:
          go-version-file: go.mod
EOF
expect_fail other-file "reads go.mod"

write_repo 1.26.11 <<'EOF'
jobs:
  a:
    steps:
      - uses: actions/setup-go@v7
        with:
          cache: false
      - name: next step
        with:
          go-version-file: .go-version
EOF
expect_fail missing-file-key "without go-version-file"

write_repo 1.26.x <<'EOF'
jobs:
  a:
    steps:
      - uses: actions/setup-go@v7
        with:
          go-version-file: .go-version
EOF
expect_fail floating "must be major.minor.patch"

write_repo 1.26.11 <<'EOF'
jobs:
  a:
    steps:
      - run: echo ok
EOF
expect_fail none "no actions/setup-go steps"

rm "$TMP/repo/.go-version"
expect_fail absent ".go-version is missing"

echo "== repository =="
bash "$SCRIPT" >/dev/null || fail "the repository's own pin does not match"

echo "test-check-go-version: OK"
