#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Install the pinned workflow linters (actionlint, zizmor) into a directory.
# Usage: scripts/install-workflow-linters.sh <bin-dir>
#
# Both downloads are verified against the SHA-256 digests below. Bump the
# version and every digest together.
set -euo pipefail

BIN_DIR="${1:-}"
if [[ -z "$BIN_DIR" ]]; then
  echo "usage: $0 <bin-dir>" >&2
  exit 2
fi
mkdir -p "$BIN_DIR"
BIN_DIR="$(cd "$BIN_DIR" && pwd)"

ACTIONLINT_VERSION=1.7.12
ZIZMOR_VERSION=1.33.1

case "$(uname -s)-$(uname -m)" in
Linux-x86_64)
  actionlint_platform=linux_amd64
  actionlint_sha=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
  ;;
Linux-aarch64 | Linux-arm64)
  actionlint_platform=linux_arm64
  actionlint_sha=325e971b6ba9bfa504672e29be93c24981eeb1c07576d730e9f7c8805afff0c6
  ;;
Darwin-x86_64)
  actionlint_platform=darwin_amd64
  actionlint_sha=5b44c3bc2255115c9b69e30efc0fecdf498fdb63c5d58e17084fd5f16324c644
  ;;
Darwin-arm64)
  actionlint_platform=darwin_arm64
  actionlint_sha=aba9ced2dee8d27fecca3dc7feb1a7f9a52caefa1eb46f3271ea66b6e0e6953f
  ;;
*)
  echo "install-workflow-linters: unsupported platform $(uname -s)-$(uname -m)" >&2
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

archive="actionlint_${ACTIONLINT_VERSION}_${actionlint_platform}.tar.gz"
curl -fsSL --retry 3 -o "$work/$archive" \
  "https://github.com/rhysd/actionlint/releases/download/v${ACTIONLINT_VERSION}/$archive"
actual="$(sha256_of "$work/$archive")"
if [[ "$actual" != "$actionlint_sha" ]]; then
  echo "install-workflow-linters: $archive has SHA-256 $actual, expected $actionlint_sha" >&2
  exit 1
fi
tar -xzf "$work/$archive" -C "$work" actionlint
install -m 0755 "$work/actionlint" "$BIN_DIR/actionlint"

# zizmor ships as a binary wheel; pip refuses any file whose digest is not
# listed. Hashes cover the Linux and macOS wheels for x86_64 and arm64.
cat >"$work/zizmor.txt" <<EOF
zizmor==${ZIZMOR_VERSION} \\
  --hash=sha256:49eb92a95347e7da58c3123e4d5b297dbb6fe8ecc328e9db68df14c08e25e151 \\
  --hash=sha256:0927b0f2f86d67a98444ae7fe2529963e29ffc3acff73e588f479f33361c926c \\
  --hash=sha256:f4458e4d845075a2238aee01874d1fbab4e4ba3983d844415dcb4f7bcd61ee08 \\
  --hash=sha256:eaaeb5c4c4947fe4a29d69e90f45cd31bd68a7cb99f3171e4d32199761cb8aba
EOF
venv="$BIN_DIR/.zizmor-venv"
rm -rf "$venv"
python3 -m venv "$venv"
"$venv/bin/pip" install --quiet --disable-pip-version-check \
  --only-binary :all: --require-hashes -r "$work/zizmor.txt"
ln -sf "$venv/bin/zizmor" "$BIN_DIR/zizmor"

"$BIN_DIR/actionlint" -version | head -n 1
"$BIN_DIR/zizmor" --version
