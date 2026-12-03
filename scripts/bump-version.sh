#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Bump the ice-box version across every version source, move the CHANGELOG.md
# Unreleased section to the new version, and refresh Cargo.lock.
# Usage: scripts/bump-version.sh <semver, e.g. 0.1.1> [--no-changelog]
#
# Both tauri.conf.json files read their version from the sibling package.json
# ("version": "../package.json"), so they are not rewritten here.
# --no-changelog leaves CHANGELOG.md alone, e.g. when the section for this
# version was written by hand.
#
# All or nothing: when any step fails, every file it wrote is restored, so the
# same command can simply be run again after the fix.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
# shellcheck source=scripts/version-lib.sh
source "$ROOT/scripts/version-lib.sh"

NEW_VERSION=""
ROLL_CHANGELOG=1
for arg in "$@"; do
  case "$arg" in
  --no-changelog) ROLL_CHANGELOG=0 ;;
  *)
    if [[ -n "$NEW_VERSION" ]]; then
      echo "unexpected argument: $arg" >&2
      exit 1
    fi
    NEW_VERSION="$arg"
    ;;
  esac
done
if [[ -z "$NEW_VERSION" ]] || ! NEW_VERSION="$(release_version "$NEW_VERSION")"; then
  echo "usage: $0 <semver, e.g. 0.1.1> [--no-changelog]" >&2
  exit 1
fi

CARGO_TOML="Cargo.toml"
PACKAGE_JSON="apps/desktop/package.json"
PACKAGE_LOCK="apps/desktop/package-lock.json"
TAURI_CONF="apps/desktop/src-tauri/tauri.conf.json"
MOBILE_PACKAGE_JSON="apps/mobile/package.json"
MOBILE_TAURI_CONF="apps/mobile/src-tauri/tauri.conf.json"
ANDROID_PROPERTIES="apps/mobile/src-tauri/gen/android/app/tauri.properties"

bump_key() {
  local file="$1"
  local pattern="$2"
  if ! grep -q "^${pattern}\"[0-9][^\"]*\"" "$file"; then
    echo "pattern '$pattern' not found in $file" >&2
    exit 1
  fi
  PATTERN="$pattern" NEW_VERSION="$NEW_VERSION" perl -pi \
    -e 's/^($ENV{PATTERN})"[0-9][^"]*"/$1"$ENV{NEW_VERSION}"/' "$file"
}

# Fail before touching any file when a tauri.conf.json stopped delegating its
# version to package.json; preflight would reject the release otherwise.
for conf in "$TAURI_CONF" "$MOBILE_TAURI_CONF"; do
  if ! grep -q '^  "version": "\.\./package\.json",$' "$conf"; then
    echo "$conf must keep \"version\": \"../package.json\"" >&2
    exit 1
  fi
done

# Every file this script may write. On any failure they are restored, so a
# re-run starts from the same state instead of finding CHANGELOG.md already
# rolled or the version sources half-bumped.
TOUCHED=(
  CHANGELOG.md Cargo.toml Cargo.lock "$PACKAGE_JSON" "$PACKAGE_LOCK" "$MOBILE_PACKAGE_JSON"
  "$MOBILE_TAURI_CONF" "$ANDROID_PROPERTIES"
)
BACKUP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-bump-XXXXXX")"
for file in "${TOUCHED[@]}"; do
  if [[ -e "$file" ]]; then
    mkdir -p "$BACKUP/$(dirname "$file")"
    cp -p "$file" "$BACKUP/$file"
  fi
done
restore_on_failure() {
  local status=$?
  if [[ "$status" != 0 ]]; then
    for file in "${TOUCHED[@]}"; do
      if [[ -e "$BACKUP/$file" ]]; then
        cp -p "$BACKUP/$file" "$file"
      else
        # tauri.properties is generated and may not have existed.
        rm -f "$file"
      fi
    done
    echo "bump-version: failed; restored ${TOUCHED[*]}" >&2
  fi
  rm -rf "$BACKUP"
  exit "$status"
}
trap restore_on_failure EXIT

# Roll the changelog first: it is the step most likely to fail (empty
# Unreleased section), so it fails before the slower steps run.
if [[ "$ROLL_CHANGELOG" == 1 ]]; then
  bash "$ROOT/scripts/changelog-release.sh" "$NEW_VERSION"
fi

bump_key "$CARGO_TOML" 'version = '
bump_key "$PACKAGE_JSON" '  "version": '
bump_key "$MOBILE_PACKAGE_JSON" '  "version": '

# Keep apps/desktop/package-lock.json's root and packages[""] versions aligned
# with package.json without reformatting the rest of the lockfile.
python3 - "$PACKAGE_LOCK" "$NEW_VERSION" <<'PY'
import json, pathlib, re, sys

path, new_version = pathlib.Path(sys.argv[1]), sys.argv[2]
text = path.read_text(encoding="utf-8")
text, root_count = re.subn(
    r'^(  "version": )"[^"]*"',
    rf'\g<1>"{new_version}"',
    text,
    count=1,
    flags=re.MULTILINE,
)
text, pkg_count = re.subn(
    r'^(    "": \{\n      "name": "[^"]*",\n      "version": )"[^"]*"',
    rf'\g<1>"{new_version}"',
    text,
    count=1,
    flags=re.MULTILINE,
)
if root_count != 1 or pkg_count != 1:
    raise SystemExit(
        f"failed to update root/package versions in {path} (root={root_count}, pkg={pkg_count})"
    )
parsed = json.loads(text)
if parsed.get("version") != new_version or (parsed.get("packages") or {}).get("", {}).get("version") != new_version:
    raise SystemExit(f"post-update verification failed for {path}")
path.write_text(text, encoding="utf-8")
PY

# Same integer Tauri writes when bundle.android.versionCode is unset:
# major * 1000000 + minor * 1000 + patch. A pre-release suffix does not
# change it, so do not publish a pre-release and a final build of the same triple.
ANDROID_VERSION_CODE="$(bash "$ROOT/scripts/android-version-code.sh" "$NEW_VERSION")"
python3 - "$MOBILE_TAURI_CONF" "$ANDROID_VERSION_CODE" <<'PY'
import pathlib, re, sys

path, code = sys.argv[1], sys.argv[2]
file = pathlib.Path(path)
text = file.read_text()
if re.search(r'"versionCode"\s*:', text):
    text, count = re.subn(r'("versionCode"\s*:\s*)\d+', rf"\g<1>{code}", text, count=1)
    if count != 1:
        raise SystemExit(f"failed to update versionCode in {path}")
else:
    needle = '"debugApplicationIdSuffix": ".debug"'
    insert = needle + f',\n      "versionCode": {code}'
    if needle not in text:
        raise SystemExit(f"android.versionCode anchor not found in {path}")
    text = text.replace(needle, insert, 1)
file.write_text(text)
PY
cat >"$ANDROID_PROPERTIES" <<EOF
// THIS IS AN AUTOGENERATED FILE. DO NOT EDIT THIS FILE DIRECTLY.
tauri.android.versionName=${NEW_VERSION}
tauri.android.versionCode=${ANDROID_VERSION_CODE}
EOF

echo "bumped to $NEW_VERSION (Android versionCode $ANDROID_VERSION_CODE):"
grep -n '^version' "$CARGO_TOML"
grep -n '"version"' "$PACKAGE_JSON"
head -n 12 "$PACKAGE_LOCK" | grep -n '"version"'
grep -n '"version"' "$MOBILE_PACKAGE_JSON"
grep -n 'versionCode' "$MOBILE_TAURI_CONF"
grep -n 'tauri.android' "$ANDROID_PROPERTIES"

echo "== refreshing Cargo.lock =="
# Resolve the workspace without compiling it; the release gate builds the tree
# right after this script.
cargo metadata --format-version 1 >/dev/null

echo "== release notes =="
bash "$ROOT/scripts/release-notes.sh" "$NEW_VERSION"

echo "bump-version: OK ($NEW_VERSION)"
