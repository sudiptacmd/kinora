# Brief — performance pass (Wave 3)

Read CLAUDE.md, docs/PRD.md §3 (targets), docs/ARCHITECTURE.md §2–4, docs/HANDOFF.md, then profile the app
(apps/kinora, crates/kinora-media incl. remote/ decoder worker, kinora-render, kinora-audio, kinora-image).

## Targets (Linux release build, measure before and after, report a table)
1. Cold start < 150 ms to first window paint (log timestamps from process start; add a `KINORA_TRACE_STARTUP=1`
   that logs phase timings). Defer everything not needed for the first frame of the home screen: FFmpeg init,
   audio device enumeration, font/icon rasterisation beyond what is shown, recents/poster scans, config migration,
   subtitle provider setup, iroh/tokio (must stay lazy).
2. Open-to-first-frame for local 1080p H.264 < 300 ms **through the sandboxed decoder** (`kinora --decoderd`).
   It currently costs ~105 ms extra (62.9 ms in-process vs 168.3 ms sandboxed). Fix: pre-spawn one warm idle
   worker shortly after the first window paint (and immediately re-arm after each use) so open only sends the
   file descriptor/path; overlap probing with audio-device open; avoid redundant probes (thumbnail/poster
   extractors must not delay playback — low priority, start after first frame). Keep all sandbox guarantees.
3. RAM: idle on home screen < 60 MB RSS; 1080p H.264 playback RSS as low as possible (was 371 MiB on Windows),
   4K HEVC 10-bit well under 1 GiB (was 1.27 GiB). Look for: oversized frame queues (count frames in flight end to
   end: decoder → shm ring → app queue → GPU), per-frame allocations (use pools), CPU copies of NV12/P010 that can
   go straight to wgpu textures, duplicate image caches (posters, thumbnails, photo cache sizing), iced image
   handles kept alive, mimalloc settings. Measure RSS via /proc/<pid>/status after 5 s.
4. 0 % CPU when paused and on idle home screen (no timers/subscriptions ticking; verify with `top`/`pidstat` over
   10 s). Audio callback must be silent-cheap when paused.
5. Photos: `decode fit 1920x1080` of a 24 MP JPEG takes ~480 ms — far from the PRD (next/prev < 16 ms prefetched,
   first pixels < 50 ms). Implement DCT-domain downscaled decode (e.g. via `jpeg-decoder`'s `scale` support or
   zune-jpeg options if available; pure Rust only) so fit decode is ≤ 80 ms, and verify prefetch makes next/prev
   instant. Report `cargo test --release -p kinora-image --test timing -- --ignored --nocapture` before/after.
6. Binary size: report release size; trim obvious bloat (unused features, e.g. iced/wgpu backends not needed per
   OS), keep functionality.

## Rules
- Other work is landing on main in parallel (Watch Together UI in app.rs/ui). Keep app.rs edits surgical.
- Build env: `export RUSTUP_TOOLCHAIN=stable-x86_64-unknown-linux-gnu PATH=$HOME/.cargo/bin:$PATH LIBCLANG_PATH=/usr/lib CARGO_BUILD_JOBS=4`.
  Generate media with the ffmpeg CLI into target/testmedia (1080p H.264+AAC, 4K HEVC 10-bit). There is a Wayland
  display for running the app.
- Must pass: `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --no-fail-fast`.
- Commit on the current branch `perf` with plain messages. NEVER add AI attribution. Do not push. Do not delete or
  rewrite `.cargo/config.toml` (Windows needs it). Do not edit docs/HANDOFF.md; put measurements in docs/PERF.md
  under a "Results" section.
- If git refuses to commit because the worktree's git metadata is read-only, write a bundle to
  target/perf.bundle (`git bundle create target/perf.bundle perf`) after committing in a clone, and say so.
