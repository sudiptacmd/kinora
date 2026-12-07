# Third-party notices

Kinora itself is licensed under the [Mozilla Public License 2.0](LICENSE). It includes or links
to the following third-party software.

## FFmpeg (LGPL-3.0-or-later on Windows and Linux, LGPL-2.1-or-later on macOS)

Kinora decodes media with the [FFmpeg](https://ffmpeg.org) libraries (libavcodec, libavformat,
libavutil, libavfilter, libavdevice, libswscale, libswresample). Release packages ship them as
**shared libraries** (`.dll` / `.so` / `.dylib`) next to the executable, built **without**
`--enable-gpl` or `--enable-nonfree`, so you may replace them with a compatible build of your own.

* Windows (x64, ARM64) and Linux (x86_64, aarch64; AppImage, tar.gz, .deb and .rpm) packages use the
  unmodified `lgpl-shared` builds from [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds)
  (FFmpeg 9.1), one build per platform and architecture. Those builds are configured with
  `--enable-version3` (and without `--enable-gpl` / `--enable-nonfree`), so the FFmpeg libraries in them are
  licensed under the **LGPL version 3 or later**. The licence text shipped as `FFMPEG-LICENSE.txt` is the one
  that comes with the build.
* macOS packages (one universal dmg containing arm64 and x86_64 code) bundle dylibs built by the release
  workflow directly from the upstream FFmpeg `n9.1` source tarball, once per architecture on a native runner,
  configured LGPL-only without `--enable-version3` (no GPL or non-free components, no external codec
  libraries), so they are licensed under the **LGPL version 2.1 or later**. The exact version and configure
  flags are recorded in `FFMPEG-BUILD-INFO-aarch64.txt` and `FFMPEG-BUILD-INFO-x86_64.txt` inside the app.
* Each release carries one `FFMPEG-BUILD-INFO-<os>-<arch>.txt` per build, and the `ffmpeg-source-*.tar.gz`
  archive(s) of the FFmpeg commit(s) used (identical sources are attached once).
* **Source offer:** the exact FFmpeg source used for each release is attached to that GitHub release
  as `ffmpeg-source-<commit>.tar.gz` (for macOS `ffmpeg-source-n9.1.tar.gz`). See also `FFMPEG-SOURCE-OFFER.txt` in every package. Upstream:
  <https://github.com/FFmpeg/FFmpeg>. The full LGPL text is shipped as `FFMPEG-LICENSE.txt`.
* FFmpeg is a trademark of Fabrice Bellard. Kinora is not endorsed by the FFmpeg project.

## libvpx (BSD-3-Clause, with patent grant)

Watch Together webcam video is encoded as VP8, and the software fallback for lower movie quality tiers as
VP9, with [libvpx](https://chromium.googlesource.com/webm/libvpx) through FFmpeg. The Windows and Linux FFmpeg builds (BtbN) already include it; the macOS FFmpeg built by the
release workflow links libvpx 1.15.0 statically (built from source in CI, licence shipped as
`LIBVPX-LICENSE.txt` next to the FFmpeg libraries).

## nokhwa (Apache-2.0)

Camera capture uses [nokhwa](https://github.com/l1npengtul/nokhwa) 0.10 (`nokhwa-core`, `nokhwa-bindings-linux`,
`nokhwa-bindings-macos`, `nokhwa-bindings-windows`; Apache-2.0) with its transitive crates `v4l` and
`v4l2-sys-mit` (MIT) and the platform bindings. Its `decoding` feature (mozjpeg) is disabled; MJPEG frames are
decoded with zune-jpeg.

## Manrope font (SIL OFL 1.1)

The UI font Manrope is Copyright 2018 The Manrope Project Authors
(<https://github.com/googlefonts/manrope>), licensed under the SIL Open Font License 1.1.
The license is in `apps/kinora/assets/fonts/OFL.txt` and shipped as `OFL-Manrope.txt`.

## Inter font (SIL OFL 1.1)

The optional UI font Inter (Latin, Greek and Cyrillic subset of the Medium, SemiBold and Bold weights) is
Copyright (c) 2016 The Inter Project Authors (<https://github.com/rsms/inter>), licensed under the SIL Open
Font License 1.1. The license is in `apps/kinora/assets/fonts/OFL-Inter.txt` and shipped as `OFL-Inter.txt`.

## Rust crates

Kinora is built from Rust crates published on crates.io, all under licenses accepted by
[`deny.toml`](deny.toml) (MPL-2.0, MIT, Apache-2.0, BSD, ISC, Zlib, Unicode, CC0, and similar permissive
licenses). The complete list with versions and full license texts is generated for every release
with `packaging/common/gen-rust-notices.py` (a small script over `cargo metadata`; chosen over
`cargo about` to avoid an extra tool) and shipped as `THIRD_PARTY_RUST_CRATES.txt` inside each package.

Regenerate it locally with:

```sh
python3 packaging/common/gen-rust-notices.py THIRD_PARTY_RUST_CRATES.txt
```

License compliance of the dependency graph is enforced in CI with `cargo deny check`.

### Voice chat (Watch Together v2)

* [`ropus`](https://crates.io/crates/ropus) 0.12 (BSD-3-Clause): pure-Rust port of the Xiph Opus codec
  (Copyright Xiph.Org, Skype Limited, Octasic, Jean-Marc Valin, Timothy B. Terriberry, CSIRO, Gregory Maxwell,
  Mark Borgerding and others). Voice encode/decode.
* [`sonora`](https://crates.io/crates/sonora) 0.3 (BSD-3-Clause): pure-Rust port of the WebRTC audio
  processing module (echo cancellation, noise suppression, automatic gain control; Copyright The WebRTC
  project authors). Microphone processing.
* [`earshot`](https://crates.io/crates/earshot) 2.0 (MIT OR Apache-2.0): voice activity detection
  (Copyright pyke.io). Speaking indicators and voice activation.

### Other crates added since v0.1.0-beta

Direct and transitive crates pulled in by Watch Together v2, with their licences (full texts are in
`THIRD_PARTY_RUST_CRATES.txt`):

* `sonora-aec3`, `sonora-agc2`, `sonora-common-audio`, `sonora-fft`, `sonora-ns`, `sonora-simd`
  (BSD-3-Clause): the components of `sonora`.
* `nokhwa`, `nokhwa-core`, `nokhwa-bindings-linux`, `nokhwa-bindings-macos`, `nokhwa-bindings-windows`
  (Apache-2.0); `v4l`, `v4l2-sys-mit` (MIT); macOS camera bindings `cocoa`, `cocoa-foundation`
  (MIT OR Apache-2.0), `core-media-sys`, `core-video-sys`, `objc_exception` (MIT).
* `flume` (Apache-2.0 OR MIT), `home` (MIT OR Apache-2.0), `lazycell` (MIT OR Apache-2.0),
  `peeking_take_while` (Apache-2.0 OR MIT), `prettyplease` (MIT OR Apache-2.0), `which` (MIT),
  `nanorand` (Zlib), `safe_arch` and `wide` (Zlib OR Apache-2.0 OR MIT).
* `kinora-voice` and `kinora-capture` are part of this repository (MPL-2.0).


## Online services

Online subtitle search uses the official [OpenSubtitles](https://www.opensubtitles.com) and
[SubDL](https://subdl.com) APIs with keys supplied by the user. Kinora is not affiliated with either service.

## Android build
The Android APK bundles FFmpeg 9.1 (LGPL-2.1-or-later, no `--enable-gpl` / `--enable-nonfree`, shared libraries) built
from the upstream `n9.1` source archive, which is attached to the GitHub release as `ffmpeg-source-n9.1.tar.gz`, with
the configure line in `FFMPEG-BUILD-INFO-android-arm64.txt` (also at `assets/licenses/` inside the APK; the build script
is `android/scripts/build-ffmpeg.sh`). libvpx 1.15.0 (BSD-3-Clause with patent grant) is linked statically into FFmpeg;
its source is attached as `libvpx-source-v1.15.0.tar.gz`. The FFmpeg libraries are separate `.so` files and can be
replaced by a rebuilt version.
