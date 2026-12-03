<p align="center">
  <img src="docs/design/assets/logo.png" alt="Kinora" width="96">
</p>

<h1 align="center">Kinora</h1>

<p align="center">
  A fast, light and secure open-source media player and photo viewer, written in Rust.<br>
  Windows, macOS and Linux.
</p>

Kinora plays practically anything through FFmpeg, opens photos instantly, looks good without any
configuration, and decodes untrusted media in a sandboxed helper process so a malicious file cannot
take over your machine.

<!-- Screenshots: replace with real captures before the release is announced. -->
| Cinema | Home |
|---|---|
| ![Cinema layout](docs/design/comps/cinema.png) | ![Home](docs/design/comps/home.png) |

| Classic | Mini (frameless, resizable) |
|---|---|
| ![Classic layout](docs/design/comps/classic.png) | ![Mini PiP](docs/design/comps/mini-pip.png) |

| Photos | Settings |
|---|---|
| ![Photo viewer](docs/design/comps/photo.png) | ![Settings](docs/design/comps/settings.png) |

> The images above are the approved design comps. They stand in for screenshots of the shipping app.

## Features

**Playback**
- Plays video and audio in nearly any format and codec (FFmpeg), with hardware decoding
  (D3D11VA on Windows, VideoToolbox on macOS, VAAPI on Linux) and a wgpu video renderer.
- Network streams: open a URL with `Ctrl+U` (HTTP(S) and other FFmpeg-supported protocols from a safe
  whitelist).
- Playlist and folder playback (including `.m3u`), per-file resume, and a recent-files home screen with posters.
- Seek bar with thumbnail previews and chapter marks; chapter jumps, frame step forward and backward,
  A-B loop, and screenshots.
- Playback speed from 0.25x to 4x with pitch preserved; audio and subtitle delay adjustment.
- Audio, subtitle and video track selection.

**Subtitles**
- SRT, ASS/SSA (styled), WebVTT and bitmap subtitles (PGS, VobSub); embedded or sidecar files, auto-selected by
  your preferred languages.
- Optional online search through the official OpenSubtitles and SubDL APIs, using keys you provide.

**Photos**
- Pure-Rust decoders for JPEG, PNG/APNG, GIF, WebP, AVIF, JPEG XL, BMP, TIFF, ICO and more; embedded EXIF
  preview first for near-instant opening, neighbours prefetched for instant next/previous.
- Zoom to cursor, pan, fit/fill/1:1, rotate (EXIF orientation honoured), slideshow, EXIF panel, copy to
  clipboard, delete to trash.

**Look and feel**
- Four built-in themes (Midnight, Daylight, Ember, OLED) and three layouts: Cinema, Classic and a frameless
  Mini layout (no OS title bar, freely resizable, hover controls with its own window buttons). Ctrl/Cmd+L cycles layouts.
- Always-on-top toggle in every layout.
- Appearance: pick your own accent colour (presets or any hex colour) and the UI font (Manrope, Inter or the
  system font); both change live.

**Watch Together**
- Start a room from the people icon, copy the invite and send it to a friend; they paste it (Home → Join a room)
  and stream only the parts they watch over an end-to-end encrypted peer-to-peer connection (iroh). If they already
  have the same file, only playback is synced.
- You approve every join. The host controls playback; guests stay in sync automatically (drift correction by small
  rate nudges, re-seek on large drift). Chat, emoji reactions and a connection-quality indicator.

## Install

Download the package for your system from the [Releases](https://github.com/sudiptacmd/kinora/releases) page.
Verify it with `SHA256SUMS` or `gh attestation verify <file> --repo sudiptacmd/kinora`.

| System | Package |
|---|---|
| Linux (x86_64) | `Kinora-<version>-linux-x86_64.AppImage` (`chmod +x`, then run), or the `.tar.gz` (run `./kinora`) |
| Windows (x64) | `Kinora-<version>-windows-x64.msi` installer (Start-menu shortcut, optional file associations) or the portable `.zip` |
| macOS (Apple Silicon) | `Kinora-<version>-macos-aarch64.dmg`; drag Kinora to Applications. The app is ad-hoc signed, not notarized: on first launch right-click it and choose **Open**. |

AppImages need FUSE 2 (`libfuse2`); without it run with `--appimage-extract-and-run`.

## Build from source

You need stable Rust, FFmpeg 9.x development libraries (LGPL shared build is recommended) and libclang.

```sh
cargo build --release -p kinora
cargo run --release -p kinora -- path/to/video.mkv
```

Platform setup (Windows MSVC and FFmpeg download, macOS Homebrew, Linux packages) is in
[docs/BUILDING.md](docs/BUILDING.md). Packaging scripts live in [`packaging/`](packaging/) and the
release process is described in [docs/RELEASING.md](docs/RELEASING.md).

## Keyboard shortcuts

Use `Cmd` instead of `Ctrl` on macOS. Every shortcut can be changed in Settings, Keyboard shortcuts: search the list,
click a key to record a new one (`Esc` cancels, `Backspace` clears), add several keys per action, and reset one or
all to the defaults below. Only your changes are saved, in the `[keybinds]` table of `config.toml`.

**Player**

| Key | Action |
|---|---|
| `Space` | Play / pause |
| `Left` / `Right` | Seek 5 s (60 s with `Shift`) |
| `Up` / `Down` | Volume |
| `M` | Mute |
| `F`, double-click | Full screen |
| `Esc` | Close open panel or leave full screen |
| `,` / `.` | Step one frame back / forward |
| `[` / `]`, `\` | Speed -0.1x / +0.1x, reset to 1x |
| `-` / `=` | Audio delay -50 ms / +50 ms |
| `Z` / `X` | Subtitle delay -100 ms / +100 ms |
| `V` / `B` | Cycle subtitle / audio tracks |
| `N` / `P`, `PgDn` / `PgUp` | Next / previous item in the playlist |
| `Ctrl+Left` / `Ctrl+Right`, `Shift+PgUp` / `Shift+PgDn` | Previous / next chapter |
| `L` | Set A-B loop start, then end, then clear |
| `S` | Save a screenshot to Pictures/Kinora |
| `Ctrl+U` | Open a network URL |
| `Ctrl+T` | Always on top |

**Photo viewer**

| Key | Action |
|---|---|
| `Left` / `Right`, `PgUp` / `PgDn`, `N` / `P` | Previous / next photo |
| `Home` / `End` | First / last photo |
| `+` / `-`, `0`, `1`, `Z` | Zoom in / out, fit, actual size, cycle zoom |
| `R`, `Shift+R` | Rotate clockwise / counter-clockwise |
| `Space` | Start / stop slideshow |
| `I` | EXIF information |
| `Ctrl+C` | Copy image |
| `Delete` | Move to trash (asks for confirmation) |

## Privacy

Kinora has no telemetry, no accounts and no update pings. **Nothing leaves your computer unless you ask it to:**

- **Subtitle search** is off until you click *Find subtitles*. It then sends a file hash and a parsed title
  (never the file path) to OpenSubtitles or SubDL, using the API keys you configured.
- **Watch Together** connects to your friend peer to peer, end-to-end encrypted. Discovery and relay
  servers help the two peers find each other but cannot read the stream. The host approves every guest, and
  only the one shared file is served.
- **Network URLs** you open are fetched, of course.

Settings, resume positions, posters and cached subtitles stay in your user config and cache directories.
API keys are stored in `config.toml` in plain text.

## Security

Media files are untrusted input. Kinora is written in memory-safe Rust (`unsafe` is confined to the FFmpeg
and GPU boundary crates) and runs demuxing and decoding in a **separate sandboxed worker process**
(the same executable started as `kinora --decoderd`):

- Linux: Landlock and seccomp. Windows and macOS use their native sandbox facilities (implemented; Linux is the
  most thoroughly verified).
- The player maps and validates every frame the worker produces and offers *Retry* if the worker dies.
- Set `KINORA_NO_SANDBOX=1` only for debugging.

Dependencies are audited in CI with `cargo deny` (advisories, licenses, sources). Report vulnerabilities as
described in [SECURITY.md](SECURITY.md). Design details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Release history is in [CHANGELOG.md](CHANGELOG.md).

## License

Kinora is licensed under the [Mozilla Public License 2.0](LICENSE). It uses FFmpeg under the LGPL as dynamically
linked shared libraries, the Manrope font under the SIL OFL, and many Rust crates; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
