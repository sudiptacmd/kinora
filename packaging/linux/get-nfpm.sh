#!/usr/bin/env bash
# Download a pinned nfpm (Apache-2.0, https://nfpm.goreleaser.com) from its official GitHub release,
# verify the SHA-256 and print the path of the binary.
#
#   nfpm="$(packaging/linux/get-nfpm.sh)"
#
# TOOLS_DIR defaults to target/appimage-tools. Bump the version and both checksums together
# (checksums.txt on the release page).
set -euo pipefail
version=2.49.0
case "$(uname -m)" in
  x86_64)        asset=Linux_x86_64; sha=2afaa5ffb5e3493402e31e7c67a5a1fb42133e3f66fc315ca0051934125561c7 ;;
  aarch64|arm64) asset=Linux_arm64;  sha=d4eee71839e92c68cbd3b101640bad32d2856fc551acae0635be9118e48c9d9c ;;
  *) echo "unsupported architecture $(uname -m)" >&2; exit 1 ;;
esac
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
tools="${TOOLS_DIR:-${CARGO_TARGET_DIR:-$root/target}/appimage-tools}"
bin="$tools/nfpm-$version"
if [ ! -x "$bin" ]; then
  mkdir -p "$tools"; tmp="$(mktemp -d)"
  curl -fsSL -o "$tmp/nfpm.tar.gz" "https://github.com/goreleaser/nfpm/releases/download/v$version/nfpm_${version}_$asset.tar.gz"
  echo "$sha  $tmp/nfpm.tar.gz" | sha256sum -c - >&2
  tar -xzf "$tmp/nfpm.tar.gz" -C "$tmp" nfpm
  install -m755 "$tmp/nfpm" "$bin"; rm -rf "$tmp"
fi
echo "$bin"
