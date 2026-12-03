#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/release-notes.sh.
#
# The changelog is human-facing documentation, so a missing, unreadable, or
# unrelated CHANGELOG.md must never fail: the script falls back to the fixed
# summary line so a release can still be published.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-release-notes-XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

# release-notes.sh derives CHANGELOG.md from its own repository root, so the
# fixture gets its own copy of the script next to a temporary changelog.
FIXTURE="$TMP/repo"
mkdir -p "$FIXTURE/scripts"
cp "$ROOT/scripts/release-notes.sh" "$FIXTURE/scripts/release-notes.sh"
SCRIPT="$FIXTURE/scripts/release-notes.sh"
CHANGELOG="$FIXTURE/CHANGELOG.md"

fail() {
  echo "test-release-notes: $*" >&2
  exit 1
}

expect_summary_only() {
  local name="$1" version="$2" out
  if ! out="$(GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" "$version" 2>"$TMP/stderr")"; then
    fail "$name: expected success, got: $(cat "$TMP/stderr")"
  fi
  [[ "$out" == "Fixes and improvements" ]] ||
    fail "$name: expected the summary line only, got: $out"
  grep -q "^note: " "$TMP/stderr" ||
    fail "$name: missing the note on stderr: $(cat "$TMP/stderr")"
}

echo "== highlights present =="
cat >"$CHANGELOG" <<'EOF'
# Changelog

## [0.2.8] - 2026-11-05

### Highlights

- the first headline
  continues on a second line
- the second headline

### Fixed

- a fix
EOF
if ! out="$(GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" v0.2.8 2>"$TMP/stderr")"; then
  fail "highlights-present: expected success: $(cat "$TMP/stderr")"
fi
[[ "$out" == '- the first headline
  continues on a second line
- the second headline

Full changelog: [CHANGELOG.md › 0.2.8](https://github.com/fixture/repo/blob/v0.2.8/CHANGELOG.md#028---2026-11-05)' ]] ||
  fail "highlights-present: unexpected body: $out"
[[ ! -s "$TMP/stderr" ]] || fail "highlights-present: unexpected stderr: $(cat "$TMP/stderr")"
if ! GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" --require-highlights v0.2.8 >/dev/null 2>"$TMP/stderr"; then
  fail "require-highlights-present: expected success: $(cat "$TMP/stderr")"
fi

echo "== section without highlights =="
cat >"$CHANGELOG" <<'EOF'
# Changelog

## [0.2.8] - 2026-11-05

### Fixed

- a fix
EOF
if ! out="$(GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" v0.2.8 2>"$TMP/stderr")"; then
  fail "no-highlights: expected success: $(cat "$TMP/stderr")"
fi
grep -Fq "Fixes and improvements" <<<"$out" || fail "no-highlights: summary missing"
grep -Fq "https://github.com/fixture/repo/blob/v0.2.8/CHANGELOG.md#028---2026-11-05" <<<"$out" ||
  fail "no-highlights: changelog link missing or malformed: $out"
grep -q "has no '### Highlights'" "$TMP/stderr" ||
  fail "no-highlights: missing the note on stderr: $(cat "$TMP/stderr")"
if GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" --require-highlights v0.2.8 >/dev/null 2>"$TMP/stderr"; then
  fail "require-highlights-missing: expected failure"
fi
grep -q "has no '### Highlights'" "$TMP/stderr" ||
  fail "require-highlights-missing: missing the error on stderr: $(cat "$TMP/stderr")"

echo "== empty highlights =="
cat >"$CHANGELOG" <<'EOF'
# Changelog

## [0.2.8] - 2026-11-05

### Highlights

### Fixed

- a fix
EOF
if ! out="$(GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" v0.2.8 2>"$TMP/stderr")"; then
  fail "empty-highlights: expected success: $(cat "$TMP/stderr")"
fi
grep -Fq "Fixes and improvements" <<<"$out" || fail "empty-highlights: summary missing"
grep -q "has no '### Highlights'" "$TMP/stderr" ||
  fail "empty-highlights: missing the note on stderr: $(cat "$TMP/stderr")"
if GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" --require-highlights v0.2.8 >/dev/null 2>"$TMP/stderr"; then
  fail "require-highlights-empty: expected failure"
fi
grep -q "has no '### Highlights'" "$TMP/stderr" ||
  fail "require-highlights-empty: missing the error on stderr: $(cat "$TMP/stderr")"

echo "== no usable section =="
expect_summary_only "version-missing" v0.3.0

cat >"$CHANGELOG" <<'EOF'
# Changelog

## [0.2.8] - 2026-11-05

## [0.2.7] - 2026-11-02

### Added

- older entry
EOF
expect_summary_only "section-empty" v0.2.8
if GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" --require-highlights v0.2.8 >/dev/null 2>"$TMP/stderr"; then
  fail "require-highlights-section-empty: expected failure"
fi
grep -q "no usable CHANGELOG.md section" "$TMP/stderr" ||
  fail "require-highlights-section-empty: missing the error on stderr: $(cat "$TMP/stderr")"

echo "== missing changelog =="
rm -f "$CHANGELOG"
expect_summary_only "missing-file" v0.2.8
if GITHUB_REPOSITORY=fixture/repo bash "$SCRIPT" --require-highlights v0.2.8 >/dev/null 2>"$TMP/stderr"; then
  fail "require-highlights-missing-file: expected failure"
fi
grep -q "no usable CHANGELOG.md section" "$TMP/stderr" ||
  fail "require-highlights-missing-file: missing the error on stderr: $(cat "$TMP/stderr")"

echo "== failures =="
if bash "$SCRIPT" >/dev/null 2>&1; then
  fail "missing-version: expected failure"
fi

echo "test-release-notes: OK"
