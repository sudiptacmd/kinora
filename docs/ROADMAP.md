# Kinora — Release roadmap (v1.0)

Owner-approved scope: PRD M0 → M2 (M3 items are post-1.0 unless cheap). Orchestrated by Claude; code by
Sonnet subagents (or Codex when its quota is available). Each wave = parallel workstreams on disjoint files,
then an integration step in `apps/kinora`. Every wave ends green: `cargo test --workspace`, `cargo clippy
--workspace --all-targets -- -D warnings`, release build, smoke-run on generated media.

## Wave 1 — crates in parallel (no shared files)
| WS | Area | Deliverable |
|---|---|---|
| 1A | `apps/kinora` UI | Round-3 restyle deviations (HANDOFF §2a): Cinema overlay scrims, seek bar, Open-file centring, real poster thumbnails, verify Classic / Mini PiP / Together screens vs comps |
| 1B | new `crates/kinora-subtitle` | SRT/ASS/SSA/WebVTT parsers, cue timeline, ASS style model, OpenSubtitles + SubDL providers (`SubtitleProvider` trait), moviehash, release-name parser, ranking, fuzz targets |
| 1C | `crates/kinora-media` | Track list + selection, embedded subtitle decode (text + PGS/VobSub bitmaps), chapters, thumbnail extractor, frame-step back, screenshot export, network URLs (HTTP/HLS/DASH/RTSP), custom AVIO from `Read+Seek` (for Together) |
| 1D | `crates/kinora-audio` | Pitch-preserving time stretch (WSOLA) for 0.25–4×, audio delay, track switch flush |

## Wave 2 — app integration (serial, one agent)
Subtitle rendering + menus, track menus, speed menu, audio/subtitle delay, playlist/queue + folder playback,
resume per file, recent files with posters, seek thumbnails, chapters on seek bar, A-B loop, screenshots,
URL open dialog, online subtitle search UI (opt-in, privacy rules from PRD).

## Wave 3 — performance pass
Startup < 150 ms to window (lazy wgpu/FFmpeg/fonts), RAM (GPU-resident frames, frame pools, smaller queues,
zero-copy HW where available), 0 % CPU when paused, idle RAM < 60 MB. Benchmarks recorded in HANDOFF.

## Wave 4 — Photos polish + Watch Together UI
Photo viewer UX (filmstrip, slideshow, zoom-to-cursor, rotate, EXIF panel, copy, delete-to-trash).
Together host/guest panel, approve joins, chat/reactions, quality indicator, RemoteFile → AVIO.

## Wave 5 — hardening + release
Decoder sandbox process (`kinora-decoderd`), fuzzing in CI, GitHub Actions (Win/macOS/Linux build+test,
cargo-deny, cargo-audit), packaging (Windows MSI/zip, macOS .app/dmg, Linux AppImage/tarball), README,
CHANGELOG, v1.0.0 tag.
