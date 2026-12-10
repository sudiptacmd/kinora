# Changelog

All notable changes to Kinora are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.7.0] - 2026-12-10

### Added
- Watch Together guests keep fetching the movie ahead of the playhead until they have all of it, so a weak or
  patchy connection no longer stalls the movie once enough is downloaded. The fetched part shows on the seek bar.
  Fetched data is stored in a temporary file (not memory) and deleted when you leave. A low-disk guard falls back
  to a short window. Settings → Watch Together → Network → Fetch ahead can limit it to 5–60 minutes (default:
  unlimited). Needs a v0.7 host; with an older host guests behave as before.
- Hosts can change the relay, or switch between relay + direct and direct-only, while the room is running. Guests
  follow automatically.
- Custom relay address (Settings → Watch Together → Network → Relay → Custom) for a self-hosted iroh-relay, for
  example one on a BDIX-connected server so relayed traffic between Bangladeshi users stays in the country. Host and
  guests should all use the same relay.
- Guests reconnect on their own after a dropped connection (up to about 90 seconds), keeping their place, chat and
  fetched movie.
- Android: rotation lock button in the player.
- Android: fetched-ahead shading on the seek bar, the Fetch ahead setting and in-room network controls.

### Changed
- Redesigned Watch Together panel on desktop: room code card, clearer join prompts, people with their connection
  details, a cleaner chat.
- Background fetching never takes bandwidth from the part of the movie playing now, voice or cameras, and stays off
  on links too slow to spare it.

### Fixed
- Watch Together: you could not hear other people if they joined (or voice reconnected) while the movie was paused.
  Their voice stayed silent until someone pressed play.

## [0.6.1] - 2026-12-08

### Added
- Android: webcams in Watch Together. Turn your camera on, switch front/rear, and see everyone's camera in movable
  tiles over the movie (tap to enlarge, hide anyone with the eye button).

## [0.6.0] - 2026-12-07

### Added
- Watch Together room codes: hosts share a short code such as `ABCD-1234` instead of the long invite. Guests can type
  the code or paste the full invite, which still works as a fallback. Codes expire after 12 hours and the host still
  approves every join.
- Hosts can let guests control playback (play, pause, seek, skip). It is off by default, and the host sees who did what.
- The Watch Together panel shows whether each connection is direct or relayed, and through which region.
- Settings → Watch Together → Network: relay region, send cap (Auto, Off or a fixed rate), opening burst, read-ahead
  and QUIC buffer sizes, with Reset.
- Releases now include the signed Android APK (`Kinora-<version>-android-arm64.apk`).

### Changed
- Kinora picks the nearest relay for each room instead of iroh's default choice. Relayed sessions between nearby
  people (for example both in South Asia) no longer cross an ocean twice.
- On relayed connections the host paces the movie to each guest's measured speed, so voice and cameras no longer
  wait behind movie bursts.
- Larger default QUIC windows (4 MiB send, 1 MiB per stream) keep long-distance links from capping the movie rate.

## [0.5.0] - 2026-12-06

Linux is stable in this release. The Windows and macOS builds are beta.

### Added
- Android beta (arm64, sideloaded APK): native Kotlin/Compose app on the shared Rust core. Video and photo playback,
  subtitles, resume, and Watch Together (host/join, sync, chat, reactions, voice). Webcam tiles come in v0.5.1-beta.
- Watch Together shows upload and download speed, ping and packet loss (guests see their own link; hosts see the
  total and one line per guest).
- Always-visible volume slider; the mouse wheel changes volume over the video and the speaker button.

### Changed
- Weak-wifi guests keep camera and voice much longer: cameras pause only after 8 s of steady shortage, high relay
  latency lowers quality instead of pausing, camera probes are smoothed, and voice error correction follows recent loss.
- Inputs and chips have 3:1 outlines, text is at least 12 px, and controls have 32 px targets.

### Fixed
- Linux: playing a network URL whose host name is resolved through systemd (for example `localhost`) no longer
  kills the sandboxed decoder.

## [0.2.3] - 2026-12-05

### Changed
- Local playback uses hardware decoding where available and falls back to software. Set
  `KINORA_SANDBOX_LOCAL=1` to use the isolated software decoder for local files.
- Supported Linux graphics drivers can display VAAPI frames directly without copying video
  pixels through CPU memory.
- Video redraws follow frame delivery. Smaller frame queues and fewer PCM copies reduce steady-state
  resource use.

### Fixed
- Watch Together decoders stay running when the quality-switch setup thread finishes on Linux.

### Playback testing
- On Intel UHD 620, Kinora used 83% less CPU at 1080p H.264 and 93% less CPU at 4K 10-bit HEVC
  than the prior Kinora build. VLC used slightly less CPU, while Kinora used less RAM and GPU
  memory on both clips. [Measurements and test conditions](https://github.com/sudiptacmd/kinora/blob/v0.2.3/docs/PERF.md#kinora-023-local-playback)
- In the throttled Watch Together test, the guest switched to 360p and Auto stayed at that
  quality during the 34-second recovery window.

## [0.2.2] - 2026-12-05

### Fixed
- Linux shows the Kinora icon in GNOME Dash to Dock by matching the window to its desktop entry.
- Windows cameras can use a supported capture mode when their preferred format is unavailable.
- Watch Together keeps microphone echo cancellation active when switching input devices while live.

## [0.2.1] - 2026-12-05

### Changed
- Watch Together preloads more upcoming video in both Original and transcoded quality, so viewers can keep
  watching through brief connection dips while buffered video lasts.

## [0.2.0-beta] - 2026-12-03

Watch Together v2: talk and see each other while you watch.

### Added
- Voice chat in the room: microphone with echo cancellation, noise suppression and automatic gain, voice
  activation, open mic or push to talk, per-person volume, and deafen. Voice plays through the movie's audio
  device and callback, so the echo canceller hears the real mix.
- Floating webcam tiles (VP8) relayed by the host, decoded inside the decoder sandbox, with a mirrored self view.
- Real roster with mic, camera, speaking and connection state; host controls to lock the room, turn microphones
  or cameras off for guests, cap camera quality, cap movie quality and remove people.
- Per-viewer movie quality (Auto, Original, 1080p to 360p) with the host serving shared live tiers.
- Microphone, speaker and camera pickers with hot swap, fallback to the system default when a device is
  unplugged, and a "Test mic" loopback with a level meter.
- `KINORA_FAKE_MIC`, `KINORA_FAKE_CAMERA` for headless runs; `KINORA_FAKE_ROOM` (debug builds only) for UI work.

- Guests now actually switch quality while playing: the player opens the chosen tier in a second sandboxed
  decoder, keeps playing the old one until the new tier's first keyframe is ready, then takes over at the same
  movie time (video and audio), in both directions between Original and the tiers. Auto steps down quickly when
  the link collapses, a host seek restarts the tier at the new position, and a host encoder failure returns
  everyone to Original with a message. Lower tiers are lighter (360p 450 kbps video, Opus 96 kbps).
- Changing the speaker in Settings or the mic menu moves the movie's sound to that device immediately, and an
  unplugged output falls back to the system default.
- Slow connections: a guest on Auto measures the link before playing and starts on the quality that fits
  (first picture in about 2 s on a 1 Mbit/s link), steps straight down when the link collapses and back up to
  Original seamlessly when it recovers. Each guest's bandwidth goes to voice first, then the movie, then cameras,
  which step down to a lower resolution or pause (with a "Low bandwidth" tile) before the movie stalls.
- Microphone and camera start in the background, so an operating system permission prompt cannot freeze the
  window; denied access shows how to allow it on your system.

### Fixed
- Linux: Kinora no longer crashes when probing for VAAPI hardware video on systems without `libva-drm`; a
  hardware decoder or encoder that fails falls back to software.
- People in a room are named by their profile or "Guest 1", "Guest 2" and so on, never by a network id, in the
  roster, tiles, join requests and chat.
- Room settings toggles were clipped by the scrollbar; quick menus now draw above camera tiles.

## [0.1.0-beta] - 2026-12-03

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

[Unreleased]: https://github.com/sudiptacmd/kinora/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/sudiptacmd/kinora/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/sudiptacmd/kinora/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/sudiptacmd/kinora/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/sudiptacmd/kinora/compare/v0.2.3...v0.5.0
[0.2.3]: https://github.com/sudiptacmd/kinora/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/sudiptacmd/kinora/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/sudiptacmd/kinora/compare/v0.2.0-beta...v0.2.1
[0.2.0-beta]: https://github.com/sudiptacmd/kinora/compare/v0.1.0-beta...v0.2.0-beta
[0.1.0-beta]: https://github.com/sudiptacmd/kinora/releases/tag/v0.1.0-beta
