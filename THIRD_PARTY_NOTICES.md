# Third-party notices

Kinora itself is licensed under the [Mozilla Public License 2.0](LICENSE). It includes or links
to the following third-party software.

## FFmpeg (LGPL-2.1-or-later)

Kinora decodes media with the [FFmpeg](https://ffmpeg.org) libraries (libavcodec, libavformat,
libavutil, libavfilter, libavdevice, libswscale, libswresample). Release packages ship them as
**shared libraries** (`.dll` / `.so` / `.dylib`) next to the executable, built **without**
`--enable-gpl` or `--enable-nonfree`, so you may replace them with a compatible build of your own.

* Windows and Linux packages use the unmodified `lgpl-shared` builds from
  [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds) (FFmpeg 9.1).
* macOS packages bundle dylibs built by the release workflow directly from the upstream FFmpeg
  `n9.1` source tarball, configured LGPL-only (no GPL or non-free components, no external codec
  libraries); the exact version and configure flags are recorded in `FFMPEG-BUILD-INFO.txt`.
* **Source offer:** the exact FFmpeg source used for each release is attached to that GitHub release
  as `ffmpeg-source-<commit>.tar.gz`. See also `FFMPEG-SOURCE-OFFER.txt` in every package. Upstream:
  <https://github.com/FFmpeg/FFmpeg>. The full LGPL text is shipped as `FFMPEG-LICENSE.txt`.
* FFmpeg is a trademark of Fabrice Bellard. Kinora is not endorsed by the FFmpeg project.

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

## Online services

Online subtitle search uses the official [OpenSubtitles](https://www.opensubtitles.com) and
[SubDL](https://subdl.com) APIs with keys supplied by the user. Kinora is not affiliated with either service.
