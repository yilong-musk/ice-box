#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Prepare a formal release PR in one command (docs/release-process.md, steps 1-3):
#
#   1. start release/vX.Y.Z from an up-to-date main
#   2. scripts/bump-version.sh (version sources + CHANGELOG.md Unreleased roll)
#   3. scripts/gate-local.sh --full and scripts/capture-docs.sh
#   4. commit the release files, push the branch, and open the PR
#
# After the PR is merged and CI on main is green, start the release from the
# Actions tab or with:
#   gh workflow run release.yml -f tag=vX.Y.Z -f mode=release
#
# Usage: scripts/release.sh <X.Y.Z[-suffix]> [--no-changelog] [--no-push]
#   --no-changelog  passed to bump-version.sh (the version section already exists)
#   --no-push       stop after the local commit; push and open the PR yourself
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
# shellcheck source=scripts/version-lib.sh
source "$ROOT/scripts/version-lib.sh"

VERSION=""
BUMP_ARGS=()
PUSH=1
for arg in "$@"; do
  case "$arg" in
  --no-changelog) BUMP_ARGS+=(--no-changelog) ;;
  --no-push) PUSH=0 ;;
  -h | --help)
    sed -n '3,17p' "$0" | sed 's/^# \{0,1\}//'
    exit 0
    ;;
  -*)
    echo "release: unknown argument: $arg" >&2
    exit 2
    ;;
  *)
    if [[ -n "$VERSION" ]]; then
      echo "release: unexpected argument: $arg" >&2
      exit 2
    fi
    VERSION="$arg"
    ;;
  esac
done
if [[ -z "$VERSION" ]] || ! VERSION="$(release_version "$VERSION")"; then
  echo "usage: $0 <X.Y.Z[-suffix]> [--no-changelog] [--no-push]" >&2
  exit 2
fi
TAG="v$VERSION"
BRANCH="release/$TAG"

die() {
  echo "release: $*" >&2
  exit 1
}

# Files a release commit may change. Anything else left dirty by the gate or
# the captures stops the script instead of being committed silently.
RELEASE_FILES=(
  CHANGELOG.md
  Cargo.toml
  Cargo.lock
  apps/desktop/package.json
  apps/desktop/package-lock.json
  apps/mobile/package.json
  apps/mobile/src-tauri/tauri.conf.json
  docs/images/hero.id.webp
  docs/images/hero.de.webp
  docs/images/hero.webp
  docs/images/hero.es.webp
  docs/images/hero.fr.webp
  docs/images/hero.pt-BR.webp
  docs/images/hero.vi.webp
  docs/images/hero.tr.webp
  docs/images/hero.ru.webp
  docs/images/hero.uk.webp
  docs/images/hero.ar.webp
  docs/images/hero.fa.webp
  docs/images/hero.ja.webp
  docs/images/hero.ko.webp
  docs/images/hero.zh-CN.webp
  docs/images/hero.zh-TW.webp
)

echo "== checking the working tree =="
[[ -z "$(git status --porcelain)" ]] || die "the working tree is not clean"
[[ "$(git branch --show-current)" == main ]] || die "run from main"
git fetch --quiet origin main --tags
[[ "$(git rev-parse HEAD)" == "$(git rev-parse origin/main)" ]] ||
  die "main is not at origin/main; pull first"
if git rev-parse --verify --quiet "refs/tags/$TAG" >/dev/null; then
  die "tag $TAG already exists; versions are never reused"
fi
if git ls-remote --exit-code --heads origin "$BRANCH" >/dev/null 2>&1; then
  die "branch $BRANCH already exists on origin"
fi

git switch -c "$BRANCH"

# Until the release commit exists, a failure puts the repository back on main
# and removes the new branch, so the same command can be run again after the
# fix. The tree was clean at the start, so every change here is the script's.
COMMITTED=0
rollback_on_failure() {
  local status=$?
  if [[ "$status" != 0 && "$COMMITTED" == 0 ]]; then
    echo "release: failed; discarding the release changes and returning to main" >&2
    git reset --quiet --hard HEAD
    git switch --quiet main
    git branch --quiet -D "$BRANCH"
  fi
  exit "$status"
}
trap rollback_on_failure EXIT

echo "== bump version =="
# ${a[@]+...} keeps an empty array working under `set -u` on bash < 4.4 (macOS).
bash scripts/bump-version.sh "$VERSION" ${BUMP_ARGS[@]+"${BUMP_ARGS[@]}"}

echo "== release notes check =="
if ! bash scripts/release-notes.sh --require-highlights "$TAG" >/dev/null 2>&1; then
  echo "release: warning: no non-empty '### Highlights' for $TAG in CHANGELOG.md" >&2
  echo "  The GitHub release body and updater notes will fall back to 'Fixes and improvements'." >&2
  echo "  Add 2-5 user-visible bullets under '### Highlights' before merging the release PR." >&2
fi

echo "== release preflight (local) =="
# Check ordering against every local tag and published release before the
# expensive gate. The workflow repeats the check with paginated data.
PREFLIGHT_ARGS=()
while IFS= read -r existing; do
  [[ -n "$existing" ]] || continue
  release_version "$existing" >/dev/null 2>&1 || continue
  PREFLIGHT_ARGS+=(--existing-tag "$existing")
done < <(git tag -l 'v*')
if ! latest_releases="$(gh release list --limit 100 --json tagName,isDraft \
  --jq '.[] | select(.isDraft == false) | .tagName' 2>/dev/null)"; then
  echo "release: warning: cannot read published releases; the workflow preflight will check ordering" >&2
  latest_releases=""
fi
while IFS= read -r latest; do
  [[ -n "$latest" ]] || continue
  release_version "$latest" >/dev/null 2>&1 || continue
  PREFLIGHT_ARGS+=(--latest-tag "$latest")
done <<<"$latest_releases"
bash scripts/release-preflight.sh "$TAG" ${PREFLIGHT_ARGS[@]+"${PREFLIGHT_ARGS[@]}"}

echo "== full local gate =="
bash scripts/gate-local.sh --full

echo "== documentation captures =="
bash scripts/capture-docs.sh

unexpected="$(
  git status --porcelain --untracked-files=all | cut -c4- |
    grep -Fvx -f <(printf '%s\n' "${RELEASE_FILES[@]}") || true
)"
if [[ -n "$unexpected" ]]; then
  die "unexpected changes outside the release files (commit or discard them first):
$unexpected"
fi

git add -- "${RELEASE_FILES[@]}"
git commit -m "release: $TAG"
COMMITTED=1

if [[ "$PUSH" == 0 ]]; then
  echo "release: committed on $BRANCH; push it and open a PR to main when ready"
  exit 0
fi

git push -u origin "$BRANCH"
gh pr create --base main --head "$BRANCH" --title "release: $TAG" --body "$(
  cat <<EOF
Release $TAG.

- Version sources bumped with \`scripts/bump-version.sh\`
- CHANGELOG.md section: \`$(bash scripts/release-notes.sh "$TAG" | tail -n 1 | sed 's/.*(\(.*\))/\1/')\`
- \`scripts/gate-local.sh --full\` and \`scripts/capture-docs.sh\` ran locally

After merge and a green CI run on main:
\`gh workflow run release.yml -f tag=$TAG -f mode=release\`
(add \`-f sha=<merge commit>\` if other PRs landed after this one)
EOF
)"

echo "release: PR opened for $TAG"
