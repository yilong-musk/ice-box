#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Print the short GitHub Release body for a tag like v0.1.1 (or plain 0.1.1).
#
# Formal release bodies stay terse: a fixed summary line plus a link to the
# version's section in CHANGELOG.md when that section exists. The changelog is
# human-facing documentation, so a missing or empty section only drops the link
# instead of failing the release.
# Usage: scripts/release-notes.sh v0.1.1
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CHANGELOG="$ROOT/CHANGELOG.md"
REPO="${GITHUB_REPOSITORY:-yilong-musk/ice-box}"
REPO_URL="https://github.com/$REPO"

VERSION="${1:-}"
VERSION="${VERSION#v}"
if [[ -z "$VERSION" ]]; then
  echo "usage: $0 <version, e.g. v0.1.1>" >&2
  exit 1
fi

VERSION_RE="${VERSION//./\\.}"
HEADING=""
if [[ -f "$CHANGELOG" ]]; then
  HEADING="$(grep -m1 -E "^## \[$VERSION_RE\] - [0-9]{4}-[0-9]{2}-[0-9]{2}$" "$CHANGELOG" || true)"
fi

SECTION_BODY=""
if [[ -n "$HEADING" ]]; then
  SECTION_BODY="$(awk -v section="## [$VERSION]" '
    index($0, section) == 1 { in_section = 1; next }
    in_section && /^## / { exit }
    in_section { print }
  ' "$CHANGELOG")"
fi

if [[ -z "$HEADING" || -z "${SECTION_BODY//[[:space:]]/}" ]]; then
  # No link to build: the release body degrades to the summary line alone.
  echo "note: no CHANGELOG.md section for $VERSION; the release body carries the summary line only" >&2
  echo "Fixes and improvements"
  exit 0
fi

DATE="${HEADING##* - }"

# GitHub's anchor for "## [x.y.z] - YYYY-MM-DD" drops the brackets and dots and
# turns spaces into hyphens, e.g. `#0115---2026-09-28`.
ANCHOR="$(printf '%s - %s' "$VERSION" "$DATE" \
  | tr '[:upper:]' '[:lower:]' \
  | sed -e 's/[^a-z0-9 -]//g' -e 's/ /-/g')"

# Pin the link to the release tag, not main: the body is immutable once the
# release is published and must keep pointing at the changelog that shipped.
cat <<EOF
Fixes and improvements

Full changelog: [CHANGELOG.md › $VERSION]($REPO_URL/blob/v$VERSION/CHANGELOG.md#$ANCHOR)
EOF
