# Kinora for Android — plan and state

> Living document. Update it as milestones land. Release target: **v0.5.0-beta** (ships with desktop v0.5.0-beta).

## Decisions (owner-approved 2026-12-07)
- Scope: full parity with desktop, including Watch Together (voice, P2P; webcams follow in v0.5.1-beta). Delivered in slices; every slice
  keeps an installable APK working. Anything not verified on a real device is marked as such.
- UI: native Kotlin + Jetpack Compose + Material 3 (Kinora Midnight theme mapped to a Material colour scheme, Manrope).
  Rust core as a JNI library (`crates/kinora-android`, cdylib, `cfg(target_os = "android")` so the desktop workspace is unaffected).
- Playback: FFmpeg pipeline with MediaCodec hardware decode (Media3 is the documented fallback if the spike fails).
- Distribution: signed APK attached to the GitHub release. Release APK: arm64-v8a only. Dev/emulator builds also x86_64.
- Min SDK 26 (Android 8), target/compile SDK 35.
- Lives in this repo under `android/` (same repo as desktop so JNI and Rust crates change together).
- `unsafe` is allowed in `kinora-android` (JNI) in addition to media/render; each block has a `// SAFETY:` comment.
- No AI attribution in commits/PRs. No Codex; Sonnet/Haiku subagents only where useful.

## Quality bar
- Visuals: Kinora identity (gradient scrims over video, few borders, Kinora Line icons, Manrope), touch-first layouts
  (portrait + landscape), edge-to-edge, dark theme, predictive back, picture-in-picture.
- Conventions: MVVM (`ViewModel` + `StateFlow`), coroutines, Gradle version catalog, R8 minify + resource shrink,
  `MediaSession` + foreground media service (lock-screen/notification controls), audio focus, runtime permissions
  asked only when needed, TalkBack labels, 48 dp targets, Android lint clean. Rust: fmt + clippy `-D warnings`.
- Frugal budgets: HW decode straight to a Surface (no CPU copies), no wgpu on Android, 0% CPU paused, no wakelocks
  outside playback, minimal Compose deps, release APK target ~25 MB. Measured numbers go in `docs/PERF.md`.

## Mobile UI patterns (borrowed from MX Player / VLC / YouTube / Google Photos)
Swipe left/right half for brightness/volume, horizontal swipe to seek, double-tap to skip 10 s, long-press 2x,
pinch zoom/crop, lock button, thin seek bar growing on touch, bottom nav (Library · Together · Settings),
poster cards with resume progress, pinch-zoom photo viewer, Together as bottom sheet + draggable camera tiles.

## Milestones
1. Toolchain + shared-crate Android blocker inventory (`cargo ndk check`).
2. FFmpeg 9.1 for Android (LGPL shared, MediaCodec, 16 KB page alignment).
3. Spike: JNI + SurfaceView plays a video on the emulator.
4. Core bindings (engine, clock, audio via cpal/AAudio, subtitles, tracks, resume).
5. Compose app: home, player, photos, settings.
6. Watch Together (iroh, voice, camera via Camera2, tiles, chat).
7. Signing, CI, release workflow, website download button.
8. Emulator test pass, PERF numbers, docs, release.

## Parity checklist
Status: `todo` | `done` | `emu` (verified on emulator) | `unverified-hw` (needs a real device) | `deferred`.
- Video playback, seek, speed, tracks, chapters: emu (x86_64 debug and arm64 release under translation)
- Subtitles: text/ASS/SRT/WebVTT emu; PGS/bitmap, sidecar auto-detect, online search: deferred
- Resume, queue/folder, A-B loop, screenshot: emu
- Photo viewer: emu
- Watch Together as guest (stream or local file, sync within ms, chat, reactions): emu against a desktop host
- Guests control playback (host toggle in the room sheet; guest play/pause/seek/skip become requests, `together_act` ops 7 and 8,
  poll fields `anyoneControls`/`canControl`): written, unverified-hw (not built or run yet)
- Watch Together as host: UI and join-request path emu; media serving to a guest not verified, the emulator NAT and relay
  rate limit block it. Needs two real devices on one Wi-Fi: unverified-hw
- Voice receive + mic send: emu with a synthetic mic. Real microphone and echo cancellation: unverified-hw
- Webcam tiles: deferred to v0.5.1-beta (owner decision 2026-12-07)
- Hardware decode (MediaCodec) and surface-direct rendering: unverified-hw, frames currently go through the CPU path
- HTTPS URLs: deferred

## Release notes for maintainers
- The signed arm64 APK is built locally (`cd android && ./gradlew assembleRelease`) and attached to the release by hand;
  CI does not build it yet (needs the FFmpeg/libvpx Android build from `third_party/android-build`).
- Signing: `~/.kinora-signing/signing.properties` or env `KINORA_KEYSTORE`, `KINORA_KEYSTORE_PASSWORD`, `KINORA_KEY_ALIAS`,
  `KINORA_KEY_PASSWORD`. The keystore never lives in a git repo. Losing it means users cannot update in place.
- Asset name: `kinora-<version>-android-arm64.apk`. Android has no auto-update; installs are sideloaded.

## Shared-crate Android blockers
(filled in by milestone 1)

## Session notes
- 2026-12-07: toolchain installed (JDK 21 user-local `~/Android/jdk`, SDK `~/Android/Sdk`, NDK r29, cargo-ndk 4.1.2,
  Rust targets aarch64/x86_64-linux-android). Worktree `../kinora-android-wt`, branch `android`.
