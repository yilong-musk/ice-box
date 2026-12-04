#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Install the pinned cargo-deny binary into a directory, verified by SHA-256.
# Usage: scripts/install-cargo-deny.sh <bin-dir>
#
# Bump CARGO_DENY_VERSION and every digest together.
set -euo pipefail

BIN_DIR="${1:-}"
if [[ -z "$BIN_DIR" ]]; then
  echo "usage: $0 <bin-dir>" >&2
  exit 2
fi
mkdir -p "$BIN_DIR"
BIN_DIR="$(cd "$BIN_DIR" && pwd)"

CARGO_DENY_VERSION=0.22.3

case "$(uname -s)-$(uname -m)" in
Linux-x86_64)
  target=x86_64-unknown-linux-musl
  expected_sha=f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c
  ;;
Linux-aarch64 | Linux-arm64)
  target=aarch64-unknown-linux-musl
  expected_sha=7058ed596d0c395c793f8b9da2a5f9c1701bcf80988bead0e3774b30fc15b68d
  ;;
Darwin-arm64)
  target=aarch64-apple-darwin
  expected_sha=be9bf38764d7b87998a27cd1897e507161bd6ac18fca12609cb292b6853ba4c9
  ;;
*)
  echo "install-cargo-deny: unsupported platform $(uname -s)-$(uname -m)" >&2
  exit 1
  ;;
esac

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

stem="cargo-deny-${CARGO_DENY_VERSION}-${target}"
archive="${stem}.tar.gz"
curl -fsSL --retry 3 -o "$work/$archive" \
  "https://github.com/EmbarkStudios/cargo-deny/releases/download/${CARGO_DENY_VERSION}/${archive}"
actual="$(sha256_of "$work/$archive")"
if [[ "$actual" != "$expected_sha" ]]; then
  echo "install-cargo-deny: $archive has SHA-256 $actual, expected $expected_sha" >&2
  exit 1
fi
tar -xzf "$work/$archive" -C "$work" "${stem}/cargo-deny"
install -m 0755 "$work/${stem}/cargo-deny" "$BIN_DIR/cargo-deny"

"$BIN_DIR/cargo-deny" --version
