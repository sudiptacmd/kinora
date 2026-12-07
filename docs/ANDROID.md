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
- Webcam (v0.6.1): Camera2 `YUV_420_888` capture (no extra dependency), front/rear flip, CAMERA permission asked when the
  user turns the camera on, stops in `onStop`. Frames go through JNI (direct buffers, rotated upright and packed in one
  pass) into the desktop `CameraEngineImpl` (VP8/libvpx, tiers, budget, keyframe gate, room policy). Receive decodes VP8 in
  process with FFmpeg (software; VP8 at <= 360p is cheap and the decoder is already in the APK) and draws draggable tiles
  (self view mirrored, tap to enlarge, eye button hides and unsubscribes a camera). Portrait frames are centre
  cover-cropped to the 16:9 tier like on the desktop. Receiver-chosen low-res tiers do not exist in the protocol: small
  tiles are scaled down in Rust instead. Status: builds (arm64, x86_64); real phone cameras and two-way video:
  unverified-hw unless the session log below says `emu`.
- Hardware decode (MediaCodec) and surface-direct rendering: unverified-hw, frames currently go through the CPU path
- HTTPS URLs: deferred

## Release notes for maintainers
- CI builds and attaches the APK: the `android` job in `.github/workflows/release.yml` runs on every release, build-only
  run and Cut release (details and the one-time secret setup in `docs/RELEASING.md`). The 0.5.0-beta APK was built and
  attached by hand; from the next release on, do not attach one manually.
- Local build: `cd android && ./gradlew assembleRelease` (needs `third_party/ffmpeg-android/arm64-v8a` from
  `android/scripts/build-ffmpeg.sh arm64-v8a`, plus cargo-ndk 4.1.2 and NDK 29.0.14206865).
- Signing: CI uses the repo secrets `ANDROID_KEYSTORE_B64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`,
  `ANDROID_KEY_PASSWORD`, mapped to the env vars below. Locally: `~/.kinora-signing/signing.properties` or env
  `KINORA_KEYSTORE`, `KINORA_KEYSTORE_PASSWORD`, `KINORA_KEY_ALIAS`, `KINORA_KEY_PASSWORD`. The keystore never lives in a
  git repo. Losing it means users cannot update in place; keep an offline backup.
- Version: `versionName` is the Cargo workspace version. `versionCode = (major*10000 + minor*100 + patch) * 100 + stage`,
  stage 99 for a final release, `80+n` for `rc.n`, `60+n` for `beta.n`, `40+n` for `alpha.n`, 20 for other tags
  (0.6.0 -> 60099, 0.6.1-rc.2 -> 60182, 1.0.0 -> 1000099). The shipped 0.5.0-beta had versionCode 500, so every later
  version updates it in place. Never lower a version, and never ship a pre-release after its final.
- Asset name: `Kinora-<version>-android-arm64.apk` (was `kinora-<version>-android-arm64.apk` for 0.5.0-beta; the website
  button matches `-android-arm64.apk` case-insensitively, so both work). Android has no auto-update; installs are sideloaded.
- LGPL: `assets/licenses/` in the APK holds `FFMPEG-LICENSE.txt`, `FFMPEG-SOURCE-OFFER.txt`, `FFMPEG-BUILD-INFO.txt`,
  `LIBVPX-LICENSE.txt`, `THIRD_PARTY_NOTICES.md`, `LICENSE`. The FFmpeg source is the same upstream `n9.1` archive the macOS
  job attaches (`ffmpeg-source-n9.1.tar.gz`; the release job fails if it is missing). If the Android FFmpeg ever moves
  to a different version or gets patches, attach its own source tarball from the `android` job.

## Shared-crate Android blockers
(filled in by milestone 1)

## Session notes
- 2026-12-07: toolchain installed (JDK 21 user-local `~/Android/jdk`, SDK `~/Android/Sdk`, NDK r29, cargo-ndk 4.1.2,
  Rust targets aarch64/x86_64-linux-android). Worktree `../kinora-android-wt`, branch `android`.
