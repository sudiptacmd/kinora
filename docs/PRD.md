# Kinora — Product Requirements (v1)

> Working name: **Kinora** (after the 1890s motion-picture viewer). Repo folder: `open-player`.
> License: **MPL-2.0**. Status: M0 in progress.

## 1. Vision
The media player VLC would be if it were started today: memory-safe, instant, beautiful out of the box,
and social — watch your own files with anyone, anywhere, without them downloading anything.

## 2. Target users
- **Everyday viewers** who want "it just plays everything" with a modern look (VLC/PotPlayer users).
- **Enthusiasts** who care about picture quality, HDR, upscaling, frame-accurate control (mpv/MPC users).
- **Long-distance friends & couples** who want to watch a downloaded movie together.

## 3. Principles (in priority order)
1. **Secure by construction** — memory-safe core; untrusted media parsed in a sandboxed process.
2. **Instant** — cold start < 150 ms to window, < 300 ms to first frame (local 1080p H.264), seeks < 100 ms.
3. **Light** — idle RAM < 60 MB, installer < 25 MB (excluding FFmpeg libs < 40 MB total), 0% CPU when paused.
4. **Beautiful by default** — modern UI, built-in themes and layouts, no configuration required.
5. **Plays everything** — VLC-level format coverage via FFmpeg.

## 4. Scope by milestone

### M0 — "It plays" (current)
- Open file (dialog, drag-and-drop, CLI arg), play/pause, seek bar, volume, mute, fullscreen.
- Video via wgpu, audio via cpal, A/V sync against audio clock.
- Hardware-agnostic software decode via FFmpeg; HW decode where trivially available.
- Theme engine with 4 built-in themes + 2 layouts (see `docs/design/`).
- Click-to-pause, double-click fullscreen, keyboard shortcuts (space, ←/→, ↑/↓, F, M, `,`/`.` frame step).

### M1 — "Daily driver" (VLC core parity)
- Subtitles: SRT, ASS/SSA (styled), WebVTT, PGS/VobSub; external file auto-load; delay adjust.
- Audio/subtitle/video track selection; audio delay; playback speed 0.25–4× with pitch correction.
- Playlist/queue, folder playback, resume position per file, recent files.
- Seek-bar thumbnail previews; chapters; **frame step back**; A-B loop; screenshots.
- Network streams: HTTP(S)/HLS/DASH URLs, RTSP.
- Hardware decode: D3D11VA (Win), VideoToolbox (macOS), VAAPI/VDPAU (Linux) with zero-copy where possible.
- Equalizer, **dialogue boost**, **night mode** (loudness normalization/DRC).

- **Online subtitle search** (pluggable `SubtitleProvider` trait):
  - Built-in providers: **OpenSubtitles** (official REST API, default; optional user login for higher quota)
    and **SubDL** (official API, key-based). No scraping-based or piracy-branded sources ship in core.
  - Privacy: nothing is sent until the user clicks "Find subtitles"; match by file hash (OpenSubtitles moviehash)
    + parsed title/season/episode, not raw paths. Downloaded subtitles saved next to the video (or app cache if
    read-only) and reused offline. Respect API rate-limit headers; show remaining quota.
  - Results ranked by hash match, release-name similarity, language preference, rating; one-click auto-pick.
  - Fallback: offline AI subtitles (M3). Community providers later via WASM plugins (M3), user-installed only.

### M1.5 — Photos (fast viewer)
- Formats: JPEG, PNG, APNG, GIF (animated), WebP (animated), AVIF, JPEG XL, BMP, TIFF, ICO, QOI, HEIC/HEIF;
  camera RAW (DNG/CR3/NEF/ARW) as embedded-preview first, full RAW later.
- **Speed targets:** first pixels < 50 ms for a 24 MP JPEG (show embedded EXIF thumbnail / progressive scan
  immediately, then full image); next/previous photo < 16 ms (prefetched); zoom/pan at display refresh rate.
- How: pure-Rust decoders (zune-jpeg, zune-png, image-rs, jxl-oxide, rav1d for AVIF) — memory-safe; decode at
  display resolution when the codec allows (JPEG DCT downscale), full-res tiles on zoom; folder-aware prefetch of
  ±2 neighbours on a background pool; LRU decoded-image cache sized by RAM; GPU texture upload (mipmaps for zoom-out).
- Viewer UX: fit/fill/1:1, wheel zoom to cursor, drag pan, rotate (EXIF orientation honoured), filmstrip,
  slideshow, EXIF info panel, set as wallpaper, copy, delete-to-trash (with confirm), photos + videos mixed in one folder view.
- HEIC/HEIF needs libheif (C): runs inside the decoder sandbox like FFmpeg.

### M2 — "Watch Together" + hardening
- Watch Together (see §5).
- Decoder sandbox process (see ARCHITECTURE §4).
- Fuzzing harnesses in CI; signed releases for Win/macOS/Linux.

### M3 — Differentiators
- Offline AI subtitles + translation (Whisper-class model, opt-in download).
- Smart intro/credits skip (audio fingerprinting across episodes in a folder).
- GPU upscaling shaders, HDR → SDR tone mapping, HDR passthrough.
- WASM plugin system (sandboxed, capability-based).
- Casting (Chromecast / DLNA).
- Browser guest for Watch Together; adaptive transcode fallback.

### Later
- Android / iOS apps. DVD/Blu-ray menus, capture devices, conversion wizard.

## 5. Watch Together (M2) — requirements
- Host opens a file → "Watch together" → gets a share code/link (iroh ticket). Guest pastes/clicks it.
- Guest **never downloads the whole file**: guest player requests byte ranges on demand over an
  end-to-end encrypted QUIC connection (iroh), with readahead buffering. No re-encoding on host.
- If guest already has an identical file (size + partial hash), switch to **sync-only** mode.
- Sync: host-authoritative clock; NTP-style offset estimation; drift < 50 ms corrected by ±3% rate nudges,
  > 1 s by seek. Play/pause/seek/rate/subtitle-track mirrored. Optional "anyone can control".
- Host must approve each join. Served data restricted to the one shared file; nothing cached to guest disk by default.
- Text chat + emoji reactions overlay. Connection quality indicator (direct vs relay, buffer health).
- Bandwidth guard: warn when host upload < media bitrate × 1.2.

## 6. Success metrics
- Cold start, first frame, seek latency, idle RAM/CPU (benchmarked in CI on reference files).
- Crash-free sessions > 99.5%; zero memory-safety CVEs in Kinora-owned code.
- Watch Together: time-to-first-frame for guest < 3 s on 50 Mbps links; sync error p95 < 80 ms.

## 7. Non-goals (v1)
Media library/server features (use Jellyfin/Plex), video editing, public P2P sharing.
