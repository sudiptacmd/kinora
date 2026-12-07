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

## Results

| Measurement | Before | After | Target |
|---|---:|---:|---|
| Cold launch to Home paint | 493.7 ms | 484.5 ms | < 150 ms, missed |
| 1080p open to decoded frame | 146.5 ms | 134.4 ms | |
| 1080p open to visible frame | 274.6 ms | 264.4 ms | < 300 ms median, met |
| 4K open to visible frame | 509.4 ms | 378.9 ms | |
| Home RSS | 181.8 MiB app | 183.9 MiB app + 35.2 MiB spare = 219.1 MiB | < 60 MB, missed |
| 1080p playback RSS | 210.9 MiB app + 108.6 MiB decoder = 319.5 MiB | 215.6 MiB app + 78.5 MiB decoder + 35.1 MiB spare = 329.1 MiB | |
| 4K 10-bit playback RSS | 322.9 MiB app + 540.6 MiB decoder = 863.5 MiB | 298.6 MiB app + 328.8 MiB decoder + 35.0 MiB spare = 662.4 MiB | < 1 GiB, met |
| Home CPU, mean / peak | 0.0% / 0.0% | 0.0% / 0.0% | 0%, met |
| Paused 1080p CPU, mean / peak | 4.2% / 5.0% | 0.0% / 0.0% | 0%, met |
| 24 MP JPEG embedded preview ready | 0.130 ms | 0.131 ms | < 50 ms before display refresh, met |
| 24 MP JPEG metadata | 0.028 ms | 0.029 ms | |
| 24 MP JPEG fit 1920×1080 | 140.276 ms | 122.738 ms | ≤ 80 ms, missed |
| 24 MP JPEG full decode | 185.040 ms | 186.328 ms | |
| Prefetched next and previous photo cache handoff | < 0.001 ms each | < 0.001 ms each | < 16 ms before display refresh, met |
| Stripped Linux release binary | 26,032,168 bytes (24.83 MiB) | 24,020,968 bytes (22.91 MiB) | 7.7% smaller |

Startup and binary size use `b6001b2` as the baseline. The playback baseline also includes the
loader compatibility fix from `09ff6c0`. This system's loader calls `access()` inside the local
decoder, and the fix lets the loader handle a denied probe. Both desktop builds used the workspace
release profile on x86-64 Linux with an Intel Core i7-8665U, Rust 1.100.1, FFmpeg 9.1 and Mesa
lavapipe software Vulkan. Home startup used native Wayland with a fresh process and application
cache for each run. The OS page cache stayed in place. Playback used an 1100×650 window on Xvfb
so the harness could click a saved recent, detect the first coloured video pixels and pause by
keyboard. Both builds used the decoder sandbox and the same ALSA PulseAudio device with the player
muted. The test clips were 22 s FFmpeg fixtures with AAC, 1920×1080 H.264 at 30 fps and 3840×2160
10-bit HEVC at 24 fps.

RSS is `VmRSS` from `/proc/<pid>/status` at five seconds. App and worker values are shown separately
because summing RSS counts shared library pages twice. Totals were computed before rounding.
Idle and paused CPU use ten one-second
`top` samples from the app and its decoder children after the UI settled. Startup and 1080p
open times are medians of five runs. Four of the five updated 1080p opens painted within 300 ms,
and logs confirmed that all five used the spare decoder. JPEG timings use
`cargo test --release -p kinora-image --test timing -- --ignored --nocapture`. The baseline test
used the same neighbour-cache timing code as the updated test so both runs exercised the same
prefetch scenario. The measurements come from sequential reruns of the release timing binaries
after compilation settled. The fit output was 720×1080 after EXIF rotation.

JPEG fit decode follows two paths. When the fit target is at most 1/4 of the source in both
dimensions, `jpeg-decoder` decodes with a 1/4 or 1/8 IDCT and the result is resized to the exact
fit. Larger targets (such as 1920×1080 from 24 MP, which needs a 1/2 reduction) use zune-jpeg's
full decode plus SIMD resize: an interleaved A/B on the 24 MP fixture showed zune about 25%
faster than `jpeg-decoder`'s 1/2 scale, because both are bound by Huffman decoding and zune's
entropy stage is faster. The 24 MP fit row above is therefore unchanged and still misses the
80 ms target; it was not re-measured because the host was heavily loaded (load average above 14
on 8 cores) during the follow-up pass.

The sandboxed app path has one decoded frame in the packet queue and two in the output queue for
4K or three at 1080p. Counting a pending frame each in demux and the pipeline decoder, one early
frame and the latest frame gives seven app-side frames at 4K or eight at 1080p. A draw or poster
job can briefly retain an earlier mapping. FFmpeg uses up to four frame threads in the worker,
with additional codec-dependent reference and reorder surfaces. Linux's 16 logical IPC slots use
immutable, individually sealed mappings with storage allocated per publication. The renderer
uploads planes into one reusable texture set, accepts I010 directly from 10-bit software decoding,
and frees those textures when a redraw omits video. The first Home redraw after presentation
prepares the video shader and starts the spare decoder. On pause the app asks the audio device
to suspend once the callback has faded to silence. Backends that reject suspension keep the
silent callback.

The lockfile went from 835 to 765 package entries. Iced's generic image defaults pulled in EXR
and AVIF encoding, and its Linux theme detection pulled in a second desktop-bus stack. The app
supplies its own theme and image formats. PNG posters and opt-in AVIF decoding through dav1d
remain supported. The workspace dependency graphs were checked for Linux, Windows MSVC and
macOS. Linux keeps X11, Wayland, Vulkan and GLES. Windows keeps DX12 and its Vulkan and GLES
fallbacks. macOS keeps Metal. `jpeg-decoder` is the only added lockfile package. Windows and macOS
were checked at dependency resolution.

`cargo clippy --workspace --all-targets -- -D warnings` and
`cargo test --workspace --no-fail-fast` passed on Linux. The workspace suite reported 319 tests
passed and 7 ignored. The release playback check also verified seeking while paused and resuming
audio and video.

### Re-measured on the real GPU (Intel UHD 620, Mesa ANV Vulkan, Wayland) after preferring the native backend
| Measurement | Result | Target |
|---|---:|---|
| Cold launch to Home paint (warm shader cache, median of 2) | ~170 ms (was ~450 ms with backend probing incl. GL) | < 150 ms, close |
| Home RSS | 86 MB app + 39 MB warm spare decoder | < 60 MB, missed (app) |
| 720p H.264 playback RSS | 83 MB app + 67 MB decoder + 35 MB spare | |

The first launch after a rebuild/driver update pays a one-time shader-cache cost (~2.6 s). `prefer_native_backend()`
(kinora-render) sets `WGPU_BACKEND` to dx12/metal/vulkan unless the user set it, and leaves it unset on Linux when
no Vulkan ICD is installed so wgpu still falls back to OpenGL.

### Allocator (Linux, Intel Vulkan, Wayland; fat-LTO release, quiet machine, parent process only)
Home = 8 s after launch, median of 3. Playback = 20 s of 1080p H.264 8 Mb/s (testsrc2 + AAC), CPU
as a share of one core, RSS at the end.

| Variant | Home RSS | RssAnon | RssFile | 1080p playback parent / decoder CPU | Playback app RSS |
|---|---:|---:|---:|---:|---:|
| mimalloc (before) | 81.8 MB | 35.8 MB | 45.9 MB | 15% / 58% | 99 MB |
| mimalloc, `MIMALLOC_ARENA_EAGER_COMMIT=0` | 75.2 MB | 29.2 MB | 45.8 MB | not measured | |
| mimalloc + `mi_collect(true)` 2 s after first paint | 82.5 MB | 36.5 MB | 46.0 MB | not measured | |
| system allocator (after, Linux) | 60.2 MB | 14.9 MB | 45.3 MB | 14% / 53% | 69 MB |

mimalloc keeps roughly 20 MB of freed start-up heap (shader compilation, adapter probing) resident
and never purges it, and the option and `mi_collect` workarounds recover little. glibc returns it,
and playback CPU is the same or slightly lower, so Linux now uses the system allocator. Windows and
macOS keep mimalloc (not measured there). No `unsafe` was added. The remaining 15 MB of anonymous
memory is wgpu/iced/Vulkan driver state; app-owned assets (fonts, SVGs, logo, themes) total well
under 1 MB and the engine, audio and decoder state are already lazy. RssFile (45 MB: binary 9 MB,
Vulkan driver, FFmpeg and system libraries) is unchanged. The `kinora-image` timing tests run under
the system allocator already, so they are unaffected.

## Watch Together v2 integration (W6, finished in W6b)

Machine: Intel Core i7-8665U (4 cores, 8 threads), Linux, Wayland, Mesa Vulkan, FFmpeg 9.1, Rust 1.100.1.

### Binary size (stripped Linux release exe, fat LTO)

| Build | Bytes | MiB |
|---|---:|---:|
| v0.1.0-beta (built from the tag on this machine) | 34,354,288 | 32.76 |
| this branch (voice, camera, rt engines, transcode, tier switching) | 37,652,584 | 35.91 |
| delta | +3,298,296 | +3.15 (budget +2.5 MiB: over by 0.65 MiB) |

Not trimmed yet. The new code is ropus, sonora, nokhwa and the transcoder; where the bytes go was not
analysed.

### Host + 7 guests (release code, debug assertions on, no LTO)

`scripts/tv2-perf.sh`: eight real Kinora processes on one machine, fake mic (sine) and fake 360p15 camera
on every one, a 1080p H.264 movie (5.5 Mbit/s) on the host, 20 s sample after 25 s of warm-up, loopback
network. The scripted join is a debug aid, so this build keeps debug assertions; it is otherwise a release
build (opt-level 3, 16 codegen units), so absolute numbers are a little pessimistic.

| Process | CPU (share of one core) | RSS incl. decoder children |
|---|---:|---:|
| host (movie decode and render, 2 tier encodes for guests, 7 camera relays, voice) | 254% | 542 MiB |
| 7 guests (each: own window, render, decode of the host stream, camera decode and encode, voice) | 36% to 106%, mean 80% | 228 to 297 MiB, mean 277 MiB |
| total | 811% | about 2.5 GiB |

Every guest here is a full application with its own window and GPU renderer, which a real room does not
have on one machine, so the total over-states the per-person cost. Which tier each guest ended on was not
logged in this run (log level was warnings only).

Not measured: voice mouth-to-ear latency from timestamps, and the camera scaler hot spot (the scaler is
the pure-Rust bilinear in `kinora-capture`; moving it to swscale would make that crate depend on FFmpeg,
so it was left alone).

### Quality switching on a throttled link (`scripts/tv2-throttled-run.sh`)

Host and guest, real iroh over loopback inside a user and network namespace; `tc tbf` on `lo` is applied
14 s into playback. The guest steps Original, then a lower tier, then 360p, with the old decoder playing
until the new one has its first keyframe. On 1 Mbit/s: the first switch to 480p or 360p takes over 2 to 3 s
after the link collapses. Afterwards the video runs several seconds behind the clock while the link
recovers (up to 6 s at the worst, caught up by about 40 s), so the "no stall over 500 ms after the first
switch" target is not met at 1 Mbit/s for a sudden collapse; on a steady 1.5 Mbit/s link the 360p stream
settles with zero lag and no stalls once caught up. Joining while the link is already at 1 Mbit/s does not
open at all within a minute, because the player opens the original file first.

## Kinora 0.2.3 local playback

Fullscreen playback on Intel Core i7-8665U / UHD 620 with Mesa 26.3.1, Intel iHD
26.3.5, FFmpeg 9.1 and VLC 3.0.24. Both players used a 1920×1080 X11 surface on
the same GNOME desktop and a dedicated 48 kHz audio sink. The optimized build
used EGL and direct VAAPI import. A separate native Wayland run exercised the
automatic EGL selection on this Intel desktop. Other backends use the regular
hardware-transfer or software decode path.

| Clip | Measurement | Prior Kinora build | Kinora 0.2.3 | VLC 3.0.24 |
|---|---|---:|---:|---:|
| 1080p30 H.264 | CPU, % of one core | 64.3% | 11.1% | 9.6% |
| 1080p30 H.264 | Process-tree RSS | 210 MiB | 154 MiB | 207 MiB |
| 1080p30 H.264 | GPU render engine busy | 16.9% | 3.4% | 4.4% |
| 1080p30 H.264 | DRM resident memory | 100 MiB | 116 MiB | 138 MiB |
| 4K24 HEVC Main 10 | CPU, % of one core | 137.3% | 10.2% | 9.6% |
| 4K24 HEVC Main 10 | Process-tree RSS | 489 MiB | 186 MiB | 314 MiB |
| 4K24 HEVC Main 10 | GPU render engine busy | 21.4% | 6.5% | 5.6% |
| 4K24 HEVC Main 10 | DRM resident memory | 164 MiB | 430 MiB | 910 MiB |

The clips were 30–32 seconds, with AAC audio. The H.264 clip used FFmpeg's
`testsrc2` at CRF 19. The HEVC fixture used 10-bit 4:2:0 and was repeated once
by remuxing. Each player warmed up for four seconds after opening the picture,
then ran for 12 seconds of sampling. CPU and RSS come from `/proc` and include
decoder children. RSS can count shared pages once per process. GPU counters come
from the process DRM file descriptors, deduplicated by client ID. GPU busy time
on the video engine was 4.1% versus 10.1% for VLC on H.264 and 17.2% versus
13.9% on HEVC. The GPU figures exclude GNOME and the display server.

The prior local release binary used software decoding in an isolated worker
and kept a spare worker. The tested 0.2.3 binary used the release profile with
ThinLTO for the final executable. The laptop's CPU percentages varied between
runs. The table reports one sequential repeat with both players routed to the
same sink. VLC still used less CPU in these runs. Kinora used less process RAM
and DRM resident memory than VLC for both clips.

EGL shader readback matched the FFmpeg CPU transfer byte for byte across both
planes of six frames from each clip. Kinora retains the existing color
conversion, 10-bit sample handling, scaling and SDR output. The hardware path
uses a bounded frame queue and falls back to CPU transfer when direct import
is unavailable.
Fullscreen screenshots from the EGL and Vulkan paths had normalized RGB RMS
differences of 0.005% for NV12 and 0.49% for P010 on static test clips. The
Vulkan comparison used hardware decoding followed by CPU transfer and texture
upload.

### Watch Together verification

Two local Kinora processes exercised Watch Together over a throttled loopback
link with synthetic microphones and webcams. Both camera tiles and chat
messages appeared, voice packets kept flowing, and the guest switched from
Original to 360p at 1.45 Mbit/s. The decoder survived the quality handoff.
The constrained link caused two video gaps of about 0.9 and 1.2 seconds during
the switch. Auto stayed at 360p for 34 seconds after the cap was removed.

Linux starts sandbox workers from a persistent launcher. The decoder worker
harness opens a decoder on a short-lived thread, joins that thread, and verifies
that playback still reads a frame.

## Weak-wifi guest check (2026-12-07)
`scripts/tv2-throttled-run.sh <tag> 1mbit` (one run each, debug build, guest mic+cam, 720p H.264 test file, shared
1 Mbit/s tbf on loopback from 16 s). Before the governor/probe/FEC changes vs after:
- longest voice gap 118 ms vs 100 ms; concealed frames 32 vs 23; video stalls > 500 ms: none in both.
- Result: this scenario does **not** reproduce the owner's problem in either build (it is symmetric, has no
  jitter/RTT spikes and no relay). Still needed: an asymmetric low-uplink profile with loss, jitter and RTT swings
  (netem) to show the camera/voice flapping before the fix.

## Android (2026-12-07, emulator, not representative of real phones)
Release APK 39.2 MB (arm64, 16 KB aligned; goal ~25 MB, trimming unused FFmpeg libs is a follow-up). Emulator
(x86_64 image running the arm64 build through translation): 1080p H.264 plays with frame lag 0-4 ms, process PSS 131 MB,
idle CPU 0% when paused. Real-device cold start, battery and HW decode numbers are still to be measured.
