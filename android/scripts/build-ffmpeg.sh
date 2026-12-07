#!/usr/bin/env bash
# Build an LGPL-only FFmpeg n9.1 (+ static libvpx for the VP8 webcam encoder) for Android.
# Usage: android/scripts/build-ffmpeg.sh <arm64-v8a|x86_64>
# Needs ANDROID_NDK_HOME. Output: third_party/ffmpeg-android/<abi>/{include,lib}
# Same flags/sources as the macOS release job (no --enable-gpl / --enable-nonfree), plus MediaCodec + JNI.
set -euo pipefail
ABI="${1:?abi: arm64-v8a or x86_64}"
API=26
NDK="${ANDROID_NDK_HOME:?set ANDROID_NDK_HOME}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64"
case "$ABI" in
  arm64-v8a) TRIPLE=aarch64-linux-android; FF_ARCH=aarch64; VPX_TARGET=arm64-android-gcc; EXTRA=""
              # Runtime detection: a static build would use dotprod/i8mm/SVE on every phone and crash
              # (SIGILL) on ARMv8.0 CPUs such as the Exynos 9810.
              VPX_EXTRA="--enable-runtime-cpu-detect";;
  x86_64)    TRIPLE=x86_64-linux-android;  FF_ARCH=x86_64;  VPX_TARGET=x86_64-android-gcc; EXTRA="--disable-x86asm"
              # Emulator/dev builds only: no nasm needed.
              VPX_EXTRA="--disable-runtime-cpu-detect --disable-mmx --disable-sse --disable-sse2 --disable-sse3 --disable-ssse3 --disable-sse4_1 --disable-avx --disable-avx2 --disable-avx512";;
  *) echo "unknown abi $ABI" >&2; exit 2;;
esac
WORK="$ROOT/third_party/android-build"
OUT="$ROOT/third_party/ffmpeg-android/$ABI"
mkdir -p "$WORK" "$OUT"
cd "$WORK"
[ -f ffmpeg-src.tar.gz ] || curl -fsSL -o ffmpeg-src.tar.gz https://github.com/FFmpeg/FFmpeg/archive/refs/tags/n9.1.tar.gz
[ -f libvpx-src.tar.gz ] || curl -fsSL -o libvpx-src.tar.gz https://github.com/webmproject/libvpx/archive/refs/tags/v1.15.0.tar.gz
rm -rf "vpx-$ABI" "ff-$ABI"; mkdir "vpx-$ABI" "ff-$ABI"
tar -xzf libvpx-src.tar.gz --strip-components=1 -C "vpx-$ABI"
tar -xzf ffmpeg-src.tar.gz --strip-components=1 -C "ff-$ABI"
export PATH="$TC/bin:$PATH"
export CC="$TC/bin/${TRIPLE}${API}-clang" CXX="$TC/bin/${TRIPLE}${API}-clang++"
export AR="$TC/bin/llvm-ar" LD="$CC" AS="$CC" NM="$TC/bin/llvm-nm" STRIP="$TC/bin/llvm-strip" RANLIB="$TC/bin/llvm-ranlib"
(cd "vpx-$ABI" && ./configure --prefix="$WORK/vpx-out-$ABI" --target="$VPX_TARGET" --enable-pic \
  --enable-vp8 --enable-vp9 --disable-examples --disable-tools --disable-docs --disable-unit-tests \
  --disable-shared --enable-static --enable-realtime-only $VPX_EXTRA \
  && make -j"$(nproc)" && make install)
cp "vpx-$ABI/LICENSE" "$OUT/LIBVPX-LICENSE.txt"
cd "ff-$ABI"
PKG_CONFIG_PATH="$WORK/vpx-out-$ABI/lib/pkgconfig" PKG_CONFIG_LIBDIR="$WORK/vpx-out-$ABI/lib/pkgconfig" ./configure \
  --prefix="$OUT" --enable-cross-compile --target-os=android --arch="$FF_ARCH" \
  --cc="$CC" --cxx="$CXX" --ar="$AR" --nm="$NM" --ranlib="$RANLIB" --strip="$STRIP" \
  --pkg-config=pkg-config --pkg-config-flags=--static \
  --enable-shared --disable-static --disable-programs --disable-doc --disable-debug --disable-autodetect \
  --disable-avdevice --enable-pic --enable-jni --enable-mediacodec --enable-zlib --enable-libvpx \
  --extra-cflags="-O2 -fPIC" --extra-ldflags="-Wl,-z,max-page-size=16384 -Wl,--build-id=none" $EXTRA
grep -q "define CONFIG_LIBVPX_VP8_ENCODER 1" config_components.h
grep -q "define CONFIG_H264_MEDIACODEC_DECODER 1" config_components.h
make -j"$(nproc)"
make install
cp COPYING.LGPLv2.1 "$OUT/"
# Shipped as assets/licenses/FFMPEG-BUILD-INFO.txt in the APK and attached to the release (LGPL source offer).
{ echo "FFmpeg n9.1 built from upstream source by android/scripts/build-ffmpeg.sh ($ABI, NDK $(basename "$NDK"), API $API)"
  echo "configure: $(sed -n 's/^#define FFMPEG_CONFIGURATION "\(.*\)"$/\1/p' config.h | head -1)"
  echo "source: https://github.com/FFmpeg/FFmpeg/archive/refs/tags/n9.1.tar.gz (release asset ffmpeg-source-n9.1.tar.gz)"
  echo "libvpx 1.15.0 (BSD-3-Clause) built static from https://github.com/webmproject/libvpx/archive/refs/tags/v1.15.0.tar.gz"
} > "$OUT/FFMPEG-BUILD-INFO.txt"
"$STRIP" --strip-unneeded "$OUT"/lib/*.so
echo "built $ABI -> $OUT"
