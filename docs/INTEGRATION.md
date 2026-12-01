# Integration brief — Kinora M0 (for the integration engineer agent)

Repo: this Cargo workspace (see docs/PRD.md, docs/ARCHITECTURE.md). Crates are written by separate agents and have
never been linked together because the windows-gnu toolchain here lacks `as.exe`/gcc. Visual Studio 2022 Build Tools
(MSVC) are being installed; LLVM is installed at `C:\Program Files\LLVM` (libclang for bindgen). FFmpeg 9.1 LGPL shared
build is at `third_party/ffmpeg` (`.cargo/config.toml` sets FFMPEG_DIR / LIBCLANG_PATH).

## Step 0 — toolchain
- Check whether MSVC is installed: `C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC` exists.
- If yes: add `rust-toolchain.toml` at repo root pinning `channel = "stable"`, `targets = ["x86_64-pc-windows-msvc"]`
  and use `cargo +stable-x86_64-pc-windows-msvc` (or set the toolchain file `channel = "stable-x86_64-pc-windows-msvc"`).
- If not yet: do Steps 1–2 with `cargo check` only (type-checking works on gnu), and say so in your report.
  Do NOT install toolchains yourself, and do not try to work around the gnu linker.

## Step 1 — make the whole workspace build
`cargo build --workspace` then `cargo build -p kinora-media --features ffmpeg` (FFmpeg code has never been compiled;
expect API fixes against ffmpeg-next 9.1). Fix compile errors in any crate, keeping each crate's design. Ensure FFmpeg DLLs
from `third_party/ffmpeg/bin` are copied next to the built exe (a small build.rs in apps/kinora or a documented step).

## Step 2 — wire the real engine
apps/kinora talks to `trait Engine` (`apps/kinora/src/engine.rs`); only `StubEngine` exists. Implement `RealEngine`:
- `kinora_media::Pipeline` (open via `open_source`, AudioTarget from the audio device) → video frames + audio chunks.
- `kinora_audio::AudioOutput::open(params, clock)`; a feeder thread pushes `AudioChunk`s into `AudioProducer`
  (handle `WouldBlock` by retrying with short sleeps; resample/remap via `kinora_audio::Resampler`/`remap_channels` if the
  pipeline's AudioTarget differs from the device).
- `MasterClock` is advanced by audio; engine calls `clock.start()/pause()`; if no audio stream, clock free-runs.
- `poll_frame`: keep newest frame with pts <= clock.now(), drop late frames, use `Pipeline::recv_video_timeout(0)`/serials.
- Commands: play/pause/seek(exact)/volume/mute/rate(=SharedAudioParams)/stop; seek calls `Pipeline::seek` + `AudioOutput::flush`.
- Events → `kinora_core::Event` (Opened, StateChanged, Position, EndOfStream, Error).
- Build `kinora` with `ffmpeg` feature enabled by default (feature passthrough `kinora/ffmpeg` → `kinora-media/ffmpeg`);
  fall back to `synthetic://test` when ffmpeg feature is off.
- Open `.jpg/.png/...` files: route photos to `View::Photo` using `kinora_image::decode` + `PhotoCache` with
  `prefetch_neighbours` and a minimal photo view (fit image, ←/→ navigation). Keep it simple; polish comes later.

## Step 3 — verify
- `cargo test --workspace` (all crates). Fix genuine bugs; loosen only clearly-estimated numeric thresholds and note them.
- `cargo clippy --workspace --all-targets` clean.
- Generate test media with `third_party/ffmpeg/bin/ffmpeg.exe` into `target/testmedia/` (e.g. 10 s 1080p H.264+AAC testsrc,
  a 4K HEVC 10-bit clip, an MKV with 2 audio tracks + SRT, a VP9 webm). Run the app on each briefly
  (`cargo run --release -p kinora -- <file>` in background, kill after ~5 s) and confirm no panics in logs.
- Measure: release binary size, cold start to first window (log timestamps), RAM after 5 s of playback (tasklist).
- Run `cargo test --release -p kinora-image --test timing -- --ignored --nocapture` and report timings.

## Rules
- Do not modify docs/design/ (another agent owns it). Do not run git write commands. No AI attribution anywhere.
- Report at the end: what was fixed per crate, test results (counts), measurements, remaining issues.
