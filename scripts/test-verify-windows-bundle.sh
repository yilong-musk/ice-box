#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/verify-windows-bundle.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/scripts/verify-windows-bundle.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-verify-windows-XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

FIXTURE="$TMP/repo"
BUNDLE="$FIXTURE/bundle/nsis"
mkdir -p "$FIXTURE/scripts" "$TMP/bin" "$BUNDLE"
cp "$SCRIPT" "$FIXTURE/scripts/verify-windows-bundle.sh"

touch "$BUNDLE/ice-box_1.2.3_x64-setup.exe"
echo "signature" >"$BUNDLE/ice-box_1.2.3_x64-setup.exe.sig"

cat >"$TMP/bin/7z" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' 'sing-box.exe' 'libcronet.dll' 'ice-tun-launcher.exe'
EOF
chmod +x "$TMP/bin/7z"
export PATH="$TMP/bin:$PATH"

run() {
  bash "$FIXTURE/scripts/verify-windows-bundle.sh" "$@"
}

expect_ok() {
  if ! run "$@" >/dev/null 2>&1; then
    echo "test-verify-windows-bundle: expected success: $*" >&2
    run "$@" >&2 || true
    exit 1
  fi
}

expect_fail() {
  if run "$@" >/dev/null 2>&1; then
    echo "test-verify-windows-bundle: expected failure: $*" >&2
    exit 1
  fi
}

expect_ok --bundle-dir "$BUNDLE"
expect_ok --bundle-dir "$BUNDLE" --release --version 1.2.3

mv "$BUNDLE/ice-box_1.2.3_x64-setup.exe" "$BUNDLE/wrong.exe"
expect_fail --bundle-dir "$BUNDLE" --release --version 1.2.3
mv "$BUNDLE/wrong.exe" "$BUNDLE/ice-box_1.2.3_x64-setup.exe"

rm "$BUNDLE/ice-box_1.2.3_x64-setup.exe.sig"
expect_fail --bundle-dir "$BUNDLE" --release --version 1.2.3
echo "signature" >"$BUNDLE/ice-box_1.2.3_x64-setup.exe.sig"

cat >"$TMP/bin/7z" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' 'sing-box.exe'
EOF
chmod +x "$TMP/bin/7z"
expect_fail --bundle-dir "$BUNDLE"

echo "test-verify-windows-bundle: OK"