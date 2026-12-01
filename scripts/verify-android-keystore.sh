#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Verify the Android release keystore, its passwords, and its signer identity
# before a release.
# Usage: scripts/verify-android-keystore.sh [--keystore <path>]
#        [--pin-file <path>] [--no-pin]
#
# Reads ANDROID_KEYSTORE_BASE64 (unless --keystore is given),
# ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS, and ANDROID_KEY_PASSWORD.
# The base64 value is materialized into a private temporary file that is
# removed on exit. Requires keytool from a JDK; release.yml installs one with
# actions/setup-java.
#
# The certificate's SHA-256 must match --pin-file (default:
# apps/mobile/android-signing.sha256). Android refuses to install an update
# signed by a different key, so a wrong keystore would publish an APK that
# every installed client must uninstall before using; this catches it before
# the build. --no-pin skips the comparison for a throwaway keystore.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/ice-box-keystore-XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

usage() {
  cat >&2 <<'EOF'
usage: scripts/verify-android-keystore.sh [--keystore <path>]
       [--pin-file <path>] [--no-pin]

  --keystore <path>   use a local keystore instead of ANDROID_KEYSTORE_BASE64
  --pin-file <path>   expected signer certificate SHA-256 hex
                      (default: apps/mobile/android-signing.sha256)
  --no-pin            skip the signer certificate check

Environment:
  ANDROID_KEYSTORE_BASE64    base64 of the .jks file (unless --keystore)
  ANDROID_KEYSTORE_PASSWORD  store password
  ANDROID_KEY_ALIAS          key alias
  ANDROID_KEY_PASSWORD       key password
EOF
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

KEYSTORE=""
PIN_FILE="$ROOT/apps/mobile/android-signing.sha256"
CHECK_PIN=1
while (($# > 0)); do
  case "$1" in
  --keystore)
    KEYSTORE="${2:-}"
    if [[ -z "$KEYSTORE" ]]; then
      echo "--keystore needs a path" >&2
      exit 2
    fi
    shift 2
    ;;
  --pin-file)
    PIN_FILE="${2:-}"
    if [[ -z "$PIN_FILE" ]]; then
      echo "--pin-file needs a path" >&2
      exit 2
    fi
    shift 2
    ;;
  --no-pin)
    CHECK_PIN=0
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    echo "unknown argument: $1" >&2
    usage
    exit 2
    ;;
  esac
done

for name in ANDROID_KEYSTORE_PASSWORD ANDROID_KEY_ALIAS ANDROID_KEY_PASSWORD; do
  if [[ -z "${!name:-}" ]]; then
    echo "$name is empty" >&2
    exit 1
  fi
done

if [[ -z "$KEYSTORE" ]]; then
  if [[ -z "${ANDROID_KEYSTORE_BASE64:-}" ]]; then
    echo "ANDROID_KEYSTORE_BASE64 is empty and --keystore was not given" >&2
    exit 1
  fi
  KEYSTORE="$TMP/release.jks"
  python3 - "$ANDROID_KEYSTORE_BASE64" "$KEYSTORE" <<'PY'
import base64
import binascii
import sys

value = "".join(sys.argv[1].split())
try:
    data = base64.b64decode(value, validate=True)
except (binascii.Error, ValueError) as error:
    raise SystemExit(f"ANDROID_KEYSTORE_BASE64 is not valid base64: {error}")
if not data:
    raise SystemExit("ANDROID_KEYSTORE_BASE64 decoded to an empty file")
with open(sys.argv[2], "wb") as handle:
    handle.write(data)
PY
  chmod 600 "$KEYSTORE"
fi

if [[ ! -f "$KEYSTORE" ]]; then
  echo "keystore not found: $KEYSTORE" >&2
  exit 1
fi
if ! command -v keytool >/dev/null 2>&1; then
  echo "keytool is required (install a JDK; release.yml uses actions/setup-java)" >&2
  exit 1
fi

if ! keytool -list -keystore "$KEYSTORE" \
  -storepass:env ANDROID_KEYSTORE_PASSWORD -alias "$ANDROID_KEY_ALIAS" \
  >/dev/null 2>"$TMP/keytool-list.err"; then
  cat "$TMP/keytool-list.err" >&2
  echo "Android keystore, store password, or alias is invalid" >&2
  exit 1
fi

# -certreq decrypts the private key entry, so it also validates the key
# password. It does not modify the keystore.
if ! keytool -certreq -alias "$ANDROID_KEY_ALIAS" -keystore "$KEYSTORE" \
  -storepass:env ANDROID_KEYSTORE_PASSWORD -keypass:env ANDROID_KEY_PASSWORD \
  -file "$TMP/request.csr" >/dev/null 2>"$TMP/keytool-key.err"; then
  cat "$TMP/keytool-key.err" >&2
  echo "ANDROID_KEY_PASSWORD is wrong or '$ANDROID_KEY_ALIAS' is not a private key" >&2
  exit 1
fi

if [[ "$CHECK_PIN" == 1 ]]; then
  if [[ ! -f "$PIN_FILE" ]]; then
    echo "Android signer pin not found: $PIN_FILE" >&2
    exit 1
  fi
  expected="$(grep -Eo '^[0-9a-fA-F]{64}$' "$PIN_FILE" | head -n 1 | tr 'A-F' 'a-f' || true)"
  if [[ -z "$expected" ]]; then
    echo "$PIN_FILE has no 64-character SHA-256 line" >&2
    exit 1
  fi
  if ! keytool -exportcert -alias "$ANDROID_KEY_ALIAS" -keystore "$KEYSTORE" \
    -storepass:env ANDROID_KEYSTORE_PASSWORD -file "$TMP/signer.der" \
    >/dev/null 2>"$TMP/keytool-export.err"; then
    cat "$TMP/keytool-export.err" >&2
    echo "cannot export the signer certificate from the Android keystore" >&2
    exit 1
  fi
  actual="$(sha256_file "$TMP/signer.der")"
  if [[ "$actual" != "$expected" ]]; then
    echo "Android signer certificate does not match $PIN_FILE" >&2
    echo "  expected: $expected" >&2
    echo "  actual:   $actual" >&2
    echo "Installed clients cannot install an APK signed by a different key;" >&2
    echo "use the original release keystore (docs/release-process.md)." >&2
    exit 1
  fi
  echo "verify-android-keystore: signer certificate matches $PIN_FILE"
fi

echo "verify-android-keystore: OK (alias $ANDROID_KEY_ALIAS)"
