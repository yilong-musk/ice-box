#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fail on high or critical npm advisories that are not allowlisted below.
# Every app is audited even when an earlier one fails.
#
# Usage: scripts/npm-audit.sh <app>...   (apps/<app> holds package-lock.json)
# Needs npm 11: npm 10 still calls the retired quick audit endpoint, which can
# reject a valid lockfile with "Invalid package tree" (400).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"

if [[ "$#" -eq 0 ]]; then
  echo "usage: $0 <app>..." >&2
  exit 2
fi

check_report() {
  local report="$1"
  node - "$report" <<'JS'
  const fs = require("node:fs");

  // Temporary high/critical advisory exemptions with no patched release
  // yet (mirrors deny.toml for RustSec). Keyed by GHSA ID -> package name.
  const ALLOWED = new Map([
    // picomatch <=4.0.7 (latest on npm) ReDoS on untrusted extglobs;
    // pulled only by vite/vitest devDependencies for static project globs.
    ["GHSA-fc5q-39xc-vjpf", "picomatch"],
  ]);

  const SEVERE = new Set(["high", "critical"]);
  const GHSA_RE = /GHSA-[a-z0-9]{4}-[a-z0-9]{4}-[a-z0-9]{4}/i;

  let report;
  try {
    report = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
  } catch (err) {
    console.error(`npm audit did not return valid JSON: ${err.message}`);
    process.exit(1);
  }
  if (
    !report ||
    report.error ||
    report.auditReportVersion !== 2 ||
    typeof report.vulnerabilities !== "object" ||
    report.vulnerabilities === null
  ) {
    console.error(
      "npm audit failed before producing a v2 report:",
      report?.message ?? report,
    );
    process.exit(1);
  }

  const vulns = report.vulnerabilities;
  const blocked = new Set();
  const ignored = new Set();

  function matchAllowed(via) {
    if (!via || typeof via !== "object") return null;
    const ghsa = String(via.url ?? "").match(GHSA_RE)?.[0];
    return ghsa && ALLOWED.get(ghsa) === via.name ? ghsa : null;
  }

  // First pass: check every direct advisory object so cycles in the
  // transitive dependency graph can never hide an unallowed advisory.
  for (const entry of Object.values(vulns)) {
    for (const via of entry?.via ?? []) {
      if (!via || typeof via !== "object" || !SEVERE.has(via.severity)) {
        continue;
      }
      const ghsa = matchAllowed(via);
      if (ghsa) {
        ignored.add(`${ghsa} (${via.name}: ${via.title})`);
      } else {
        blocked.add(
          `${via.name} [${via.severity}] ${via.title} (${via.url ?? "no url"})`,
        );
      }
    }
  }

  // Second pass: recompute effective severity across string `via` edges
  // so a high/critical entry with missing/unknown `via` fails closed.
  const memo = new Map();
  const visiting = new Set();
  function hasUnignoredSevere(pkg) {
    if (memo.has(pkg)) return memo.get(pkg);
    if (visiting.has(pkg)) return false;
    visiting.add(pkg);
    const entry = vulns[pkg];
    let severe = false;
    if (entry && Array.isArray(entry.via) && entry.via.length > 0) {
      for (const via of entry.via) {
        if (typeof via === "string") {
          if (hasUnignoredSevere(via)) severe = true;
        } else if (
          via &&
          typeof via === "object" &&
          SEVERE.has(via.severity) &&
          !matchAllowed(via)
        ) {
          severe = true;
        }
      }
    } else if (entry && SEVERE.has(entry.severity)) {
      severe = true;
    }
    visiting.delete(pkg);
    memo.set(pkg, severe);
    return severe;
  }

  for (const [pkg, entry] of Object.entries(vulns)) {
    if (SEVERE.has(entry?.severity) && hasUnignoredSevere(pkg) && blocked.size === 0) {
      blocked.add(`${pkg} [${entry.severity}] (unrecognized via metadata)`);
    }
  }

  for (const note of ignored) {
    console.log(`npm audit: ignored allowlisted advisory ${note}`);
  }
  if (blocked.size > 0) {
    console.error("npm audit: unignored high/critical advisories:");
    for (const line of blocked) {
      console.error(`  - ${line}`);
    }
    process.exit(1);
  }
  console.log("npm audit: OK (no unignored high/critical advisories)");
JS
}

report="$(mktemp)"
trap 'rm -f "$report"' EXIT
failed=()
for app in "$@"; do
  echo "== npm audit ($app) =="
  dir="$ROOT/apps/$app"
  if [[ ! -f "$dir/package-lock.json" ]]; then
    echo "npm audit: apps/$app has no package-lock.json" >&2
    failed+=("$app")
    continue
  fi
  if ! (cd "$dir" && npm ci --ignore-scripts --no-audit --no-fund); then
    failed+=("$app")
    continue
  fi
  (cd "$dir" && npm audit --json >"$report") || true
  check_report "$report" || failed+=("$app")
done

if [[ "${#failed[@]}" -gt 0 ]]; then
  echo "npm audit: failed for ${failed[*]}" >&2
  exit 1
fi
