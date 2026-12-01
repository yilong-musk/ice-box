#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Check an ice-box APK signature.
# Usage: scripts/verify-android-apk.sh [--release] [--version <ver>]
#        [--pin-file <path> | --no-pin] <apk>
#
# Without --release, the APK must verify (the CI debug APK is signed with
# the Android debug key). With --release, the signer must not be that debug
# key, must match the committed signer digest, the native libraries must be
# arm64-v8a only and deflated (not stored for mmap), and resources.arsc must
# carry only the app-supported locales kept by androidResources.localeFilters
# in app/build.gradle.kts.
#
# --version checks the APK manifest versionName and versionCode against the
# release version (the versionCode comes from scripts/android-version-code.sh).
#
# --release-certs-text reads `apksigner verify --print-certs` output on stdin
# and applies only the release signer checks. --release-listing-text does the
# same for `unzip -v` output, --release-locales-text checks the locales line
# of `aapt2 dump badging` output, and --release-badging-text <ver> checks the
# version in that output. scripts/test-verify-android-apk.sh uses these
# so the checks stay covered without an SDK.
#
# --pin-file <path> overrides the committed signer digest
# (apps/mobile/android-signing.sha256); --no-pin skips the digest comparison
# for a throwaway signing key (the CI release dry run does this).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# apksigner spells the signer line two ways:
#   Signer #1 certificate DN:  (build-tools 36)
#   V2 Signer: certificate DN: (the copy on GitHub-hosted runners)
# Both lines contain "certificate DN:".
#
# Match with [[ ]] rather than `grep -q`. Under `set -o pipefail`, grep -q
# closes the pipe at the first hit and the writer dies with SIGPIPE, so a
# listing that does contain lib/arm64-v8a/ is reported as missing.
check_release_certs() {
  local certs="$1"
  if [[ "$certs" == *"CN=Android Debug"* ]]; then
    echo "release APK is signed with the Android debug key" >&2
    return 1
  fi
  if [[ "$certs" != *"certificate DN:"* ]]; then
    echo "release APK has no signer certificate" >&2
    printf '%s\n' "$certs" >&2
    return 1
  fi
}

# Android installs an update only when its signer certificate matches the
# installed APK's. The expected digest is committed in
# apps/mobile/android-signing.sha256, and the preflight checks the keystore
# against the same file, so this is the end-to-end half of that pin.
check_release_signer_pin() {
  local certs="$1"
  local pin_file="$2"
  if [[ -z "$pin_file" || ! -f "$pin_file" ]]; then
    echo "Android signer pin not found: ${pin_file:-<empty>}" >&2
    return 1
  fi
  local expected
  expected="$(grep -Eo '^[0-9a-fA-F]{64}$' "$pin_file" | head -n 1 | tr 'A-F' 'a-f' || true)"
  if [[ -z "$expected" ]]; then
    echo "$pin_file has no 64-character SHA-256 line" >&2
    return 1
  fi
  local actual
  actual="$(printf '%s\n' "$certs" |
    sed -n 's/.*certificate SHA-256 digest:[[:space:]]*//p' |
    head -n 1 |
    tr -d ' :' |
    tr 'A-F' 'a-f')"
  if [[ -z "$actual" ]]; then
    echo "apksigner output has no certificate SHA-256 digest" >&2
    return 1
  fi
  if [[ "$actual" != "$expected" ]]; then
    echo "APK signer certificate does not match $pin_file" >&2
    echo "  expected: $expected" >&2
    echo "  actual:   $actual" >&2
    echo "Installed clients cannot install this APK over the previous one." >&2
    return 1
  fi
}

check_release_listing() {
  local listing="$1"
  if [[ "$listing" != *"lib/arm64-v8a/"* ]]; then
    echo "release APK is missing lib/arm64-v8a" >&2
    return 1
  fi
  if [[ "$listing" =~ lib/(x86_64|x86|armeabi-v7a|armeabi)/ ]]; then
    echo "release APK contains an ABI other than arm64-v8a" >&2
    return 1
  fi
  # `unzip -v` columns: Length Method Size Cmpr Date Time CRC-32 Name.
  # packaging.jniLibs.useLegacyPackaging deflates the .so files; "Stored"
  # means the block is gone and the download is back to ~3x the size.
  local stored
  stored="$(awk '$NF ~ /^lib\/.*\.so$/ && $2 == "Stored" { print $NF }' <<<"$listing")"
  if [[ -n "$stored" ]]; then
    echo "release APK stores native libraries uncompressed:" >&2
    printf '%s\n' "$stored" >&2
    return 1
  fi
  if [[ "$listing" != *"Defl:"* ]]; then
    echo "release APK listing has no compression method column (expected unzip -v)" >&2
    return 1
  fi
}

# Allowed resource locales. '--_--' is the default (English) configuration.
check_release_locales() {
  local badging="$1"
  local line
  line="$(awk '/^locales: / { sub(/^locales: /, ""); print; exit }' <<<"$badging")"
  if [[ -z "$line" ]]; then
    echo "release APK badging has no locales line" >&2
    return 1
  fi
  local extra=() loc
  for loc in $line; do
    loc="${loc//\'/}"
    case "$loc" in
    --_-- | en | en-* | zh-CN | zh-TW | zh-HK | ru | ru-* | ja | ja-* | fa | fa-* | \
      ar | ar-* | ko | ko-* | tr | tr-* | vi | vi-* | id | id-* | in | in-* | \
      es | es-* | de | de-* | fr | fr-* | pt | pt-* | uk | uk-*) ;;
    *) extra+=("$loc") ;;
    esac
  done
  if ((${#extra[@]} > 0)); then
    echo "release APK has resource locales outside supported languages: ${extra[*]}" >&2
    return 1
  fi
}

check_release_version() {
  local badging="$1"
  local want="$2"
  if [[ -z "$want" ]]; then
    echo "expected release version is empty" >&2
    return 1
  fi
  local want_code
  if ! want_code="$(bash "$SCRIPT_DIR/android-version-code.sh" "$want" 2>/dev/null)"; then
    echo "expected release version '$want' is not a valid version" >&2
    return 1
  fi
  local got_name got_code
  got_name="$(printf '%s\n' "$badging" |
    sed -n "s/^package:.*versionName='\([^']*\)'.*$/\1/p" |
    head -n 1)"
  if [[ "$got_name" != "$want" ]]; then
    echo "release APK versionName '$got_name' does not match expected '$want'" >&2
    return 1
  fi
  got_code="$(printf '%s\n' "$badging" |
    sed -n "s/^package:.*versionCode='\([^']*\)'.*$/\1/p" |
    head -n 1)"
  if [[ "$got_code" != "$want_code" ]]; then
    echo "release APK versionCode '$got_code' does not match expected '$want_code'" >&2
    return 1
  fi
}

if [[ "${1:-}" == "--release-certs-text" ]]; then
  # The pin file is optional here so the signer lines stay testable without
  # a committed digest; the real APK path below always checks one.
  shift
  PIN=""
  while (($# > 0)); do
    case "$1" in
    --pin-file)
      PIN="${2:-}"
      shift 2
      ;;
    *) shift ;;
    esac
  done
  certs="$(cat)"
  check_release_certs "$certs" || exit 1
  if [[ -n "$PIN" ]]; then
    check_release_signer_pin "$certs" "$PIN" || exit 1
  fi
  exit 0
fi

if [[ "${1:-}" == "--release-listing-text" ]]; then
  check_release_listing "$(cat)"
  exit 0
fi

if [[ "${1:-}" == "--release-locales-text" ]]; then
  check_release_locales "$(cat)"
  exit 0
fi

if [[ "${1:-}" == "--release-badging-text" ]]; then
  check_release_version "$(cat)" "${2:-}"
  exit 0
fi

RELEASE=0
EXPECT_VERSION=""
PIN_FILE="$SCRIPT_DIR/../apps/mobile/android-signing.sha256"
NO_PIN=0
while (($# > 0)); do
  case "$1" in
  --release)
    RELEASE=1
    shift
    ;;
  --version)
    EXPECT_VERSION="${2:-}"
    if [[ -z "$EXPECT_VERSION" ]]; then
      echo "--version needs a value" >&2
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
    NO_PIN=1
    shift
    ;;
  --*)
    echo "unknown option: $1" >&2
    exit 2
    ;;
  *)
    break
    ;;
  esac
done
APK="${1:-}"
if [[ -z "$APK" || ! -f "$APK" ]]; then
  echo "usage: $0 [--release] [--version <ver>] [--pin-file <path> | --no-pin] <apk>" >&2
  exit 1
fi

if [[ -z "${ANDROID_HOME:-}" ]]; then
  if [[ -d "$HOME/Android/Sdk" ]]; then
    ANDROID_HOME="$HOME/Android/Sdk"
  elif [[ -d "$HOME/Library/Android/sdk" ]]; then
    ANDROID_HOME="$HOME/Library/Android/sdk"
  fi
fi
if [[ -z "${ANDROID_HOME:-}" || ! -d "$ANDROID_HOME" ]]; then
  echo "Android SDK not found (set ANDROID_HOME)" >&2
  exit 1
fi
export ANDROID_HOME

find_build_tools() {
  local name="$1"
  local found
  found="$(find "$ANDROID_HOME/build-tools" -type f -name "$name")"
  if [[ -z "$found" ]]; then
    return 1
  fi
  # Version sort so build-tools 35 wins over 9 (plain sort would not).
  if sort -V </dev/null >/dev/null 2>&1; then
    printf '%s\n' "$found" | sort -V | tail -n 1
  else
    printf '%s\n' "$found" | sort | tail -n 1
  fi
}

APKSIGNER="$(find_build_tools apksigner || true)"
if [[ -z "$APKSIGNER" ]]; then
  echo "apksigner not found under $ANDROID_HOME/build-tools" >&2
  exit 1
fi

"$APKSIGNER" verify --verbose --print-certs "$APK"

if [[ "$RELEASE" == 1 ]]; then
  if ! certs="$("$APKSIGNER" verify --print-certs "$APK" 2>&1)"; then
    printf '%s\n' "$certs" >&2
    exit 1
  fi
  check_release_certs "$certs"
  if [[ "$NO_PIN" == 0 ]]; then
    check_release_signer_pin "$certs" "$PIN_FILE"
  fi
  check_release_listing "$(unzip -v "$APK")"
fi

if [[ "$RELEASE" == 1 || -n "$EXPECT_VERSION" ]]; then
  AAPT="$(find_build_tools aapt2 || true)"
  if [[ -z "$AAPT" ]]; then
    AAPT="$(find_build_tools aapt || true)"
  fi
  if [[ -z "$AAPT" ]]; then
    echo "aapt/aapt2 not found under $ANDROID_HOME/build-tools" >&2
    exit 1
  fi
  badging="$("$AAPT" dump badging "$APK")"
  if [[ "$RELEASE" == 1 ]]; then
    check_release_locales "$badging"
  fi
  if [[ -n "$EXPECT_VERSION" ]]; then
    check_release_version "$badging" "$EXPECT_VERSION"
  fi
fi

echo "verify-android-apk: OK ($APK)"
