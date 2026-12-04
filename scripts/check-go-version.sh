#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Check that every actions/setup-go step reads .go-version, so the libbox
# toolchain has one source. The file is an exact major.minor.patch: the Go
# release sing-box's pinned build was made with.
#
# Usage: scripts/check-go-version.sh [repo-root]
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"

python3 - "$ROOT" <<'PY'
import re
import sys
from pathlib import Path

root = Path(sys.argv[1])
pin_file = root / ".go-version"
if not pin_file.is_file():
    sys.exit("check-go-version: .go-version is missing")
pin = pin_file.read_text(encoding="utf-8").strip()
if not re.fullmatch(r"\d+\.\d+\.\d+", pin):
    sys.exit(f"check-go-version: .go-version must be major.minor.patch, got {pin!r}")

USES = re.compile(r"^(\s*)(?:-\s+)?uses:\s*[\"']?actions/setup-go@([^\s\"'#]+)")
VERSION_FILE = re.compile(r"^\s*(?:-\s+)?go-version-file:\s*[\"']?([^\s\"'#]+)")
LITERAL = re.compile(r"^\s*(?:-\s+)?go-version:\s*")


def indent(line: str) -> int:
    return len(line) - len(line.lstrip())


errors = []
steps = 0
files = sorted(
    path
    for pattern in ("*.yml", "*.yaml")
    for path in (root / ".github").rglob(pattern)
)
for path in files:
    lines = path.read_text(encoding="utf-8").splitlines()
    relative = path.relative_to(root)
    for number, line in enumerate(lines):
        if not USES.match(line):
            continue
        steps += 1
        step_indent = indent(line) if line.lstrip().startswith("-") else indent(line) - 2
        version_file = None
        literal = None
        for offset in range(number + 1, len(lines)):
            follower = lines[offset]
            if follower.strip() and indent(follower) <= step_indent:
                break
            found = VERSION_FILE.match(follower)
            if found and version_file is None:
                version_file = (offset, found.group(1))
            if literal is None and LITERAL.match(follower):
                literal = offset
        where = f"{relative}:{number + 1}"
        if literal is not None:
            errors.append(
                f"{relative}:{literal + 1} sets go-version; read .go-version "
                f"via go-version-file\n  {lines[literal].strip()}"
            )
        if version_file is None:
            errors.append(
                f"{where} uses actions/setup-go without go-version-file: .go-version\n"
                f"  {line.strip()}"
            )
        else:
            offset, value = version_file
            if value != ".go-version":
                errors.append(
                    f"{relative}:{offset + 1} reads {value}; the pin is .go-version\n"
                    f"  {lines[offset].strip()}"
                )

if steps == 0 and not errors:
    sys.exit("check-go-version: no actions/setup-go steps found under .github/")
if errors:
    for error in errors:
        print(f"check-go-version: {error}", file=sys.stderr)
    sys.exit(1)
print(f"check-go-version: OK ({pin}, {steps} steps)")
PY
