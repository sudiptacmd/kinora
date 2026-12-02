#!/usr/bin/env bash
# Build Kinora.app and a .dmg on macOS.
#
#   packaging/macos/build-macos.sh
#
# Environment:
#   FFMPEG_DIR   prefix of an LGPL-only FFmpeg 9.1 shared build (lib/*.dylib). Required for releases
#                (see .github/workflows/release.yml, which builds it from source). If unset, dylibs are
#                taken from whatever pkg-config finds (local testing; Homebrew's ffmpeg is GPL!).
#   FFMPEG_BUILD_INFO  file with the FFmpeg version/configure line to ship as FFMPEG-BUILD-INFO.txt.
#   VERSION      defaults to the workspace version.
#   SIGN_IDENTITY codesign identity; defaults to "-" (ad-hoc). Notarization is a manual step, see
#                docs/RELEASING.md.
#   SKIP_BUILD=1 reuse target/release/kinora.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"
target="${CARGO_TARGET_DIR:-$root/target}"
version="${VERSION:-$(cargo metadata --no-deps --format-version 1 | python3 -c \
  'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="kinora"))')}"
arch="$(uname -m)"; [ "$arch" = arm64 ] && arch=aarch64
name="Kinora-$version-macos-$arch"
out="$target/dist"
work="$target/macos-work"
app="$work/Kinora.app"
frameworks="$app/Contents/Frameworks"

[ -n "${SKIP_BUILD:-}" ] || cargo build --release --locked -p kinora
rm -rf "$work"; mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$frameworks" "$out"

install -m755 "$target/release/kinora" "$app/Contents/MacOS/kinora"
sed "s/@VERSION@/${version%%-*}/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"
cp packaging/macos/Kinora.icns "$app/Contents/Resources/Kinora.icns"

# ---- bundle dylibs with rpath fixups -----------------------------------------------------
# Copies every non-system dylib that `file` links against into Contents/Frameworks, rewrites
# install names to @executable_path/../Frameworks/..., and recurses into the copies.
bundled=" "
bundle_deps() {
  local file="$1" dep base
  while read -r dep; do
    case "$dep" in
      /usr/lib/*|/System/*|@executable_path/*|"") continue ;;
    esac
    base="$(basename "$dep")"
    if [ ! -f "$frameworks/$base" ]; then
      src="$dep"
      case "$dep" in @rpath/*|@loader_path/*) src="$(find "${FFMPEG_DIR:-/opt/homebrew}" -name "$base" -print -quit)" ;; esac
      [ -f "$src" ] || { echo "cannot resolve $dep" >&2; exit 1; }
      cp -L "$src" "$frameworks/$base"; chmod u+w "$frameworks/$base"
      install_name_tool -id "@executable_path/../Frameworks/$base" "$frameworks/$base"
      bundle_deps "$frameworks/$base"
    fi
    install_name_tool -change "$dep" "@executable_path/../Frameworks/$base" "$file"
  done < <(otool -L "$file" | tail -n +2 | awk '{print $1}')
}
bundle_deps "$app/Contents/MacOS/kinora"
ls "$frameworks"/libavcodec*.dylib >/dev/null

# ---- documents ----------------------------------------------------------------------------
docs="$app/Contents/Resources/licenses"; mkdir -p "$docs"
cp LICENSE THIRD_PARTY_NOTICES.md packaging/common/FFMPEG-SOURCE-OFFER.txt "$docs/"
cp apps/kinora/assets/fonts/OFL.txt "$docs/OFL-Manrope.txt"
cp apps/kinora/assets/fonts/OFL-Inter.txt "$docs/OFL-Inter.txt"
[ -f "${FFMPEG_DIR:-/nonexistent}/LICENSE.md" ] && cp "$FFMPEG_DIR/LICENSE.md" "$docs/FFMPEG-LICENSE.txt"
[ -f "${FFMPEG_DIR:-/nonexistent}/COPYING.LGPLv2.1" ] && cp "$FFMPEG_DIR/COPYING.LGPLv2.1" "$docs/FFMPEG-LICENSE.txt"
[ -f "${FFMPEG_BUILD_INFO:-/nonexistent}" ] && cp "$FFMPEG_BUILD_INFO" "$docs/FFMPEG-BUILD-INFO.txt"
python3 -I packaging/common/gen-rust-notices.py "$docs/THIRD_PARTY_RUST_CRATES.txt"

# ---- sign (ad-hoc by default) --------------------------------------------------------------
identity="${SIGN_IDENTITY:--}"
for lib in "$frameworks"/*.dylib; do codesign --force --sign "$identity" "$lib"; done
# Hardened runtime is only added for real identities (needed for notarization); with the ad-hoc
# identity it would make library validation reject the bundled dylibs.
runtime=(); [ "$identity" = "-" ] || runtime=(--options runtime --timestamp)
codesign --force --sign "$identity" ${runtime[@]+"${runtime[@]}"} "$app/Contents/MacOS/kinora"
codesign --force --sign "$identity" ${runtime[@]+"${runtime[@]}"} "$app"
codesign --verify --deep --strict "$app"

# ---- dmg ----------------------------------------------------------------------------------
stage="$work/dmg"; mkdir -p "$stage"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "$out/$name.dmg"
hdiutil create -volname "Kinora $version" -srcfolder "$stage" -ov -format UDZO "$out/$name.dmg"
ls -l "$out"
