#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Check that every workflow job that compiles the project runs on a pinned
# runner image. A `*-latest` label moves to a new OS, SDK, and compiler when
# GitHub rolls it forward, which silently changes what CI tests and what the
# release ships. Jobs that only call APIs or scripts may keep `*-latest`.
#
# A job compiles when one of its steps uses dtolnay/rust-toolchain, directly
# or through a local composite action under .github/actions/. Its
# `runs-on` value, or every `runner:` value of its matrix when `runs-on` reads
# `matrix.runner`, must not end in `-latest`. Bump the pins deliberately, the
# release and CI jobs of a platform together.
#
# Usage: scripts/check-runner-pins.sh [repo-root]
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"

python3 - "$ROOT" <<'PY'
import re
import sys
from pathlib import Path

root = Path(sys.argv[1])
JOB = re.compile(r"^  ([A-Za-z0-9_-]+):\s*$")
RUNS_ON = re.compile(r"^    runs-on:\s*[\"']?([^\"'#]+?)[\"']?\s*(?:#.*)?$")
RUNNER = re.compile(r"^\s+(?:-\s+)?runner:\s*[\"']?([^\s\"'#]+)")
COMPILES = re.compile(r"^\s+(?:-\s+)?uses:\s*[\"']?dtolnay/rust-toolchain@")
LOCAL_ACTION = re.compile(r"^\s+(?:-\s+)?uses:\s*[\"']?\./(\.github/actions/[^\s\"'#@]+)")

errors = []
jobs_checked = 0
action_cache: dict[str, bool] = {}


def action_compiles(rel: str, stack: tuple[str, ...] = ()) -> bool:
    rel = rel.rstrip("/")
    if rel in action_cache:
        return action_cache[rel]
    if rel in stack:
        return False
    candidates = [root / rel / "action.yml", root / rel / "action.yaml"]
    path = next((p for p in candidates if p.is_file()), None)
    if path is None:
        errors.append(f"local action ./{rel} has no action.yml")
        action_cache[rel] = False
        return False
    compiles = False
    for line in path.read_text(encoding="utf-8").splitlines():
        if COMPILES.match(line):
            compiles = True
        elif (match := LOCAL_ACTION.match(line)) is not None:
            compiles = action_compiles(match.group(1), stack + (rel,)) or compiles
    action_cache[rel] = compiles
    return compiles


def check(path: Path, job: dict) -> None:
    global jobs_checked
    if not job or not job["compiles"]:
        return
    jobs_checked += 1
    where = f"{path.relative_to(root)}: job {job['name']}"
    runs_on = job["runs_on"]
    if runs_on is None:
        errors.append(f"{where} has no runs-on")
        return
    if "matrix.runner" in runs_on:
        labels = job["runners"]
        if not labels:
            errors.append(f"{where} reads matrix.runner but its matrix lists no runner")
    elif "${{" in runs_on:
        errors.append(f"{where} computes runs-on ({runs_on}); use a literal label or matrix.runner")
        return
    else:
        labels = [runs_on]
    for label in labels:
        if label.endswith("-latest"):
            errors.append(f"{where} compiles on {label}; pin the image (e.g. macos-26, windows-2025)")


for path in sorted((root / ".github" / "workflows").glob("*.y*ml")):
    in_jobs = False
    job = None
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("jobs:"):
            in_jobs = True
            continue
        if not in_jobs:
            continue
        if line and not line.startswith((" ", "#")):
            check(path, job)
            job = None
            in_jobs = False
            continue
        match = JOB.match(line)
        if match:
            check(path, job)
            job = {"name": match.group(1), "runs_on": None, "runners": [], "compiles": False}
            continue
        if job is None:
            continue
        if (match := RUNS_ON.match(line)) is not None:
            job["runs_on"] = match.group(1).strip()
        elif (match := RUNNER.match(line)) is not None:
            job["runners"].append(match.group(1))
        elif COMPILES.match(line):
            job["compiles"] = True
        elif (match := LOCAL_ACTION.match(line)) is not None and action_compiles(match.group(1)):
            job["compiles"] = True
    check(path, job)

if jobs_checked == 0 and not errors:
    sys.exit("check-runner-pins: no compiling jobs found under .github/workflows")
if errors:
    for error in errors:
        print(f"check-runner-pins: {error}", file=sys.stderr)
    sys.exit(1)
print(f"check-runner-pins: OK ({jobs_checked} compiling jobs)")
PY
