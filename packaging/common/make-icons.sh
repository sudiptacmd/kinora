#!/usr/bin/env bash
# Render the Kinora app icon (packaging/common/app-icon.svg) to PNGs.
# Usage: make-icons.sh <out-dir> [size ...]   (default sizes: 16 24 32 48 64 128 256 512)
# Needs rsvg-convert (librsvg).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
out="${1:?usage: make-icons.sh <out-dir> [size ...]}"; shift || true
sizes=("$@"); [ ${#sizes[@]} -gt 0 ] || sizes=(16 24 32 48 64 128 256 512)
mkdir -p "$out"
for s in "${sizes[@]}"; do
  rsvg-convert -w "$s" -h "$s" "$here/app-icon.svg" -o "$out/${s}.png"
done
