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
if [[ "${1:-}" != api ]]; then
  echo "unexpected gh command: $*" >&2
  exit 2
fi
cat "$FAKE_RELEASES"
EOF
chmod +x "$TMP/bin/gh"

releases() {
  local name="$1"
  shift
  python3 - "$@" >"$TMP/$name.json" <<'PY'
import json
import sys

releases = []
args = sys.argv[1:]
index = 0
while index < len(args):
    releases.append(
        {
            "tag_name": args[index],
            "draft": args[index + 1] == "draft",
            "prerelease": args[index + 1] == "pre",
        }
    )
    index += 2
json.dump(releases, sys.stdout)
PY
}

run_latest() {
  local name="$1"
  local tag="$2"
  PATH="$TMP/bin:$PATH" GITHUB_REPOSITORY=fixture/repo FAKE_RELEASES="$TMP/$name.json" \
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

releases mixed \
  v0.4.2 final \
  v0.4.3 final \
  v0.5.0-rc.1 pre \
  v0.9.0 draft \
  v-test final
expect_latest mixed v0.4.4 true
expect_latest mixed v0.4.3 true
expect_latest mixed v0.4.2 false
expect_latest mixed v0.5.0-rc.1 false

releases numeric v0.4.9 final v0.4.10 final
expect_latest numeric v0.4.10 true
expect_latest numeric v0.4.9 false

releases only-pre v0.5.0-rc.1 pre
expect_latest only-pre v0.1.0 true

printf '[]\n' >"$TMP/empty.json"
expect_latest empty v0.1.0 true

printf '%s\n' \
  '[{"tag_name":"v0.4.2","draft":false,"prerelease":false}]' \
  '[{"tag_name":"v0.4.10","draft":false,"prerelease":false}]' \
  >"$TMP/pages.json"
expect_latest pages v0.4.9 false
expect_latest pages v0.4.10 true

if PATH="$TMP/bin:$PATH" GITHUB_REPOSITORY=fixture/repo FAKE_RELEASES="$TMP/empty.json" \
  bash "$SCRIPT" v0.1.0-rc.01 >/dev/null 2>&1; then
  fail "invalid-tag: expected failure"
fi

echo "test-release-make-latest: OK"
