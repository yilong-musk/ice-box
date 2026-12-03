#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Print whether a release tag should become GitHub's latest release.
# Usage: scripts/release-make-latest.sh <tag>
#
# Prints true when <tag> is a final version and no published final release has
# a higher semver. Prints false for a pre-release, and for an older final
# tag republished after a newer one, so /releases/latest stays put.
# Drafts and pre-releases are ignored when looking for that newer release.
#
# Requires gh and GITHUB_REPOSITORY=owner/name.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=scripts/version-lib.sh
source "$ROOT/scripts/version-lib.sh"

TAG="${1:-}"
if [[ -z "$TAG" || "$TAG" == "-h" || "$TAG" == "--help" ]]; then
  echo "usage: $0 <tag>" >&2
  exit 2
fi
if ! requested="$(release_version "$TAG")"; then
  exit 1
fi
if [[ "$requested" == *-* ]]; then
  echo false
  exit 0
fi
if [[ -z "${GITHUB_REPOSITORY:-}" || "$GITHUB_REPOSITORY" != */* ]]; then
  echo "release-make-latest: GITHUB_REPOSITORY must be owner/name" >&2
  exit 1
fi

releases="$(mktemp)"
candidates="$(mktemp)"
final_tags="$(mktemp)"
trap 'rm -f "$releases" "$candidates" "$final_tags"' EXIT
gh api --paginate "repos/$GITHUB_REPOSITORY/releases?per_page=100" >"$releases"

python3 - "$releases" >"$final_tags" <<'PY'
import json
import sys
from pathlib import Path

text = Path(sys.argv[1]).read_text(encoding="utf-8").strip()
if not text:
    sys.exit(0)

decoder = json.JSONDecoder()
index = 0
length = len(text)
found = []
while index < length:
    while index < length and text[index].isspace():
        index += 1
    if index >= length:
        break
    try:
        value, end = decoder.raw_decode(text, index)
    except json.JSONDecodeError as error:
        print(f"release-make-latest: cannot parse releases: {error}", file=sys.stderr)
        sys.exit(1)
    index = end
    if isinstance(value, list):
        found.extend(value)
    elif isinstance(value, dict):
        found.append(value)
    else:
        print("release-make-latest: unexpected releases payload", file=sys.stderr)
        sys.exit(1)

for release in found:
    if not isinstance(release, dict):
        continue
    if release.get("draft") or release.get("prerelease"):
        continue
    tag = release.get("tag_name") or ""
    if isinstance(tag, str) and tag.strip():
        print(tag.strip())
PY

while IFS= read -r tag; do
  [[ -n "$tag" ]] || continue
  if version="$(release_version "$tag" 2>/dev/null)" && [[ "$version" != *-* ]]; then
    printf '%s %s\n' "$version" "$tag" >>"$candidates"
  else
    echo "note: ignoring non-final release tag $tag" >&2
  fi
done <"$final_tags"

best_version="$(
  python3 - "$candidates" <<'PY'
import sys
from pathlib import Path

best = None
for line in Path(sys.argv[1]).read_text(encoding="utf-8").splitlines():
    if not line.strip():
        continue
    version = line.split(" ", 1)[0]
    core = tuple(int(part) for part in version.split("."))
    if best is None or core > best:
        best = core
if best is not None:
    print(".".join(str(part) for part in best))
PY
)"

if [[ -z "$best_version" ]]; then
  echo true
  exit 0
fi
python3 - "$requested" "$best_version" <<'PY'
import sys

def core(value: str) -> tuple:
    return tuple(int(part) for part in value.split("."))

requested, best = core(sys.argv[1]), core(sys.argv[2])
print("true" if requested >= best else "false")
PY
