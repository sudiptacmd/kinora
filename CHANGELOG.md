# Changelog

All notable changes to Kinora are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0-beta] - Unreleased

First public beta.

### Added
- Media player built on FFmpeg 9.1 (LGPL shared libraries) with a wgpu video renderer, cpal audio output,
  audio-clock A/V sync. The sandboxed decoder uses software decoding; hardware decoding (D3D11VA,
  VideoToolbox, VAAPI) is available with the sandbox turned off.
- Playlist and folder playback, `.m3u` playlists, per-file resume, recent files with poster thumbnails,
  seek-bar thumbnail previews, chapters, frame step in both directions, A-B loop and screenshots.
- Network URL playback (`Ctrl+U`) with a protocol whitelist.
- Playback speed 0.25x to 4x with pitch preservation (WSOLA), audio delay and subtitle delay.
- Audio, subtitle and video track selection.
- Subtitles: SRT, ASS/SSA, WebVTT and bitmap formats; sidecar discovery and language-based auto-selection;
  optional online search through the OpenSubtitles and SubDL APIs.
- Photo viewer: JPEG, PNG/APNG, GIF, WebP, AVIF, JPEG XL, BMP, TIFF, ICO and more with pure-Rust decoders,
  EXIF preview-first opening, neighbour prefetch, zoom to cursor, rotation, slideshow, EXIF panel,
  clipboard copy and delete to trash.
- Themes (Midnight, Daylight, Ember, OLED) and layouts (Cinema, Classic, Mini); always-on-top
  toggle; Manrope typeface and the Kinora Line icon set.
- Sandboxed decoder worker (`kinora --decoderd`): Landlock and seccomp on Linux, native sandboxes on Windows
  and macOS.
- Watch Together engine (peer-to-peer, end-to-end encrypted range streaming with host-authoritative sync).
- Installers for every major desktop: Windows x64 and ARM64 (MSI, zip), one universal macOS dmg (Apple Silicon and
  Intel), Linux x86_64 and aarch64 (AppImage, tar.gz, .deb, .rpm); releases carry SHA256SUMS and build-provenance
  attestations.
- Windows executable now embeds the application icon and version information.
- Mini layout is a frameless, freely resizable window with the full controls and its own minimize / maximize /
  close buttons; Ctrl/Cmd+L cycles Cinema, Classic and Mini from any layout.
- Settings, Appearance: custom accent colour (eight presets or any `#RRGGBB`; the hover, focus ring, seek-bar fill and
  text-on-accent colours are derived, and the accent is adjusted for readable contrast on each theme) and a font
  choice: Manrope (default), Inter, or the system font. Both apply live, app wide.
- Customizable keyboard shortcuts: Settings, Keyboard shortcuts lists every action by category with a search box,
  records new keys, detects conflicts, and resets one or all to the defaults. Only changes are stored in `config.toml`;
  tooltips show the current key.
- Website with an OS-aware download button: https://sudiptacmd.github.io/kinora/

### Changed
- Lower memory on Linux: the home screen uses about 60 MB instead of 82 MB (system allocator on Linux).
- UI polish: vertically centred text in buttons and menu rows, opaque menus, outlined theme previews, a Shortcuts
  section in Settings, friendlier error messages, readable subtitle codec names.

### Fixed
- Recent-media thumbnails no longer show a blank white title card.

[Unreleased]: https://github.com/sudiptacmd/kinora/compare/v0.1.0-beta...HEAD
[0.1.0-beta]: https://github.com/sudiptacmd/kinora/releases/tag/v0.1.0-beta
