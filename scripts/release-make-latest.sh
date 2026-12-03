#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Print whether a release tag should become GitHub's latest release.
# Usage: scripts/release-make-latest.sh <tag>
#
# Prints true when <tag> is a final version and no published final release has
# a higher semver. Prints false for a pre-release, and for an older final
# tag republished after a newer one, so /releases/latest stays put.
#
# Tag names come from `gh api --paginate --jq`, which skips drafts and
# pre-releases. Any other non-final tag is ignored.
#
# Requires gh and GITHUB_REPOSITORY=owner/name. A pre-release returns before
# either is used.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=scripts/version-lib.sh
source "$ROOT/scripts/version-lib.sh"

# True when both arguments are X.Y.Z and the first is lower.
# 10# forces decimal; a bare 08 in (( )) would be an octal error.
version_lt() {
  local left_major left_minor left_patch right_major right_minor right_patch
  IFS=. read -r left_major left_minor left_patch <<<"$1"
  IFS=. read -r right_major right_minor right_patch <<<"$2"
  if ((10#$left_major < 10#$right_major)); then
    return 0
  fi
  if ((10#$left_major > 10#$right_major)); then
    return 1
  fi
  if ((10#$left_minor < 10#$right_minor)); then
    return 0
  fi
  if ((10#$left_minor > 10#$right_minor)); then
    return 1
  fi
  if ((10#$left_patch < 10#$right_patch)); then
    return 0
  fi
  return 1
}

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

# Assignment failure exits. A process substitution would hide a failing gh
# and then treat an empty list as "this tag is the latest".
tags="$(
  gh api --paginate \
    "repos/$GITHUB_REPOSITORY/releases?per_page=100" \
    --jq '.[] | select(.draft == false and .prerelease == false) | .tag_name'
)"

best=""
while IFS= read -r tag; do
  [[ -n "$tag" ]] || continue
  if ! version="$(release_version "$tag" 2>/dev/null)" || [[ "$version" == *-* ]]; then
    echo "note: ignoring non-final release tag $tag" >&2
    continue
  fi
  if [[ -z "$best" ]] || version_lt "$best" "$version"; then
    best="$version"
  fi
done <<<"$tags"

if [[ -z "$best" ]] || ! version_lt "$requested" "$best"; then
  echo true
else
  echo false
fi
