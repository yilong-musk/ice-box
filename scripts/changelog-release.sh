#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Turn the CHANGELOG.md "## [Unreleased]" section into the release section for
# a version and leave a fresh, empty "## [Unreleased]" heading above it.
#
# Usage: scripts/changelog-release.sh <version> [--date YYYY-MM-DD] [--file PATH]
#
# The changelog is human-facing documentation, so it never blocks a release:
# a missing file, a missing/duplicated Unreleased heading, an empty Unreleased
# section, or a section without an Added/Changed/Fixed subsection is reported
# as a warning and the file is left untouched. Only an invalid version or date,
# or a version that already has a section, is an error. Called by
# scripts/bump-version.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=scripts/version-lib.sh
source "$ROOT/scripts/version-lib.sh"

usage() {
  echo "usage: $0 <version> [--date YYYY-MM-DD] [--file PATH]" >&2
}

VERSION=""
DATE="$(date -u +%Y-%m-%d)"
FILE="$ROOT/CHANGELOG.md"
while (($# > 0)); do
  case "$1" in
  --date)
    DATE="${2:-}"
    shift 2 || { usage; exit 2; }
    ;;
  --file)
    FILE="${2:-}"
    shift 2 || { usage; exit 2; }
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  -*)
    echo "unknown argument: $1" >&2
    usage
    exit 2
    ;;
  *)
    if [[ -n "$VERSION" ]]; then
      echo "unexpected argument: $1" >&2
      usage
      exit 2
    fi
    VERSION="$1"
    shift
    ;;
  esac
done

if [[ -z "$VERSION" ]] || ! VERSION="$(release_version "$VERSION")"; then
  usage
  exit 2
fi
if [[ ! "$DATE" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]; then
  echo "invalid date '$DATE' (expected YYYY-MM-DD)" >&2
  exit 2
fi

# Everything below is advisory: the changelog is documentation for humans, so a
# missing or incomplete file warns and leaves the release on its way.
warn() {
  echo "changelog-release: $* (CHANGELOG.md left unchanged)" >&2
}
if [[ ! -f "$FILE" ]]; then
  warn "missing $FILE"
  exit 0
fi

rolled=0
python3 - "$FILE" "$VERSION" "$DATE" <<'PY' || rolled=$?
import re
import sys
from pathlib import Path
path, version, date = Path(sys.argv[1]), sys.argv[2], sys.argv[3]
lines = path.read_text(encoding="utf-8").splitlines(keepends=True)


def warn(message: str) -> None:
    print(f"changelog-release: {message} (CHANGELOG.md left unchanged)", file=sys.stderr)
    # Exit 3 tells the shell wrapper this was an advisory skip, not a roll.
    sys.exit(3)


if any(line.startswith(f"## [{version}]") for line in lines):
    sys.exit(f"CHANGELOG.md already has a section for {version}")

starts = [i for i, line in enumerate(lines) if line.rstrip("\n") == "## [Unreleased]"]
if len(starts) != 1:
    warn("CHANGELOG.md must have exactly one '## [Unreleased]' heading")
start = starts[0]
end = next(
    (i for i in range(start + 1, len(lines)) if lines[i].startswith("## ")),
    len(lines),
)
body = lines[start + 1 : end]
if not "".join(body).strip():
    warn("the Unreleased section of CHANGELOG.md is empty; the release section was not created")
if not re.search(r"^### ", "".join(body), re.MULTILINE):
    warn("the Unreleased section has no '### Added/Changed/Fixed/...' subsection")

new = lines[:start] + ["## [Unreleased]\n", "\n", f"## [{version}] - {date}\n"] + body + lines[end:]
path.write_text("".join(new), encoding="utf-8")
PY

if [[ "$rolled" == 0 ]]; then
  echo "changelog-release: moved Unreleased to [$VERSION] - $DATE"
  exit 0
fi

if [[ "$rolled" == 3 ]]; then
  # Advisory skip: the warning above already explained it, the file is untouched.
  exit 0
fi

# A real error (for example the version already has a section).
exit "$rolled"
