#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Print the short GitHub Release body for a tag like v0.1.1 (or plain 0.1.1).
#
# The body is the version's `### Highlights` bullets plus a link to the full
# section in CHANGELOG.md. When that subsection is missing or empty, the fixed
# summary line stands in, so a sparse changelog never blocks publishing.
# --require-highlights fails instead of falling back; release.sh uses it to
# warn before the expensive gate.
# Usage: scripts/release-notes.sh [--require-highlights] v0.1.1
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CHANGELOG="$ROOT/CHANGELOG.md"
REPO="${GITHUB_REPOSITORY:-yilong-musk/ice-box}"
REPO_URL="https://github.com/$REPO"

REQUIRE_HIGHLIGHTS=0
VERSION=""
for arg in "$@"; do
  case "$arg" in
  --require-highlights) REQUIRE_HIGHLIGHTS=1 ;;
  -h | --help)
    echo "usage: $0 [--require-highlights] <version, e.g. v0.1.1>" >&2
    exit 0
    ;;
  -*)
    echo "unknown argument: $arg" >&2
    exit 2
    ;;
  *)
    if [[ -n "$VERSION" ]]; then
      echo "unexpected argument: $arg" >&2
      exit 2
    fi
    VERSION="$arg"
    ;;
  esac
done
VERSION="${VERSION#v}"
if [[ -z "$VERSION" ]]; then
  echo "usage: $0 [--require-highlights] <version, e.g. v0.1.1>" >&2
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
  if [[ "$REQUIRE_HIGHLIGHTS" == 1 ]]; then
    echo "release-notes: no usable CHANGELOG.md section for $VERSION" >&2
    exit 1
  fi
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
  if [[ "$REQUIRE_HIGHLIGHTS" == 1 ]]; then
    echo "release-notes: the CHANGELOG.md section for $VERSION has no '### Highlights'" >&2
    exit 1
  fi
  echo "note: the CHANGELOG.md section for $VERSION has no '### Highlights'; the body carries the summary line only" >&2
  HIGHLIGHTS="- Fixes and improvements"
fi

# Pin the link to the release tag, not main: the body is immutable once the
# release is published and must keep pointing at the changelog that shipped.
printf '%s\n\nFull changelog: [CHANGELOG.md › %s](%s/blob/v%s/CHANGELOG.md#%s)\n' \
  "$HIGHLIGHTS" "$VERSION" "$REPO_URL" "$VERSION" "$ANCHOR"
