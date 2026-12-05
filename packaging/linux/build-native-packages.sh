#!/usr/bin/env bash
# Build Kinora's native Linux packages (.deb and .rpm) with nfpm from the tree that
# build-appimage.sh stages for the tar.gz (so the release binary is built only once per architecture).
#
#   packaging/linux/build-appimage.sh && packaging/linux/build-native-packages.sh
#
# Layout: everything lives in /opt/kinora (bin/kinora, lib/ = bundled FFmpeg, found through the binary's
# $ORIGIN/../lib RPATH), with /usr/bin/kinora -> /opt/kinora/bin/kinora and the desktop file, icons,
# AppStream metainfo and licenses in /usr/share. FFmpeg is bundled, so there is no ffmpeg dependency.
#
# Environment: VERSION, OUT_DIR (default target/dist), NFPM (path to nfpm; fetched and verified by
# get-nfpm.sh when unset).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"
target="${CARGO_TARGET_DIR:-$root/target}"
version="${VERSION:-$(cargo metadata --no-deps --format-version 1 | python3 -c \
  'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="kinora"))')}"
arch="$(uname -m)"
case "$arch" in
  x86_64)  nfpm_arch=amd64 ;;
  aarch64) nfpm_arch=arm64 ;;
  *) echo "unsupported architecture $arch" >&2; exit 1 ;;
esac
out="${OUT_DIR:-$target/dist}"
name="Kinora-$version-linux-$arch"
stage="$target/appimage-work/$name"
[ -x "$stage/bin/kinora" ] || { echo "missing $stage (run build-appimage.sh first)" >&2; exit 1; }
nfpm="${NFPM:-$("$root/packaging/linux/get-nfpm.sh")}"
work="$target/native-work"
rm -rf "$work"; mkdir -p "$work/opt/kinora" "$out"

# ---- package root ----------------------------------------------------------------------------
cp -a "$stage/bin" "$stage/lib" "$work/opt/kinora/"
# share/ holds the desktop file, icons, metainfo and share/doc/kinora (licences) -> /usr/share.
cp -a "$stage/share" "$work/usr-share"
[ -f "$work/usr-share/doc/kinora/LICENSE" ] || { echo "licence documents missing from $stage/share/doc/kinora" >&2; exit 1; }

# ---- dependencies ------------------------------------------------------------------------------
mapfile -t elfs < <(find "$work/opt/kinora" -type f \( -name kinora -o -name '*.so*' \))
bundled="$(cd "$work/opt/kinora/lib" && ls)"
# Shared libraries the binary and the bundled libraries link against that we do not ship ourselves.
needed="$(for f in "${elfs[@]}"; do readelf -d "$f" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'; done \
  | sort -u | grep -vxF -f <(echo "$bundled") || true)"
glibc="$(for f in "${elfs[@]}"; do objdump -T "$f" 2>/dev/null | grep -o 'GLIBC_[0-9][0-9.]*' || true; done \
  | sed 's/GLIBC_//' | sort -uV | tail -1)"
glibc="${glibc:-2.17}"
echo "unbundled NEEDED: $(echo $needed)  | glibc >= $glibc"

# Libraries the windowing/graphics stack loads with dlopen (not visible as NEEDED).
dlopened="libvulkan.so.1 libxkbcommon.so.0 libxkbcommon-x11.so.0 libwayland-client.so.0 libwayland-cursor.so.0 libwayland-egl.so.1 libX11.so.6 libX11-xcb.so.1 libXcursor.so.1 libXi.so.6 libXrandr.so.2 libxcb.so.1"
# RPM: depend on sonames, which both Fedora and openSUSE resolve to the right package.
rpm_deps=""
for so in $(echo "$needed $dlopened" | tr ' ' '\n' | sort -u); do
  rpm_deps="$rpm_deps    - \"$so()(64bit)\"
"
done
rpm_deps="$rpm_deps    - \"libc.so.6(GLIBC_$glibc)(64bit)\"
"
# DEB: package names (Debian/Ubuntu, including the t64 library transition).
deb_extra=""
if grep -q '^libstdc++' <<<"$needed"; then deb_extra="    - libstdc++6
"; fi

cat > "$work/nfpm.yaml" <<YAML
name: kinora
arch: $nfpm_arch
platform: linux
version: "$version"
version_schema: semver
release: "1"
section: video
priority: optional
maintainer: "Kinora contributors <sudiptacmd@users.noreply.github.com>"
description: |
  Fast, light and secure media player and photo viewer.
  Kinora plays practically any audio and video format through bundled FFmpeg
  libraries (LGPL), opens photos instantly and isolates network playback
  and Watch Together streams in decoder workers.
vendor: Kinora contributors
homepage: https://github.com/sudiptacmd/kinora
license: MPL-2.0 AND LGPL-3.0-or-later
deb:
  compression: xz
rpm:
  compression: xz
contents:
  - src: $work/opt/kinora
    dst: /opt/kinora
    type: tree
  - src: /opt/kinora/bin/kinora
    dst: /usr/bin/kinora
    type: symlink
  - src: $work/usr-share
    dst: /usr/share
    type: tree
scripts:
  postinstall: $root/packaging/linux/native-post.sh
  postremove: $root/packaging/linux/native-post.sh
overrides:
  deb:
    depends:
    - "libc6 (>= $glibc)"
    - libgcc-s1
$deb_extra    - "libasound2t64 | libasound2"
    - libvulkan1
    - libxkbcommon0
    - libxkbcommon-x11-0
    - libwayland-client0
    - libwayland-cursor0
    - libwayland-egl1
    - libx11-6
    - libx11-xcb1
    - libxcb1
    - libxcursor1
    - libxi6
    - libxrandr2
    recommends:
    - "mesa-vulkan-drivers | vulkan-icd"
  rpm:
    depends:
$rpm_deps    recommends:
    - mesa-vulkan-drivers
YAML

"$nfpm" package --config "$work/nfpm.yaml" --packager deb --target "$out/$name.deb"
"$nfpm" package --config "$work/nfpm.yaml" --packager rpm --target "$out/$name.rpm"
ls -l "$out/$name.deb" "$out/$name.rpm"
