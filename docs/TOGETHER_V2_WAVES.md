# Watch Together v2 — wave briefs (W1–W4, run in parallel)

Read first, every wave: `docs/TOGETHER_V2.md` (approved design; the status banner and the owner revisions §8.2
"per-viewer quality ladder" and §8.3 "mic and output device selection" are MUSTs for 0.2.0-beta), its §12 table row
for your wave (scope, files, deps, acceptance tests, risks) and the "Contract (W0)" note, `kinora_core::rt`
(`crates/kinora-core/src/rt/`), `docs/HANDOFF.md` §3 (locked decisions), `docs/ARCHITECTURE.md`, `CLAUDE.md`.

## Rules for all waves
- Work only in your wave's git worktree (`.claude/worktrees/tv2-<wave>`, branch `tv2-<wave>`). Do not touch files
  owned by another wave (§12 "Parallelism"); if you truly need a change in another wave's files or in
  `kinora_core::rt`, keep it minimal, additive, and list it explicitly in your final report.
- Build env: `export RUSTUP_TOOLCHAIN=stable-x86_64-unknown-linux-gnu PATH=$HOME/.cargo/bin:$PATH LIBCLANG_PATH=/usr/lib
  CARGO_BUILD_JOBS=4 TMPDIR=$PWD/target/tmp` (mkdir it). Never write to /tmp (small, nearly full tmpfs). Several
  agents build at once: run long builds in the background without short timeouts.
- Must pass before you finish: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace --no-fail-fast` (plus your crate's feature-gated tests), and `cargo deny check licenses bans
  advisories sources` if you add dependencies (only MPL-2.0-compatible licences; no GPL; record each new crate and its
  licence in `THIRD_PARTY_NOTICES.md`).
- `unsafe` only in `kinora-media` / `kinora-render`, each block with a `// SAFETY:` comment. No telemetry, no network
  calls except the Together transport. Nothing captured from a mic or camera until the user turns it on.
- Tests must run in CI without hardware: use the fake mic / fake camera / `SimLink` / fake services.
- Commit on your branch in logical commits with plain messages. NEVER add AI attribution (no Co-Authored-By, no
  "Generated with"). Do not push. Do not edit `docs/HANDOFF.md` (the manager does).
- Final report: what was built (files, public API), tests and results, measured numbers vs §10 budgets where relevant,
  deviations from the design and why, open risks, and any cross-wave changes you needed.

## W1 — protocol, relay, policy, room lock (`tv2-protocol`)
§4 Protocol 2 (ALPN `kinora/together/2`, host also accepts `/1` and serves v0.1 guests in legacy mode), §3 host-as-relay
topology and QoS (datagrams for voice, uni streams per video frame with stale reset, movie paced), §7 policy enforced
on the host, §8 host controls (lock room, disable mic/cam for guests, kick, per-viewer quality cap + each viewer's own
choice carried in the protocol), implement `MediaTransport` and `RoomControl` from `kinora_core::rt` in
`crates/kinora-together`. Acceptance: §11 protocol items; two-process (or two-endpoint in-process) loopback tests for
lock, policy, kick, v1<->v2 legacy, and a priority test proving voice keeps < 40 ms p95 jitter and the movie never
stalls while A/V saturates a `SimLink`-limited link. Record the BBR3-vs-Cubic finding if you can test it; don't block on it.

## W2 — voice (`tv2-voice`)
New `crates/kinora-voice/` (capture via cpal, APM: echo cancellation using the final playback mix as reference,
noise suppression, AGC; VAD for speaking rings; Opus encode/decode via the pure-Rust crates chosen in §5.2; jitter
buffer with PLC; mixer with per-participant gain and deafen; fake mic source; device enumeration) and the
`kinora-audio` changes (aux voice input into the output callback, render tap for AEC reference, **output device
selection and input device enumeration — §8.3**). Implement `VoiceEngine`. Mic modes: open mic, voice activation,
push-to-talk. Acceptance: §11 audio items; loopback sine test through encode → SimLink (loss/jitter) → decode → mix;
AEC fixture (echo attenuation measured); CPU benchmark vs §10; binary-size delta recorded; 0% CPU when muted.

## W3 — video capture / encode / decode (`tv2-video`)
New `crates/kinora-capture/` (nokhwa per §6.1, MJPEG → zune-jpeg, NV12/YUYV paths, fake camera test pattern,
camera device enumeration and selection), `crates/kinora-media/src/rt/` (VP8 encoder via FFmpeg libvpx with camera
tiers Low/Standard/High, keyframe on request with rate limit, decoder client; check which encoders the BtbN LGPL builds
and the system FFmpeg expose and fall back gracefully), the macOS release step adding `--enable-libvpx` (build libvpx
from source in `release.yml`, cached; BSD licence) and `NSCameraUsageDescription` / `NSMicrophoneUsageDescription` in
`packaging/macos/Info.plist`. Implement `CameraEngine`. Leave the sandboxed RT decode worker for W3b, but shape the
decoder API so it can move there. Acceptance: fake camera → encode → decode round-trip PSNR above a threshold per tier;
keyframe request flow; encoder CPU measured vs §10; permission-denied handled.

## W4 — UI (`tv2-ui`)
§9 in full, built against FAKE services (implement `FakeRoom` / fake `VoiceEngine` / fake `CameraEngine` in
`apps/kinora` using `kinora_core::rt` traits, with synthetic participants, animated test-pattern tiles and simulated
speaking) so it does not wait for W1–W3: controls-bar mic/cam/PTT buttons (mic caret opens device pickers for mic,
camera and speaker — §8.3), roster panel with per-participant volume slider, hide-camera, speaking ring, mute/cam-off
badges, host room-settings sheet (lock room, allow mic, allow cam, max guest quality, guest cam cap, kick), viewer
quality chip (Auto / Original / 1080 / 720 / 480 / 360, "Auto · 480p" label, step-down toast — §8.2), **floating camera
tiles** over the whole app area in windowed and fullscreen, in Cinema/Classic/Mini: drag, resize from edges/corners,
snapping to edges and each other, z-order on focus, min/max size, auto-arrange (Shift+H), hide all (H), collapse to
avatars, self-view mirrored, positions remembered per room, smooth at 60 fps with 8 tiles. `kinora-render` multi-surface
support for N video tiles. New Kinora Line icons (mic, mic-off, cam, cam-off, lock, unlock, ptt, speaker, device,
arrange, quality) in `docs/design/icons/` + app assets. Wire the seven `together.*` keymap actions (flip
`TOGETHER_V2_READY`, check for conflicts, Settings → Shortcuts lists them). Settings → Audio: output device and
microphone pickers with level meter and "Test mic" (§8.3) against the fake engine. First-run headphones/speakers prompt
(D12). Acceptance: screenshots of every new state (use debug env actions like the existing `KINORA_DEBUG_ACTIONS`;
add `KINORA_FAKE_ROOM=<n>` to spawn n fake participants), keyboard-only operation, unit tests for tile layout math
(snap, clamp, arrange for 2–8 tiles, resize hit-testing), drag frame time measured.

## W5 — per-viewer movie quality ladder (`tv2-transcode`) — MUST for 0.2.0-beta
Design: §8.1 (TL shared live transcode) as revised by §8.2 (owner: "the viewer may have a slower internet … enjoy in
lower quality"). W1 is merged: the protocol already carries each viewer's quality choice and the host cap, and the host
has guest goodput from the appended link report. Build:
- `crates/kinora-media/src/transcode.rs`: one live transcode session per tier in use (shared by all viewers on that
  tier; at most 2 concurrent tiers, extra requests snap to the nearest active tier), following host playback (restart
  with a new epoch on host seek / track change), HW encoders probed at runtime with a 1-frame trial (`h264_vaapi`,
  `h264_nvenc`, `h264_qsv`, `h264_amf`, `h264_mf`, `h264_videotoolbox`), **software fallback libvpx VP9 realtime**
  (`-deadline realtime -cpu-used 8 -row-mt 1`) for 360p/480p always and 720p only if a 3 s trial runs ≥ 1.3x realtime,
  2 s GOP, Opus 128 kbps audio, fMP4 or MPEG-TS chunks; HDR tone-mapped; subtitles stay as text events.
- Live-reader mode in `crates/kinora-media/src/remote/reader.rs` so a guest opens the tier stream as a non-seekable
  live source inside the decoder sandbox.
- `crates/kinora-together/src/rt/movie.rs`: serve tier chunks over the movie QoS class; viewers on **Original** keep
  today's range streaming with full local seek/tracks.
- Guest ABR (**Auto**, the default): start at the highest tier whose bitrate < 70 % of measured goodput; step down after
  2 s of buffer < 3 s; step up after 20 s healthy, one tier at a time, never above the host cap; Original when goodput
  comfortably exceeds the file bitrate. Switches happen at the next keyframe with no visible stall (keep playing the old
  buffer until the new tier's first segment arrives; sync anchor unchanged).
- Expose state for the UI (current tier, Auto vs manual, reason strings like "Lower quality to keep playing smoothly",
  greyed tiers with reasons). The UI chip itself belongs to W4; provide the data/messages it needs.
Acceptance: ABR state-machine unit tests with synthetic throughput traces; encoder probe tests (skip gracefully when no
HW); a loopback test on a `SimLink`/token-bucket throttled link (~1 Mbps) proving playback continues at 360p/480p with no
stall > 500 ms after the first switch; session restart on host seek; revert to Original with a toast on encoder error;
CPU measured for 2 concurrent tiers (HW and SW) vs §10.

## W3b — sandboxed real-time camera decode (`tv2-sandbox-rt`)
Owner decision: remote webcam streams are untrusted input and must be decoded inside the existing decoder sandbox
(`kinora --decoderd`, Landlock+seccomp on Linux; Windows/macOS policies per ARCHITECTURE §4) before 0.2.0-beta.
W3 is merged: `kinora_media::rt::decoder::CamDecoderBackend` is the seam and `InProcessBackend` the current
implementation. Build an RT worker mode in `crates/kinora-media/src/remote/*` (one worker process for all remote camera
streams, per-stream frame slots in the existing shared-memory slot scheme, small queues, drop-on-overload, a memory cap)
and a `SandboxedBackend` implementing `CamDecoderBackend`; make it the default (`KINORA_NO_SANDBOX=1` keeps
in-process). Worker crash → automatic restart with keyframe requests for every stream, never taking down the app.
Acceptance (§11 item 5): VP8/VP9 frames decode through the worker with the same PSNR as in-process; crash/restart test;
the worker cannot open files or sockets (extend the existing sandbox escape tests); memory cap enforced; latency added
per frame measured (target < 5 ms at 360p). `unsafe` only here in kinora-media with `// SAFETY:` comments.

## W6 — integration, performance, tests, docs (`tv2-integrate`)
Everything else is merged (W0–W5, W3b). Make Watch Together v2 real end to end:
- **Swap fakes for real engines** in `apps/kinora/src/app/rt.rs` (`Services::fake` → real): `kinora_together::Room`
  (MediaTransport + RoomControl), `kinora_voice::RtVoiceEngine` with an `OutputBackend` implemented over the movie
  player's `AudioOutput` (`take_voice_io()` aux ring + render tap) so voice shares the one device/callback and the AEC
  reference is the real final mix; `kinora_media::rt::CameraEngineImpl` with `kinora_capture::default_source()`
  (enable `native-camera` in the app); `CamDecoderClient` with the W3b sandboxed backend, its `RequestKeyframe` outputs
  sent through `MediaTransport::request_keyframe`; decoded frames into the tile renderer; self-view from `preview()`.
  Fakes stay available only behind `KINORA_FAKE_ROOM` in debug builds; release builds never drive fakes.
- **Roster from the real room**: participants, media state, speaking, signal, tier come from the transport/room events,
  not `tg.room.people` only. Host policy/lock/kick/quality cap and each viewer's quality choice + W5 ABR state drive the
  quality chip (Auto · 480p, step-down toast, greyed tiers with reasons).
- **Device pickers** (§8.3) drive the real engines: mic + output device selection app-wide (Settings → Audio and the mic
  caret), hot-swap, unplug fallback with toast, "Test mic" via `MicTest`; output-device change reopens the movie output.
- **First run**: headphones/speakers prompt (D12); macOS permission strings already in Info.plist; permission-denied
  flows show a helpful message.
- **UI fixes found in review**: Room settings sheet toggles are clipped by the scrollbar at the right edge; quick menus
  (speed/subtitles…) render under camera tiles — they must be above.
- **Tests**: two-instance real-network loopback (host + 2 guests in one test via iroh loopback) with fake mic
  (`KINORA_FAKE_MIC=sine:440`, dtx off) and fake camera: guest hears host tone (Goertzel), sees host frames (frame
  markers), mute/PTT/policy/lock/kick/quality work end to end; a CI job that runs these headless on Linux (no audio
  device needed: use the simulated sound card from `kinora_voice::testing`); a netem-style throttled run (SimLink or
  `tc` if available in CI) showing W5 steps down and voice stays clear.
- **Performance** (§10) on this machine when idle: measure CPU/RAM for host + 7 fake guests at 360p15 with voice and a
  1080p movie; voice mouth-to-ear estimate from timestamps; binary size delta of the app exe (budget +2.5 MiB);
  record results in `docs/PERF.md`. Fix what is clearly over budget if cheap (e.g. scaler hot spot → swscale).
- **Docs**: README features, CHANGELOG `[Unreleased]` → v0.2.0-beta notes, website copy for Watch Together v2
  (watch-together page, FAQ + JSON-LD, llms files; keep the minimal style), THIRD_PARTY_NOTICES complete, docs/BUILDING
  (camera/mic notes), keyboard shortcuts list.
- Must pass fmt, clippy -D warnings, full workspace tests, cargo deny; screenshots of a real two-instance session with
  fake camera/mic (host view with tiles + roster) for the website and README.

## W6b — finish integration (`tv2-finish`)
W6 is merged (real Room/voice/camera/roster, e2e tests, CI job). Remaining, in priority order:
1. **Guest quality switching actually plays (owner MUST).** The ABR state and chip are wired, but the player never
   switches to a transcoded tier: implement the app-engine path that opens the W5 tier stream as a live source inside
   the decoder sandbox (`GuestMovie` prepare/commit at the next keyframe, keep playing the old buffer until the new
   tier's first fragment arrives, sync anchor unchanged), switching Original ↔ tiers both ways, Auto stepping down/up,
   manual choice, host cap, encoder-error revert to Original with a toast. Prove it with a real two-instance run on a
   throttled link (SimLink/token bucket or `tc` if available, ~1 Mbps): the guest steps down to 360p/480p and keeps
   playing (no stall > 500 ms after the first switch) while voice stays clear; plus an automated test of the switch.
2. Output-device change reopens the movie output immediately (voice follows).
3. Camera `start()` (and mic start) off the UI thread (macOS permission prompt must not block the UI); friendly
   denied-permission messages for mic and camera with a "how to allow" hint per OS.
4. Readable participant names: never show a raw node id (`d49e2d3781`) — use the profile display name, else
   "Guest 1/2/…" (stable per session), consistently in roster, tiles and chat.
5. Screenshots (fake mic/camera, two instances, temp XDG dirs) verifying: guest quality chip + menu (controls held
   visible with the `hold` debug action), quick menu above tiles, host Room settings sheet (scrollbar lane), a step-down
   toast during the throttled run.
6. §10 performance on a release build (host + 7 fake guests at 360p15 + voice + 1080p movie; CPU/RAM; app exe size
   delta vs v0.1.0-beta) recorded in docs/PERF.md; fix the camera scaler hot spot (use swscale) if cheap.
7. THIRD_PARTY_NOTICES complete for every new crate since v0.1.0-beta (ropus, sonora, earshot, nokhwa + transitive,
   libvpx); `cargo deny` clean.

## W6c — slow-link quality must feel smooth (`tv2-smooth`)
W6b made tier switching real (`apps/kinora/src/engine/switch.rs`, `app/tier.rs`, `GuestMovie` ABR), and lowered the
ladder to fit 1 Mbit/s (P360 450 kbps, P480 900 kbps, movie audio 96 kbps — accepted by the manager;
docs/TOGETHER_V2.md §8.2 now matches). Measured problems (scripts/tv2-throttled-run.sh +
tv2-stall-report.sh): after a sudden collapse to 1 Mbit/s, video stalls up to 4.0 s (target ≤ 500 ms after the first
switch); **joining a room while the link is already slow never starts playback** (the guest opens Original first). Fix:
1. **Start right**: a guest on Auto measures the link before/while joining (handshake probe + first range-request
   goodput) and starts on the tier that fits, never forcing Original first; Original only once goodput comfortably
   exceeds the file bitrate. The movie must start within ~3 s on a 1 Mbit/s link.
2. **React fast**: detect collapse from goodput + buffer slope (not only buffer < 3 s), jump directly to the tier that
   fits (skip intermediate steps), keep more buffered on tiers (fragments ahead sized in seconds, e.g. ≥ 6 s), consider
   1 s GOP/fragments for the lowest tiers so a switch lands sooner, and prefer dropping to a lower tier over stalling.
   During a switch, never stall the playing tier while the new one warms up. Target: after the first switch, no video
   stall > 500 ms at 1 Mbit/s; at 1.5 Mbit/s steady, no stalls after the first 3 s.
3. **Voice stays clear** under the throttle: measure with the fake mic (Goertzel tone level/continuity at the guest,
   like `kinora-voice` tests) during the throttled run and report it.
4. UI: the step-down toast must not be covered by the Watch Together side panel (place toasts in the video area);
   "Buffering…" badge placement OK but should not sit on top of a camera tile.
5. Make the throttled scenario a repeatable automated check: an in-process test over `SimLink`/token bucket that drives
   `GuestMovie` + the app switch logic with real encoded fragments (no window) asserting start time and max stall,
   runnable in CI (Linux, KINORA_TRANSCODE_NO_HW=1).
6. Release-build warnings: `cargo build --release -p kinora` must have zero warnings (debug-only helpers behind
   `#[cfg(debug_assertions)]`).
7. Exe size is +3.15 MiB vs v0.1.0-beta (budget +2.5): find the biggest contributors (cargo bloat if installable from
   crates.io; else symbol sizes via `nm --size-sort`) and trim cheaply if possible (e.g. unused nokhwa backends/features,
   sonora features); report what's left.

## W6d — last slow-link gaps (`tv2-smooth2`)
W6c fixed slow joins and live-tier collapses (see its numbers in the commit/PR notes and
`crates/kinora-together/src/rt/movie/smooth.rs`). Remaining, measured with `scripts/tv2-throttled-run.sh` +
`tv2-stall-report.sh` and the `smooth` test:
1. **Collapse while playing Original** (most common real case: Wi-Fi drops mid-movie): today it switches once to
   360p but lands 6–8 s after the collapse and then stutters for ~16 s (stalls 4.7 s → 0.7 s). Target: no stall
   > 500 ms after the first switch. Ideas: detect the collapse from Original's range-read throughput immediately and
   request the tier urgently; keep a larger Original read-ahead (seconds, not bytes) so the old source keeps playing
   while the tier warms up; start the tier at the playhead + expected warm-up time so it lands ahead, not behind;
   let the tier's first fragment be sent at full speed; never let the replacement start behind the playhead.
   Add this scenario to the automated `smooth` test.
2. **No flapping on healthy links**: joining on a good link must stay on Original (or one tier) without stalls;
   add hysteresis/confidence so short dips don't trigger downshifts; add an automated "healthy link, 4–20 Mbit/s,
   no switches, no stalls over 60 s" test.
3. **Voice stays clear under the throttle** (requirement from W6c not yet measured): run the throttled scenarios with
   the fake mic tone at the host, record the guest's received voice (Goertzel level per 100 ms window and gaps) and
   assert it stays continuous (no gap > 200 ms) while the movie downshifts; voice has priority over movie.
4. Confirm the final toast position on screen (top-left of the video area when the panel is open; not over tiles).
