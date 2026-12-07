![Kinora feature poster with screenshots of playback, Watch Together, subtitles, the photo viewer and appearance settings](docs/poster/kinora-poster.png)

Kinora is a free, open-source media player and photo viewer for Windows, macOS, Linux and Android.

[![CI](https://img.shields.io/github/actions/workflow/status/sudiptacmd/kinora/ci.yml?branch=main&label=CI)][ci]
[![Latest release including pre-releases](https://img.shields.io/github/v/release/sudiptacmd/kinora?include_prereleases&sort=date)][releases]
[![License MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-blue)][license]
[![Website](https://img.shields.io/badge/website-Kinora-efb35f)][website]

## Download

Use the [download page][download] for installation and verification instructions, or go
straight to [GitHub Releases][releases]. From v0.5, **Linux is stable; Windows and macOS are beta**.

- **Windows (x64 and ARM64)** — MSI installer or portable ZIP.
- **macOS (Intel and Apple silicon)** — one universal DMG.
- **Linux (x86_64 and aarch64)** — AppImage, `.deb`, `.rpm` or `.tar.gz`.
- **Android (beta, arm64, Android 8+)** — a signed APK to sideload from GitHub Releases. There is no
  Play Store listing and no automatic updates. See [Android](#android).

## Features

- **Playback** — Play video and audio in a wide range of formats with FFmpeg. Use playlists,
  resume per file, jump to chapters, step through frames, set an A–B loop, and save screenshots.
  Local playback uses hardware decoding where available (D3D11VA, VideoToolbox, VAAPI), with software fallback.
- **Sandboxed decoder** — A separate worker decodes network and Watch Together streams. Set
  `KINORA_SANDBOX_LOCAL=1` to use it for local playback as well.
- **Watch Together** — Invite friends to watch a local video in sync over encrypted
  peer-to-peer connections, with in-room text chat.
- **Watch Together in v0.2 (beta)**
  - Voice chat and floating webcam tiles for 2–8 people, with push-to-talk and per-person volume
    and camera visibility.
  - Guests can choose their own movie quality. The host can cap quality, lock the room, disable
    guest mics or cameras, and remove guests.
  - Choose a microphone and speaker app-wide. Incoming camera streams are decoded in the sandbox.
- **Subtitles** — Play embedded or sidecar subtitles, including styled ASS/SSA. Search
  OpenSubtitles or SubDL online using your own API key.
- **Photo viewer** — Browse a folder, zoom, rotate, start a slideshow and inspect EXIF metadata.
- **Appearance and controls** — Choose a theme, custom accent colour and interface font.
  Edit keyboard shortcuts and switch between Cinema, Classic and Mini layouts.

| Watch Together | Photo viewer |
| --- | --- |
| ![Synced playback with the room and chat open](website/assets/img/shots/together-800.webp) | ![Photo viewer showing a still and a filmstrip](website/assets/img/shots/photo-800.webp) |
| **Subtitles** | **Appearance** |
| ![Kinora playing a subtitled video with the subtitle menu open](website/assets/img/shots/subtitles-800.webp) | ![Appearance settings for themes, layouts, accent colours and fonts](website/assets/img/shots/appearance-800.webp) |

## Android

The Android app (beta) is native Kotlin and Jetpack Compose over the same Rust core as the desktop app,
connected through the `kinora-android` JNI crate. It lives in [`android/`](android/).

- Plays video and audio with swipe gestures for brightness, volume and seeking, double-tap to skip,
  2x long-press, pinch zoom, subtitles, resume and A–B loop.
- Includes a pinch-zoom photo viewer.
- Joins and hosts Watch Together rooms, with chat and voice. Webcams arrive in v0.5.1-beta.
- Needs Android 8 (API 26) or newer on an arm64 device. Install the `kinora-<version>-android-arm64.apk`
  from [GitHub Releases][releases] and allow installs from your browser or file manager.
- Not yet verified on real hardware: hosting media to a guest, a real microphone and MediaCodec hardware
  decoding. Frames currently use the CPU path. HTTPS URLs and bitmap (PGS) subtitles are not supported yet.

See [docs/ANDROID.md](docs/ANDROID.md) for the plan and status. To build it yourself, run
`cd android && ./gradlew assembleRelease` after building the native libraries described there.

## Build from source

Install stable Rust, FFmpeg 9.x shared development libraries and libclang.

```sh
git clone https://github.com/sudiptacmd/kinora.git
cd kinora
cargo build --release -p kinora
cargo run --release -p kinora -- path/to/video.mkv
```

See the [platform build guide](docs/BUILDING.md) for system dependencies.

## Privacy

Kinora has no telemetry, accounts or update pings. Settings and playback history stay on
your device. Kinora connects to the network when you use Watch Together, search for
subtitles or open a network URL.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for contribution guidelines and
[CHANGELOG.md](CHANGELOG.md) for release history.

## Security

Report vulnerabilities using [SECURITY.md](SECURITY.md). See [the architecture guide](docs/ARCHITECTURE.md)
for details on playback, decoder isolation and Watch Together.

## License

Kinora uses the [Mozilla Public License 2.0][license] and links to FFmpeg as LGPL shared
libraries. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for dependency notices.

Screenshot media comes from the *Sintel* and *Big Buck Bunny* trailers, © Blender Foundation,
under [CC BY 3.0][cc-by]. See [screenshot credits][credits] for the sources.

[ci]: https://github.com/sudiptacmd/kinora/actions/workflows/ci.yml
[releases]: https://github.com/sudiptacmd/kinora/releases
[license]: LICENSE
[website]: https://sudiptacmd.github.io/kinora/
[download]: https://sudiptacmd.github.io/kinora/download/
[cc-by]: https://creativecommons.org/licenses/by/3.0/
[credits]: website/features/index.html#credits
