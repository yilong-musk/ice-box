#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Print the short GitHub Release body for a tag like v0.1.1 (or plain 0.1.1).
#
# The body is the version's `### Highlights` bullets plus a link to the full
# section in CHANGELOG.md. When that subsection is missing or empty, the fixed
# summary line stands in, so a sparse changelog never blocks publishing.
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

# Keep interior blank lines, drop the leading and trailing ones.
trim_blank() {
  awk '
    { line[++count] = $0; if (NF) { last = count; if (!first) first = count } }
    END { for (i = first; i <= last; i++) print line[i] }
  '
}

VERSION_RE="${VERSION//./\\.}"
HEADING=""
if [[ -f "$CHANGELOG" ]]; then
  HEADING="$(grep -m1 -E "^## \[$VERSION_RE\] - [0-9]{4}-[0-9]{2}-[0-9]{2}$" "$CHANGELOG" || true)"
fi

SECTION_BODY=""
HIGHLIGHTS=""
if [[ -n "$HEADING" ]]; then
  SECTION_BODY="$(awk -v heading="$HEADING" '
    $0 == heading { in_section = 1; next }
    in_section && /^## / { exit }
    in_section { print }
  ' "$CHANGELOG")"
  HIGHLIGHTS="$(trim_blank <<<"$SECTION_BODY" | awk '
    /^### Highlights[[:space:]]*$/ { in_highlights = 1; next }
    in_highlights && /^### / { exit }
    in_highlights { print }
  ' | trim_blank)"
fi

if [[ -z "$HEADING" || -z "${SECTION_BODY//[[:space:]]/}" ]]; then
  # Nothing to link to: the body degrades to the summary line alone.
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

if [[ -z "${HIGHLIGHTS//[[:space:]]/}" ]]; then
  echo "note: the CHANGELOG.md section for $VERSION has no '### Highlights'; the body carries the summary line only" >&2
  HIGHLIGHTS="- Fixes and improvements"
fi

# Pin the link to the release tag, not main: the body is immutable once the
# release is published and must keep pointing at the changelog that shipped.
printf '%s\n\nFull changelog: [CHANGELOG.md › %s](%s/blob/v%s/CHANGELOG.md#%s)\n' \
  "$HIGHLIGHTS" "$VERSION" "$REPO_URL" "$VERSION" "$ANCHOR"
