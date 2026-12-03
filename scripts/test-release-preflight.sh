#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/release-preflight.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/scripts/release-preflight.sh"
VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1)"
TAG="v$VERSION"

fail() {
  echo "test-release-preflight: $*" >&2
  exit 1
}

expect_ok() {
  local name="$1"
  shift
  if ! "$SCRIPT" "$@" >/dev/null 2>&1; then
    echo "test-release-preflight: $name: expected success" >&2
    "$SCRIPT" "$@" >&2 || true
    exit 1
  fi
}

expect_fail() {
  local name="$1"
  local needle="$2"
  shift 2
  local err
  if err="$("$SCRIPT" "$@" 2>&1)"; then
    echo "test-release-preflight: $name: expected failure" >&2
    exit 1
  fi
  if ! grep -q -- "$needle" <<<"$err"; then
    echo "test-release-preflight: $name: missing '$needle' in:" >&2
    printf '%s\n' "$err" >&2
    exit 1
  fi
}

expect_ok_with_note() {
  local name="$1"
  local needle="$2"
  shift 2
  local err
  if ! err="$("$SCRIPT" "$@" 2>&1 >/dev/null)"; then
    echo "test-release-preflight: $name: expected success" >&2
    "$SCRIPT" "$@" >&2 || true
    exit 1
  fi
  if ! grep -q -- "$needle" <<<"$err"; then
    echo "test-release-preflight: $name: missing '$needle' in:" >&2
    printf '%s\n' "$err" >&2
    exit 1
  fi
}

echo "== help =="
if ! "$SCRIPT" --help >/dev/null 2>&1; then
  fail "help-first: expected success"
fi
if ! "$SCRIPT" "$TAG" --help >/dev/null 2>&1; then
  fail "help-after-tag: expected success"
fi

echo "== current version =="
# The repository may legitimately carry pending Unreleased entries while this
# fixture runs, so the success cases opt out of the new-tag guard.
expect_ok "current-tag" "$TAG" --allow-unreleased
expect_ok "older-latest" "$TAG" --latest-tag v0.0.1 --allow-unreleased
expect_ok "options-before-tag" --latest-tag v0.0.1 "$TAG" --allow-unreleased
expect_ok "multiple-older-latest" "$TAG" --latest-tag v0.0.1 --latest-tag v0.0.2 --allow-unreleased
expect_ok "existing-release" "$TAG" --latest-tag "$TAG" --allow-existing

echo "== android versionCode reuse =="
# Pick a pre-release of the same core that is older than the current tree, so
# the ordering check still passes. A suffix-less tree can use any rc; a
# pre-release tree needs a numerically low identifier (0 sorts below rc/alpha).
if [[ "$VERSION" == *-* ]]; then
  SAME_CORE_LATEST="v${VERSION%%-*}-0"
else
  SAME_CORE_LATEST="$TAG-rc.1"
fi
if [[ "$SAME_CORE_LATEST" != "$TAG" ]]; then
  expect_ok_with_note "same-core-release" "cannot upgrade in place" \
    "$TAG" --latest-tag "$SAME_CORE_LATEST" --allow-unreleased
  expect_ok_with_note "same-core-tag" "cannot upgrade in place" \
    "$TAG" --existing-tag "$SAME_CORE_LATEST" --allow-unreleased
  expect_fail "same-core-strict" "--fail-on-same-core" \
    "$TAG" --latest-tag "$SAME_CORE_LATEST" --fail-on-same-core
fi

echo "== existing tags =="
expect_ok "older-existing-tag" "$TAG" --existing-tag v0.0.1 --allow-unreleased
expect_fail "newer-existing-tag" "must be newer than the existing tag" \
  "$TAG" --existing-tag v9.9.9

echo "== failures =="
expect_fail "tag-without-v" "invalid release tag" "${TAG#v}"
expect_fail "same-version" "must be newer" "$TAG" --latest-tag "$TAG"
expect_fail "older-than-latest" "must be newer" "$TAG" --latest-tag v9.9.9
expect_fail "one-higher-latest" "must be newer" "$TAG" --latest-tag v0.0.1 --latest-tag v9.9.9
expect_fail "version-source-mismatch" "version source mismatch" v9.9.9
expect_fail "android-code-overflow" "below 1000" v1.1000.0
expect_fail "leading-zero-prerelease" "cannot have leading zeros" v0.2.7-rc.01

if "$SCRIPT" >/dev/null 2>&1; then
  fail "missing-tag: expected failure"
fi

echo "== stale generated tauri.properties =="
FIXTURE="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-release-preflight-XXXXXX")"
trap 'rm -rf "$FIXTURE"' EXIT
mkdir -p "$FIXTURE/scripts" \
  "$FIXTURE/apps/desktop/src-tauri" \
  "$FIXTURE/apps/mobile/src-tauri/gen/android/app"
cp "$SCRIPT" "$FIXTURE/scripts/release-preflight.sh"
cp "$ROOT/scripts/release-notes.sh" "$ROOT/scripts/android-version-code.sh" \
  "$ROOT/scripts/version-lib.sh" "$FIXTURE/scripts/"
printf 'version = "%s"\n' "$VERSION" >"$FIXTURE/Cargo.toml"
printf '{"version": "%s"}\n' "$VERSION" >"$FIXTURE/apps/desktop/package.json"
printf '{"name": "ice-box", "version": "%s", "packages": {"": {"name": "ice-box", "version": "%s"}}}\n' \
  "$VERSION" "$VERSION" >"$FIXTURE/apps/desktop/package-lock.json"
printf '{"version": "../package.json"}\n' >"$FIXTURE/apps/desktop/src-tauri/tauri.conf.json"
printf '{"version": "%s"}\n' "$VERSION" >"$FIXTURE/apps/mobile/package.json"
CODE="$(bash "$ROOT/scripts/android-version-code.sh" "$VERSION")"
printf '{"version": "%s", "bundle": {"android": {"versionCode": %s}}}\n' "$VERSION" "$CODE" \
  >"$FIXTURE/apps/mobile/src-tauri/tauri.conf.json"
cat >"$FIXTURE/CHANGELOG.md" <<EOF
# Changelog

## [$VERSION] - 2026-01-01

### Changed

- fixture
EOF

# A checkout may contain a tauri.properties left by an older local Android
# build; it is generated and must not fail the preflight.
cat >"$FIXTURE/apps/mobile/src-tauri/gen/android/app/tauri.properties" <<EOF
tauri.android.versionName=0.0.1
tauri.android.versionCode=1
EOF
if ! err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" 2>&1)"; then
  fail "stale-generated-file: expected success: $err"
fi
if ! grep -q "ignoring stale generated tauri.properties" <<<"$err"; then
  fail "stale-generated-file: warning missing: $err"
fi

echo "== unreleased changelog entries =="
cat >"$FIXTURE/CHANGELOG.md" <<EOF
# Changelog

## [Unreleased]

### Fixed

- pending fix

## [$VERSION] - 2026-01-01

### Changed

- fixture
EOF
if err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" 2>&1)"; then
  fail "unreleased-entries: expected failure"
fi
grep -Fq "still has entries under [Unreleased]" <<<"$err" ||
  fail "unreleased-entries: unexpected error: $err"
if ! err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" --allow-unreleased 2>&1)"; then
  fail "unreleased-allowed: expected success: $err"
fi
if ! err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" --allow-existing 2>&1)"; then
  fail "unreleased-existing: expected success: $err"
fi

# A tag that already exists pins the release commit, so a rerun must not be
# blocked by whatever [Unreleased] now says.
git -C "$FIXTURE" init --quiet
git -C "$FIXTURE" config user.email fixture@example.com
git -C "$FIXTURE" config user.name fixture
git -C "$FIXTURE" add -A
git -C "$FIXTURE" commit --quiet -m fixture
git -C "$FIXTURE" tag "$TAG"
if ! err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" 2>&1)"; then
  fail "existing-tag-skips-unreleased: expected success: $err"
fi

cat >"$FIXTURE/CHANGELOG.md" <<EOF
# Changelog

## [$VERSION] - 2026-01-01

### Changed

- fixture
EOF

echo "== tauri.conf.json version paths =="
# The desktop fixture config above delegates to package.json, the mobile one
# carries a literal version; both forms pass when they agree.
printf '{"version": "../package.json"}\n' >"$FIXTURE/apps/desktop/src-tauri/tauri.conf.json"
printf '{"version": "0.0.1"}\n' >"$FIXTURE/apps/desktop/package.json"
if err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" 2>&1)"; then
  fail "tauri-conf-path-mismatch: expected failure"
fi
grep -Fq "tauri.conf.json -> ../package.json" <<<"$err" ||
  fail "tauri-conf-path-mismatch: unexpected error: $err"
printf '{"version": "%s"}\n' "$VERSION" >"$FIXTURE/apps/desktop/package.json"
printf '{"version": "../nope/package.json"}\n' >"$FIXTURE/apps/desktop/src-tauri/tauri.conf.json"
if err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" 2>&1)"; then
  fail "tauri-conf-missing-path: expected failure"
fi
grep -Fq "does not exist" <<<"$err" ||
  fail "tauri-conf-missing-path: unexpected error: $err"

echo "== desktop package-lock.json version sync =="
printf '{"version": "../package.json"}\n' >"$FIXTURE/apps/desktop/src-tauri/tauri.conf.json"
printf '{"name": "ice-box", "version": "%s", "packages": {"": {"name": "ice-box", "version": "%s"}}}\n' \
  "$VERSION" "$VERSION" >"$FIXTURE/apps/desktop/package-lock.json"
if ! err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" 2>&1)"; then
  fail "package-lock-match: expected success: $err"
fi
printf '{"name": "ice-box", "version": "0.0.1", "packages": {"": {"name": "ice-box", "version": "%s"}}}\n' \
  "$VERSION" >"$FIXTURE/apps/desktop/package-lock.json"
if err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" 2>&1)"; then
  fail "package-lock-mismatch: expected failure"
fi
grep -Fq "apps/desktop/package-lock.json" <<<"$err" ||
  fail "package-lock-mismatch: unexpected error: $err"
printf '{"name": "ice-box", "version": "%s", "packages": {"": {"name": "ice-box", "version": "0.0.1"}}}\n' \
  "$VERSION" >"$FIXTURE/apps/desktop/package-lock.json"
if err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" 2>&1)"; then
  fail "package-lock-root-pkg-mismatch: expected failure"
fi
grep -Fq 'apps/desktop/package-lock.json packages[""]' <<<"$err" ||
  fail "package-lock-root-pkg-mismatch: unexpected error: $err"
rm -f "$FIXTURE/apps/desktop/package-lock.json"
if err="$("$FIXTURE/scripts/release-preflight.sh" "$TAG" 2>&1)"; then
  fail "package-lock-missing: expected failure"
fi
grep -Fq "apps/desktop/package-lock.json" <<<"$err" ||
  fail "package-lock-missing: unexpected error: $err"

echo "test-release-preflight: OK"
