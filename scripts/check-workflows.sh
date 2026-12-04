#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Lint the workflows and composite actions under .github/.
#   actionlint  workflows: syntax, expressions, `needs` references, and a
#               ShellCheck pass over every `run:` block (the inline release
#               scripts included)
#   zizmor      workflows and actions: security audits (.github/zizmor.yml),
#               such as hash-pinned actions, token permissions, persisted
#               credentials, and template injection
#
# Usage: scripts/check-workflows.sh
# Install the pinned linters with scripts/install-workflow-linters.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

missing=0
for tool in actionlint zizmor shellcheck; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "check-workflows: $tool is not installed (scripts/install-workflow-linters.sh)" >&2
    missing=1
  fi
done
[[ "$missing" == 0 ]] || exit 1

echo "check-workflows: actionlint"
actionlint -color=false

echo "check-workflows: zizmor"
zizmor --offline --no-progress --min-severity medium --format plain .github
