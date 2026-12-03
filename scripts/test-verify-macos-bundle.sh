#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/verify-macos-bundle.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/scripts/verify-macos-bundle.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-verify-macos-XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

FIXTURE="$TMP/repo"
APP="$FIXTURE/bundle/macos/ice-box.app"
mkdir -p "$FIXTURE/scripts" "$TMP/bin" \
  "$APP/Contents/MacOS" "$APP/Contents/Resources" "$FIXTURE/bundle/dmg"
cp "$SCRIPT" "$FIXTURE/scripts/verify-macos-bundle.sh"
cat >"$FIXTURE/scripts/verify-macos-code-sign.sh" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
chmod +x "$FIXTURE/scripts/verify-macos-code-sign.sh"

touch "$APP/Contents/MacOS/ice-box"
chmod +x "$APP/Contents/MacOS/ice-box"
touch "$APP/Contents/Resources/ice-helper"
chmod +x "$APP/Contents/Resources/ice-helper"
touch "$FIXTURE/bundle/macos/ice-box.app.tar.gz"
echo "signature" >"$FIXTURE/bundle/macos/ice-box.app.tar.gz.sig"
touch "$FIXTURE/bundle/dmg/ice-box_1.2.3_aarch64.dmg"

cat >"$TMP/bin/lipo" <<'EOF'
#!/usr/bin/env bash
echo "arm64"
EOF
chmod +x "$TMP/bin/lipo"
export PATH="$TMP/bin:$PATH"

run() {
  bash "$FIXTURE/scripts/verify-macos-bundle.sh" "$@"
}

expect_ok() {
  if ! run "$@" >/dev/null 2>&1; then
    echo "test-verify-macos-bundle: expected success: $*" >&2
    run "$@" >&2 || true
    exit 1
  fi
}

expect_fail() {
  if run "$@" >/dev/null 2>&1; then
    echo "test-verify-macos-bundle: expected failure: $*" >&2
    exit 1
  fi
}

expect_ok --bundle-dir "$FIXTURE/bundle"
expect_ok --bundle-dir "$FIXTURE/bundle" --release --version 1.2.3

mv "$FIXTURE/bundle/dmg/ice-box_1.2.3_aarch64.dmg" "$FIXTURE/bundle/dmg/wrong.dmg"
expect_fail --bundle-dir "$FIXTURE/bundle" --release --version 1.2.3
mv "$FIXTURE/bundle/dmg/wrong.dmg" "$FIXTURE/bundle/dmg/ice-box_1.2.3_aarch64.dmg"

cat >"$TMP/bin/lipo" <<'EOF'
#!/usr/bin/env bash
echo "x86_64 arm64"
EOF
chmod +x "$TMP/bin/lipo"
expect_fail --bundle-dir "$FIXTURE/bundle"

echo "test-verify-macos-bundle: OK"