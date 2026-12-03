#!/usr/bin/env bash
# Build Kinora's Linux packages: an AppImage and a plain tar.gz.
#
#   packaging/linux/build-appimage.sh            # uses FFMPEG_DIR if set, else system FFmpeg
#
# Environment:
#   FFMPEG_DIR   BtbN "linux64-lgpl-shared" tree (lib/, include/, LICENSE.txt). If unset, the
#                system FFmpeg shared libraries found via ldd are bundled (local testing only;
#                distro FFmpeg is often GPL-enabled, so never publish such a build).
#   FFMPEG_BUILD_INFO  file with `ffmpeg -version` output to ship as FFMPEG-BUILD-INFO.txt.
#   VERSION      defaults to the workspace version.
#   OUT_DIR      defaults to target/dist.
#   TOOLS_DIR    where appimagetool is cached; defaults to target/appimage-tools.
#   APPIMAGETOOL path to an existing appimagetool; skips the download.
#   SKIP_BUILD=1 reuse an existing target/release/kinora.
#
# Needs: rsvg-convert, python3, cargo; curl (only to fetch appimagetool).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"
target="${CARGO_TARGET_DIR:-$root/target}"
version="${VERSION:-$(cargo metadata --no-deps --format-version 1 | python3 -c \
  'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="kinora"))')}"
arch="$(uname -m)"
out="${OUT_DIR:-$target/dist}"
tools="${TOOLS_DIR:-$target/appimage-tools}"
id="io.github.sudiptacmd.Kinora"
work="$target/appimage-work"
appdir="$work/Kinora.AppDir"
name="Kinora-$version-linux-$arch"

# The binary gets an RPATH of $ORIGIN/../lib so it finds the bundled FFmpeg without LD_LIBRARY_PATH.
# (DT_RPATH, not RUNPATH, because it must also apply to FFmpeg's own dependencies. An inherited
# LD_LIBRARY_PATH must be avoided: the seccomp-sandboxed decoder worker is killed on an `access`
# syscall when it is set.) Only the final crate is relinked, so dependency builds are reused.
if [ -z "${SKIP_BUILD:-}" ]; then
  cargo rustc --release --locked -p kinora --bin kinora -- \
    -C link-arg=-Wl,--disable-new-dtags -C 'link-arg=-Wl,-rpath,$ORIGIN/../lib'
fi
bin="$target/release/kinora"
[ -x "$bin" ] || { echo "missing $bin" >&2; exit 1; }
readelf -d "$bin" | grep -q 'RPATH.*\$ORIGIN/../lib' || { echo "$bin lacks the \$ORIGIN/../lib RPATH (build without SKIP_BUILD)" >&2; exit 1; }

rm -rf "$work"; mkdir -p "$appdir/usr/bin" "$appdir/usr/lib" "$appdir/usr/share/doc/kinora" "$out"

# ---- application files -------------------------------------------------------------------
install -m755 "$bin" "$appdir/usr/bin/kinora"
install -Dm644 packaging/linux/kinora.desktop "$appdir/usr/share/applications/$id.desktop"
install -Dm644 "packaging/linux/$id.metainfo.xml" "$appdir/usr/share/metainfo/$id.metainfo.xml"
for s in 16 24 32 48 64 128 256 512; do
  mkdir -p "$appdir/usr/share/icons/hicolor/${s}x${s}/apps"
done
packaging/common/make-icons.sh "$work/icons" 16 24 32 48 64 128 256 512
for s in 16 24 32 48 64 128 256 512; do
  install -m644 "$work/icons/$s.png" "$appdir/usr/share/icons/hicolor/${s}x${s}/apps/$id.png"
done
mkdir -p "$appdir/usr/share/icons/hicolor/scalable/apps"
install -m644 packaging/common/app-icon.svg "$appdir/usr/share/icons/hicolor/scalable/apps/$id.svg"
# AppImage top-level entries (required by appimagetool).
cp "$appdir/usr/share/applications/$id.desktop" "$appdir/$id.desktop"
cp "$work/icons/256.png" "$appdir/$id.png"
ln -s "$id.png" "$appdir/.DirIcon"

# ---- FFmpeg shared libraries -------------------------------------------------------------
# The sandboxed decoder re-executes this same binary, so one library set serves both.
if [ -n "${FFMPEG_DIR:-}" ]; then
  echo "Bundling FFmpeg from $FFMPEG_DIR"
  cp -a "$FFMPEG_DIR"/lib/lib{avcodec,avdevice,avfilter,avformat,avutil,swresample,swscale,postproc}.so* \
    "$appdir/usr/lib/" 2>/dev/null || true
  ff_license="$FFMPEG_DIR/LICENSE.txt"
else
  echo "FFMPEG_DIR unset: bundling system FFmpeg libraries (local testing only)"
  skip='/(ld-linux|libc|libm|libdl|librt|libpthread|libresolv|libutil|libstdc\+\+|libgcc_s|linux-vdso|libGL|libEGL|libGLX|libOpenGL|libvulkan|libX|libxcb|libxkb|libwayland|libasound|libdrm|libgbm|libva|libvdpau|libpulse|libpipewire|libudev|libffi)[^/]*$'
  mapfile -t libs < <(ldd "$bin" | awk '/=> \//{print $3}' | grep -E '/lib(av|sw|postproc)[a-z]*\.so')
  seen=" "
  while [ ${#libs[@]} -gt 0 ]; do
    l="${libs[0]}"; libs=("${libs[@]:1}")
    case "$seen" in *" $l "*) continue;; esac
    seen="$seen$l "
    cp -L "$l" "$appdir/usr/lib/$(basename "$l")"
    while read -r dep; do
      grep -Eq "$skip" <<<"$dep" || libs+=("$dep")
    done < <(ldd "$l" | awk '/=> \//{print $3}')
  done
  ff_license=""
fi
ls "$appdir"/usr/lib/libavcodec.so* >/dev/null 2>&1 || { echo "no libavcodec bundled" >&2; exit 1; }
strip --strip-unneeded "$appdir"/usr/lib/*.so* 2>/dev/null || true

# ---- license documents -------------------------------------------------------------------
docs="$appdir/usr/share/doc/kinora"
cp LICENSE THIRD_PARTY_NOTICES.md "$docs/"
cp apps/kinora/assets/fonts/OFL.txt "$docs/OFL-Manrope.txt"
cp apps/kinora/assets/fonts/OFL-Inter.txt "$docs/OFL-Inter.txt"
[ -n "$ff_license" ] && [ -f "$ff_license" ] && cp "$ff_license" "$docs/FFMPEG-LICENSE.txt"
cp packaging/common/FFMPEG-SOURCE-OFFER.txt "$docs/"
if [ -n "${FFMPEG_BUILD_INFO:-}" ] && [ -f "$FFMPEG_BUILD_INFO" ]; then
  cp "$FFMPEG_BUILD_INFO" "$docs/FFMPEG-BUILD-INFO.txt"
elif [ -n "${FFMPEG_DIR:-}" ] && [ -x "$FFMPEG_DIR/bin/ffmpeg" ]; then
  "$FFMPEG_DIR/bin/ffmpeg" -version > "$docs/FFMPEG-BUILD-INFO.txt" 2>&1 || true
fi
python3 -I packaging/common/gen-rust-notices.py "$docs/THIRD_PARTY_RUST_CRATES.txt" --target "${arch}-unknown-linux-gnu"

# ---- launcher ----------------------------------------------------------------------------
cat > "$appdir/AppRun" <<'RUN'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
export XDG_DATA_DIRS="$HERE/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
exec "$HERE/usr/bin/kinora" "$@"
RUN
chmod +x "$appdir/AppRun"

# ---- tar.gz ------------------------------------------------------------------------------
tarroot="$work/$name"
mkdir -p "$tarroot/bin" "$tarroot/lib" "$tarroot/share"
cp "$appdir/usr/bin/kinora" "$tarroot/bin/"
cp -a "$appdir"/usr/lib/. "$tarroot/lib/"
cp -a "$appdir/usr/share/." "$tarroot/share/"
cp -a "$docs/." "$tarroot/"
cat > "$tarroot/kinora" <<'RUN'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/bin/kinora" "$@"
RUN
chmod +x "$tarroot/kinora"
tar -C "$work" -czf "$out/$name.tar.gz" "$name"

# ---- AppImage ----------------------------------------------------------------------------
tool="${APPIMAGETOOL:-$tools/appimagetool-$arch.AppImage}"
if [ ! -x "$tool" ]; then
  mkdir -p "$tools"
  curl -fsSL -o "$tool" \
    "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-$arch.AppImage"
  chmod +x "$tool"
fi
# Extract-and-run keeps this working on machines (CI containers) without FUSE.
# The metainfo is validated here with appstreamcli, so appimagetool's own check is skipped.
if command -v appstreamcli >/dev/null; then
  appstreamcli validate --no-net "$appdir/usr/share/metainfo/$id.metainfo.xml"
fi
ARCH="$arch" APPIMAGE_EXTRACT_AND_RUN=1 "$tool" --no-appstream "$appdir" "$out/$name.AppImage"
chmod +x "$out/$name.AppImage"
ls -l "$out"
