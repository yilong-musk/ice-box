#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fixture checks for scripts/verify-android-keystore.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/scripts/verify-android-keystore.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-keystore-fixture-XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

fail() {
  echo "test-verify-android-keystore: $*" >&2
  exit 1
}

# The fake signer certificate: any bytes work, the fixture pins their digest.
SIGNER_BYTES="fixture-signer-certificate"

mkdir -p "$TMP/bin"
cat >"$TMP/bin/keytool" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
alias=""
file=""
certreq=0
exportcert=0
while (($# > 0)); do
  case "$1" in
  -alias)
    alias="${2:-}"
    shift 2
    ;;
  -file)
    file="${2:-}"
    shift 2
    ;;
  -certreq)
    certreq=1
    shift
    ;;
  -exportcert)
    exportcert=1
    shift
    ;;
  *)
    shift
    ;;
  esac
done
if [[ "${ANDROID_KEYSTORE_PASSWORD:-}" != "store-pass" ]]; then
  echo "Keystore was tampered with, or password was incorrect" >&2
  exit 1
fi
if [[ "$alias" != "ice-box" ]]; then
  echo "Alias <$alias> does not exist" >&2
  exit 1
fi
if [[ "$certreq" == "1" ]]; then
  if [[ "${ANDROID_KEY_PASSWORD:-}" != "key-pass" ]]; then
    echo "Cannot recover key" >&2
    exit 1
  fi
  if [[ -n "$file" ]]; then
    printf 'csr\n' >"$file"
  fi
  exit 0
fi
if [[ "$exportcert" == "1" ]]; then
  if [[ -n "$file" ]]; then
    printf '%s' "$FIXTURE_SIGNER_BYTES" >"$file"
  fi
  exit 0
fi
echo "ice-box, PrivateKeyEntry,"
EOF
chmod +x "$TMP/bin/keytool"

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s' "$1" | sha256sum | cut -d' ' -f1
  else
    printf '%s' "$1" | shasum -a 256 | cut -d' ' -f1
  fi
}

BASE64="$(python3 -c 'import base64; print(base64.b64encode(b"fake-jks").decode())')"
PIN="$(sha256_file "$SIGNER_BYTES")"
PIN_FILE="$TMP/pin.sha256"
printf '# fixture pin\n%s\n' "$PIN" >"$PIN_FILE"
printf '%s\n' "$(printf '0%.0s' {1..64})" >"$TMP/wrong-pin.sha256"
printf '# no digest here\n' >"$TMP/empty-pin.sha256"

run() {
  local base64="$1"
  local store="$2"
  local alias="$3"
  local key="$4"
  FIXTURE_SIGNER_BYTES="$SIGNER_BYTES" PATH="$TMP/bin:$PATH" \
    ANDROID_KEYSTORE_BASE64="$base64" \
    ANDROID_KEYSTORE_PASSWORD="$store" \
    ANDROID_KEY_ALIAS="$alias" \
    ANDROID_KEY_PASSWORD="$key" \
    bash "$SCRIPT" --pin-file "$PIN_FILE"
}

run_nopin() {
  local base64="$1"
  local store="$2"
  local alias="$3"
  local key="$4"
  FIXTURE_SIGNER_BYTES="$SIGNER_BYTES" PATH="$TMP/bin:$PATH" \
    ANDROID_KEYSTORE_BASE64="$base64" \
    ANDROID_KEYSTORE_PASSWORD="$store" \
    ANDROID_KEY_ALIAS="$alias" \
    ANDROID_KEY_PASSWORD="$key" \
    bash "$SCRIPT" --no-pin
}

expect_ok() {
  local name="$1"
  shift
  if ! "$@" >/dev/null 2>&1; then
    echo "test-verify-android-keystore: $name: expected success" >&2
    "$@" >&2 || true
    exit 1
  fi
}

expect_fail() {
  local name="$1"
  local needle="$2"
  shift 2
  local err
  if err="$("$@" 2>&1)"; then
    echo "test-verify-android-keystore: $name: expected failure" >&2
    exit 1
  fi
  if ! grep -q "$needle" <<<"$err"; then
    echo "test-verify-android-keystore: $name: missing '$needle' in:" >&2
    printf '%s\n' "$err" >&2
    exit 1
  fi
}

echo "== keystore checks =="
expect_ok "valid" run "$BASE64" store-pass ice-box key-pass
printf 'local-jks\n' >"$TMP/local.jks"
expect_ok "local-file" env FIXTURE_SIGNER_BYTES="$SIGNER_BYTES" PATH="$TMP/bin:$PATH" \
  ANDROID_KEYSTORE_PASSWORD=store-pass ANDROID_KEY_ALIAS=ice-box \
  ANDROID_KEY_PASSWORD=key-pass bash "$SCRIPT" --keystore "$TMP/local.jks" \
  --pin-file "$PIN_FILE"
expect_ok "skips-pin" run_nopin "$BASE64" store-pass ice-box key-pass

echo "== signer pin =="
expect_fail "wrong-signer" "does not match" \
  env FIXTURE_SIGNER_BYTES="$SIGNER_BYTES" PATH="$TMP/bin:$PATH" \
  ANDROID_KEYSTORE_BASE64="$BASE64" ANDROID_KEYSTORE_PASSWORD=store-pass \
  ANDROID_KEY_ALIAS=ice-box ANDROID_KEY_PASSWORD=key-pass \
  bash "$SCRIPT" --pin-file "$TMP/wrong-pin.sha256"
expect_fail "pin-without-digest" "no 64-character SHA-256" \
  env FIXTURE_SIGNER_BYTES="$SIGNER_BYTES" PATH="$TMP/bin:$PATH" \
  ANDROID_KEYSTORE_BASE64="$BASE64" ANDROID_KEYSTORE_PASSWORD=store-pass \
  ANDROID_KEY_ALIAS=ice-box ANDROID_KEY_PASSWORD=key-pass \
  bash "$SCRIPT" --pin-file "$TMP/empty-pin.sha256"
expect_fail "missing-pin-file" "pin not found" \
  env FIXTURE_SIGNER_BYTES="$SIGNER_BYTES" PATH="$TMP/bin:$PATH" \
  ANDROID_KEYSTORE_BASE64="$BASE64" ANDROID_KEYSTORE_PASSWORD=store-pass \
  ANDROID_KEY_ALIAS=ice-box ANDROID_KEY_PASSWORD=key-pass \
  bash "$SCRIPT" --pin-file "$TMP/missing.sha256"

echo "== failures =="
expect_fail "wrong-store-password" "store password" \
  run "$BASE64" wrong-pass ice-box key-pass
expect_fail "wrong-alias" "alias" run "$BASE64" store-pass other-alias key-pass
expect_fail "wrong-key-password" "ANDROID_KEY_PASSWORD is wrong" \
  run "$BASE64" store-pass ice-box wrong-pass
expect_fail "invalid-base64" "base64" run "not base64!" store-pass ice-box key-pass
expect_fail "missing-base64" "ANDROID_KEYSTORE_BASE64 is empty" \
  run "" store-pass ice-box key-pass
expect_fail "missing-alias" "ANDROID_KEY_ALIAS is empty" \
  run "$BASE64" store-pass "" key-pass

echo "test-verify-android-keystore: OK"
