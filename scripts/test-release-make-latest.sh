#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/release-make-latest.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/scripts/release-make-latest.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-make-latest-XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

fail() {
  echo "test-release-make-latest: $*" >&2
  exit 1
}

mkdir -p "$TMP/bin"
cat >"$TMP/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" != api || " $* " != *" --paginate "* ]]; then
  echo "unexpected gh command: $*" >&2
  exit 2
fi
jq_filter=""
previous=""
for argument in "$@"; do
  if [[ "$previous" == "--jq" ]]; then
    jq_filter="$argument"
  fi
  previous="$argument"
done
if [[ "$jq_filter" != '.[] | select(.draft == false and .prerelease == false) | .tag_name' ]]; then
  echo "unexpected jq filter: $jq_filter" >&2
  exit 2
fi
if [[ "${FAKE_GH_STATUS:-0}" != 0 ]]; then
  echo "gh failed" >&2
  exit 1
fi
cat "$FAKE_RELEASES"
EOF
chmod +x "$TMP/bin/gh"

# Fixture lines are the tag names `gh api --paginate --jq` would print.
# Drafts are already absent. Suffix tags and non-release tags still appear
# so the script has to ignore them itself.
tags() {
  local name="$1"
  shift
  if (("$#" == 0)); then
    : >"$TMP/$name.txt"
    return
  fi
  printf '%s\n' "$@" >"$TMP/$name.txt"
}

run_latest() {
  local name="$1"
  local tag="$2"
  PATH="$TMP/bin:$PATH" GITHUB_REPOSITORY=fixture/repo FAKE_RELEASES="$TMP/$name.txt" \
    bash "$SCRIPT" "$tag"
}

expect_latest() {
  local name="$1"
  local tag="$2"
  local want="$3"
  local got
  if ! got="$(run_latest "$name" "$tag" 2>/dev/null)"; then
    fail "$name $tag: expected success"
  fi
  if [[ "$got" != "$want" ]]; then
    fail "$name $tag: '$got', want '$want'"
  fi
}

tags mixed v0.4.2 v0.4.3 v0.5.0-rc.1 v-test
expect_latest mixed v0.4.4 true
expect_latest mixed v0.4.3 true
expect_latest mixed v0.4.2 false
expect_latest mixed v0.5.0-rc.1 false

tags numeric v0.4.9 v0.4.10
expect_latest numeric v0.4.10 true
expect_latest numeric v0.4.9 false

tags only-pre v0.5.0-rc.1
expect_latest only-pre v0.1.0 true

tags empty
expect_latest empty v0.1.0 true

if ! got="$(PATH="$TMP/bin:$PATH" GITHUB_REPOSITORY=fixture/repo FAKE_GH_STATUS=1 \
  bash "$SCRIPT" v0.5.0-rc.1 2>/dev/null)"; then
  fail "prerelease-skips-gh: expected success"
fi
if [[ "$got" != false ]]; then
  fail "prerelease-skips-gh: '$got', want 'false'"
fi

if PATH="$TMP/bin:$PATH" GITHUB_REPOSITORY=fixture/repo FAKE_GH_STATUS=1 \
  FAKE_RELEASES="$TMP/empty.txt" bash "$SCRIPT" v0.1.0 >/dev/null 2>&1; then
  fail "gh-error: expected failure"
fi

if PATH="$TMP/bin:$PATH" env -u GITHUB_REPOSITORY FAKE_RELEASES="$TMP/empty.txt" \
  bash "$SCRIPT" v0.1.0 >/dev/null 2>&1; then
  fail "missing-repo: expected failure"
fi

if PATH="$TMP/bin:$PATH" GITHUB_REPOSITORY=fixture/repo FAKE_RELEASES="$TMP/empty.txt" \
  bash "$SCRIPT" v0.1.0-rc.01 >/dev/null 2>&1; then
  fail "invalid-tag: expected failure"
fi

echo "test-release-make-latest: OK"
