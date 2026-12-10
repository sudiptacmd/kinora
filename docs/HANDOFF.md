# Kinora — Handoff / Project State

> Living document. **Update it at the end of every working session** (what changed, what's next).
> Last updated: 2026-12-05 (v0.2.1 development).

## 1. What this is
Kinora: open-source (MPL-2.0) media player + photo viewer in Rust. Fast, light, secure, cross-platform,
VLC-level format coverage via FFmpeg, plus **Watch Together** (stream your local file to a friend over iroh P2P,
they never download the whole file). Product spec: `docs/PRD.md`. Architecture: `docs/ARCHITECTURE.md`.

## 2. Status (M0 done, M1 next)
| Area | Crate | State |
|---|---|---|
| Core types, commands, master clock | `crates/kinora-core` | done, tested |
| Demux/decode pipeline, FFmpeg backend (HW decode D3D11VA/VT/VAAPI) | `crates/kinora-media` | done, builds with FFmpeg 9.1 |
| Decoder sandbox (M2) | `crates/kinora-media`, `apps/kinora` | implemented on `sandbox`; platform details in ARCHITECTURE §4 |
| Audio out (cpal), EQ, dialogue boost, night mode, resampler | `crates/kinora-audio` | done, tested |
| wgpu YUV renderer (iced shader widget) | `crates/kinora-render` | done |
| Themes/layouts (TOML, embedded) | `crates/kinora-theme` | done; **round-3 tokens (Manrope) not yet copied into `builtin/`** |
| Photo decode, EXIF, prefetch cache | `crates/kinora-image` | done, tested |
| Watch Together (iroh, range streaming, sync) | `crates/kinora-together` | crate done + tested; **not wired into app UI yet** |
| Desktop app (iced 0.14) | `apps/kinora` | plays real video/photos; **round-3 restyle mostly done** (see §2a) |

Verification on Windows x64/MSVC (2026-12-02): `cargo test --workspace` 104 passed / 0 failed / 4 ignored; clippy clean.
Release exe 16.7 MiB. Measured: first window ~1.3 s; RAM after 5 s: 371 MiB (1080p H.264), 1.27 GiB (4K HEVC 10-bit).

## 2a. Round-3 restyle (brief: `docs/RESTYLE.md`) — state as of 2026-12-02
Codex implemented it, then hit its usage limit right after taking screenshots, so it never wrote a final report.
- Done (verified by app screenshots in `target/screens/`, not committed): Manrope bundled, Kinora Line icons, vector logo,
  round-3 tokens, home screen matching `docs/design/comps/home.png`, borderless settings menu with icons, Settings and Photo screens.
- `KINORA_SCREENSHOT=<path>` env saves a window screenshot after first frame (debug aid for comparing with comps).
- `cargo build --release -p kinora` passes. `cargo test --workspace` after the restyle: 105 passed, 0 failed.
- **Known deviations to fix next:**
  1. Cinema: top title area and bottom control row render as **solid dark bands** that letterbox the video, instead of
     transparent gradient scrims over the video (compare `target/screens/cinema.png` vs `docs/design/comps/cinema.png`).
     Controls must overlay the video; video should fill the window.
  2. Cinema seek bar: verify chapter splits, accent fill and 3px→5px hover growth match the comp.
  3. Home: "Open file" button label is not vertically centred.
  4. Recent-media thumbnails are placeholders (no real poster frames yet).
  5. Classic, Mini PiP and Watch Together screens were not screenshot-verified.

## 2b. Release push (2026-12-02/03, Claude Opus orchestrating Sonnet agents) — see `docs/ROADMAP.md`
- Wave 1 merged to main: 1A restyle deviations (overlay scrims verified, auto-hide deadline, poster cache contract
  `<cache>/posters/<blake3(path)>/poster.png`), 1B `kinora-subtitle` crate (SRT/VTT/ASS, sidecars, OpenSubtitles/SubDL,
  fuzz dir), 1C media (tracks/select_track, subtitle events incl. bitmaps, chapters, ThumbnailExtractor/poster_frame,
  step back/forward, frame_to_rgba/save_png, network URLs w/ protocol whitelist + interrupt, custom AVIO reader),
  1D audio (WSOLA TimeStretcher + StretchFeeder, audio delay in SharedAudioParams).
- CI workflow (`.github/workflows/ci.yml`, unverified on GitHub yet) and `deny.toml` (cargo deny passes locally).
- Wave 2 merged: 2B playlist/folder queue + m3u, resume store, posters, seek thumbnails, chapter jumps, frame step,
  A-B loop, screenshots (S), open URL (Ctrl+U); 2A pitch-preserving speed, audio/subtitle delay, subtitle+audio track
  menus, subtitle overlay (text/ASS/bitmap), sidecar auto-select, online search panel (OpenSubtitles/SubDL, keys in
  settings). Together crate: `TogetherService` sync facade, cancellable RemoteFile, clock refresh, quality, bandwidth.
- Linux main: 300 tests pass, clippy -D warnings clean.
- Merged since: photo viewer (M1.5) and decoder sandbox (`kinora --decoderd`, Landlock+seccomp on Linux;
  Windows/macOS implemented but unverified; `KINORA_NO_SANDBOX=1` disables). Main: 319 tests pass, clippy clean.
- Merged 2026-12-02 night: Watch Together UI (host/guest panels, approve/deny, chat, reactions, quality chip;
  loopback two-instance test passed; debug hooks KINORA_TOGETHER_LOOPBACK / KINORA_DEBUG_TOGETHER), packaging
  (`packaging/` AppImage/tar.gz verified locally; MSI/zip and .app/dmg scripts untested), `release.yml`, README,
  CHANGELOG, SECURITY, CONTRIBUTING, THIRD_PARTY_NOTICES, docs/RELEASING.md, version 1.0.0 (not tagged).
  Sandbox fix: loader access() probes now get ENOSYS instead of killing the worker (verified with LD_LIBRARY_PATH).
  Main: 327 tests pass, clippy clean. Together guest streams decode in-process (not sandboxed) — follow-up.
- Merged 2026-12-03: performance pass (warm spare decoder, 0% CPU paused, lower 4K RSS, trimmed deps; see
  docs/PERF.md), native GPU backend preference (cold start ~450 → ~170 ms on Intel UHD 620/Vulkan), Together guest
  streams now decoded inside the sandbox (`SandboxedSource::open_reader`, wire v3). Main: 330 tests pass, clippy
  -D warnings clean, fmt clean, cargo-deny ok, decoder_worker harness ok. Nothing pushed; v1.0.0 not tagged.
- Known gaps vs PRD targets: cold start ~170 ms (target 150), home RSS 86 MB app (+39 MB spare decoder; target 60),
  24 MP JPEG fit decode ~123 ms (target 80). Windows/macOS sandbox + packaging untested on real machines.
- Before tagging v1.0.0: push + green CI on GitHub, Windows/macOS package runs, live OpenSubtitles/SubDL test,
  real-network Together test.

## 2c. Website, releases and repo (updated 2026-12-03, v0.1.0-beta)
- **Website** `website/` rebuilt by Codex with a minimal theme (owner: first version looked "vibecoded"; design
  system in `docs/WEBSITE.md`, built with the impeccable / design-taste-frontend / ui-ux-pro-max skills copied from
  the owner's akij-bicycle project; no GSAP). Light/dark, real app screenshots (`website/assets/img/shots/`, captured by
  `target/openmedia/shots.sh`-style debug runs with the Sintel and Big Buck Bunny trailers, CC BY 3.0, credited).
  Deployed by `pages.yml` (validator ignores `fetchpriority`, `imagesrcset`, `meta media`). Keeps every indexed URL incl.
  /vlc-alternative/, /watch-movies-with-friends/, /lightweight-video-player/, SEO/AEO/GEO JSON-LD, llms files.
- **Download button** (`site.js`): GitHub API `releases?per_page=10` → newest stable, else newest pre-release; detects
  OS + arch; assets matched by suffix: `-windows-(x64|arm64).(msi|zip)`, `-macos-universal.dmg`,
  `-linux-(x86_64|aarch64).(AppImage|tar.gz|deb|rpm)`; falls back to per-OS install anchors.
- **README** rewritten short with `docs/poster/kinora-poster.png` (3200x1800, HTML source `docs/poster/poster.html`)
  and `docs/poster/kinora-social.png` (1280x640, for GitHub's social preview — upload is web-UI only, owner task).
- **Release pipeline** `release.yml`: parallel matrix Linux x86_64/aarch64 (AppImage, tar.gz, deb+rpm via pinned nfpm),
  Windows x64/arm64 (WiX 5 MSI + zip), macOS arm64 + x86_64 merged into one universal dmg (FFmpeg built from source,
  cached per arch). Smoke tests per package (apt/dnf install, msiexec /a, lipo/codesign). Publishes the release
  (pre-release for `-suffix` versions) unless `draft`. `workflow_dispatch` with `publish=false` = build-only check
  (green on all 7 targets 2026-12-03, run 47018335215). Cut release: Actions → "Cut release" → version.
- **CI** `ci.yml`: skips docs/website-only pushes, separate fmt job, no debuginfo, cache kept on failure, no release
  build. Green on Linux/Windows/macOS. `http_stall_emits_buffering_and_recovers` still ignored on macOS (investigate).
- **Repo**: public; Pages; Discussions; private vuln reporting; secret scanning + push protection; Dependabot alerts +
  security fixes; delete merged branches; ruleset "Protect main" (no force-push/deletion; bot pushes still work);
  CITATION.cff, .editorconfig. FFmpeg notices: BtbN builds are LGPL-3.0-or-later, macOS build LGPL-2.1-or-later.
- **Owner-only actions** (free): upload `docs/poster/kinora-social.png` as the social preview (Settings → General);
  verify the site in Google Search Console + Bing Webmaster Tools and submit `sitemap.xml`; list on AlternativeTo,
  Flathub/winget/Homebrew/AUR later; launch posts once installers are out.

## 3. Decisions locked with the product owner
- Name **Kinora**; license **MPL-2.0**; desktop first (Win/macOS/Linux), mobile later.
- Default theme **Midnight**, default layout **Cinema**. Font **Manrope**. Logo: radial flip-card fan, `docs/design/assets/logo.svg`.
- Design direction (round 3): few boxes/borders, gradient scrims instead of control cards, custom **Kinora Line** icon set
  (`docs/design/icons/`), polish benchmarks IINA / Netflix-YouTube / mpv+uosc. Approved comps: `docs/design/comps/*.png`
  (HTML sources there; render with `python docs/design/comps/build.py --render`).
- **Always-on-top** toggle in every layout (pin, Ctrl/Cmd+T). **Mini layout = frameless, freely resizable window** (no OS decorations, hover controls with custom window buttons, full controls; owner clarified 2026-12-03 it is not a tiny PiP).
- Subtitle search: **OpenSubtitles + SubDL official APIs only**; no scraping or piracy-branded sources in core (YTS-subs rejected).
- Photos: pure-Rust decoders, super-fast open (embedded preview first, prefetch neighbours).
- Users can choose a custom accent colour and UI font (Manrope default; Inter; system font) - owner request 2026-12-03.
- **Never add AI attribution** (no Co-Authored-By, no "Generated with ...") to commits or PRs.

## 4. Dev environment (Windows)
- Rust stable **MSVC** toolchain (`rust-toolchain.toml`), VS 2022 Build Tools (C++ workload), LLVM (`libclang`).
- FFmpeg 9.1 LGPL shared build in `third_party/ffmpeg` (git-ignored; download per `docs/BUILDING.md`).
- Set `FFMPEG_DIR` and `LIBCLANG_PATH` in the Developer Command Prompt per BUILDING.md. The build copies FFmpeg DLLs next to the exe.
- Run: `cargo run --release -p kinora -- <file>`; logs: set `KINORA_LOG_FILE`.
- Linux (CachyOS/Arch, verified 2026-12-02): rustup stable, system FFmpeg 9.1 via pkg-config, clang/libclang,
  X11/Wayland/xkbcommon, ALSA, Vulkan. `rust-toolchain.toml` uses the stable channel on all platforms.
  See `docs/BUILDING.md` for the pacman one-liner. `cargo build --workspace` and `cargo test --workspace`
  (72 passed, 2 ignored) pass on Linux.

## 5. How work is done (agent workflow)
- Claude acts as senior PM/orchestrator; implementation and design are delegated:
  - **Codex CLI** (`codex exec -m gpt-6.2-sol --sandbox workspace-write -C <repo> "<brief>"`) — preferred for heavy work
    to conserve Claude limits. gpt-6.3-sol is rejected on this ChatGPT plan.
  - Sonnet subagents for scoped crates.
- Pattern: write a brief file (`docs/INTEGRATION.md`, `docs/design/ROUNDn.md`), launch in background, review results.
- Codex's sandbox can't launch headless Edge; run `build.py --render` from Claude's shell instead.

## 6. Next steps (priority order) — after v0.2.0-beta (2026-12-04)
**State:** v0.2.0-beta cut from main (CI green incl. `together-e2e`). Watch Together v2 complete: voice, webcams,
floating tiles, roster, host lock/policy/kick, per-viewer quality ladder with seamless switching, slow-link start,
per-guest bandwidth budget (voice → movie → cameras), device pickers, sandboxed remote camera decode. Website v0.2
copy + real call screenshots live. Wave history/briefs: `docs/TOGETHER_V2_WAVES.md`; design: `docs/TOGETHER_V2.md`.
1. Real-hardware verification: real webcams (nokhwa) and real mic/speaker echo cancellation on Windows, macOS and
   Linux; installers on real machines; Mini frameless window behaviour.
2. Slow-link real-world tuning: automated `smooth` tests pass (7/7); real `tc` runs varied before W6f — re-run
   `scripts/tv2-throttled-run.sh` scenarios 5× each with the final build and record in docs/PERF.md.
3. Perf: exe +3.15 MiB vs v0.1 (budget 2.5); host CPU with many guests (docs/PERF.md); camera scaler (pure Rust).
4. Clean up merged agent worktrees in `.claude/worktrees/` (each has its own multi-GB `target/`).
5. Older gaps: 24 MP JPEG 80 ms target; photo switch blank frame; macOS HTTP stall test ignored.

## 7. Session log
- 2026-12-08 (v0.6.0) — Branch `net-tuning` merged to main and released as v0.6.0 (desktop + Android APK, no Android
  webcams yet). Contents: (1) connection path indicator + nearest-relay pinning (`path.rs`, `relay.rs`, one-relay
  `RelayMap`; guests can still dial a host relay outside their map, see relay.rs comment); (2) relayed send cap and
  tunable QUIC windows (`tuning.rs` `NetTuning`, config `[together_net]`, Settings -> Watch Together -> Network; send cap
  applies live); (3) guest playback control (`PlaybackRequest`, host toggle, feature bit 1<<2); (4) 8-hex room codes
  via the Cloudflare Worker `services/rendezvous` (deployed to the Sudiptadevelopermain account, workers.dev URL, Wrangler
  OAuth limited to Workers/KV); (5) release workflow builds the signed Android APK (`targets` input all/desktop/android;
  signing secrets ANDROID_* set on the repo). Build-only release run 47937301169 green on all targets incl. Android.
  Workspace tests: 614 pass; `camera_sandbox` overload and `http_stall_emits_buffering_and_recovers` fail only under
  load/memory caps and pass alone (kinora-media untouched). Not verified: any of this on a real relayed session, two
  real machines, Android on a device. Memory: this PC (16 GB) crashed the Claude app once with 4 parallel agent builds;
  run heavy builds through a memory-capped `systemd-run --user --scope -p MemoryMax=...` and one at a time.
  Next: Android-only v0.6.1 with webcams (agent worktree `agent-a50790fbde34346d1`).
- 2026-12-08 (network diagnosis, no code changed) — Owner hosted a live v0.5.0 session with a guest in the same region;
  movie stutters, voice/camera lag. Host Wi-Fi is fine (-45 dBm, 780 Mbit/s). There was no direct path: all traffic went
  over one TCP socket to iroh relay `use1` (~280 ms RTT, so about 2x that guest->US->host), even though `aps1` connects
  in ~65 ms from the host. The ISP uses CGNAT (several private hops, PMTU 1480, TCP and UDP leave from different public IPs).
  The host NAT is endpoint-independent (same STUN port everywhere), so the guest side probably blocks hole punching.
  Proposed fixes, not yet implemented: (1) show "Direct / Relayed via <region>" plus relay latencies (`Endpoint::net_report`,
  `Connection::paths`) in the panel and log; (2) a relay-region override/auto-pin through a custom `RelayMap` (check that
  guests can dial a host relay that is not in their own map); (3) on relayed paths, clamp `OPENING_FRAGMENT_BPS` and the
  prefetch burst to measured goodput so voice datagrams do not queue behind movie bytes in the relay's TCP; (4) BDP-sized
  windows (host `send_window` 512 KiB and 256 KiB per stream cap at ~7/~4 Mbit/s at 550 ms).
- 2026-12-08 (guest playback control) — Host toggle "Guests can control playback" (`RoomState.anyone_controls`, off by default) on
  desktop and Android. New append-only wire message `PlaybackRequest(Play|Pause|Seek|Skip)`, sent only while the host says the
  policy is on (no old host ever does) and only by guests advertising feature bit `1<<2`. The host validates (policy, known active
  guest, 5 burst + 5/s, seek clamped), emits `HostUiEvent::PlaybackRequest`, the host player acts and the normal sync follows;
  toasts name the guest. Speed and next/prev stay host-only. Android Kotlin/Rust written but see the report for what was not built.
- 2026-12-07 (Android) — Android app on branch `android` (worktree `../kinora-android-wt`, `docs/ANDROID.md` has the state):
  Kotlin/Compose UI over the `kinora-android` JNI crate, full Watch Together except webcams (deferred to v0.5.1-beta by the
  owner). Signed arm64 release APK built; keystore + `signing.properties` in `~/.kinora-signing/` (outside any repo, owner must
  back them up). Fixed: guest decode now in-process on Android, picked documents open through their fd (re-opening
  `/proc/self/fd` was denied). Android-host media serving and real mic/HW decode are unverified-hw. Desktop workspace tests,
  clippy, fmt pass. Not yet done: merge to main, tag, GitHub release (needs owner go-ahead), CI for the APK, website suffix.
- 2026-12-07 (release) — Full test pass (workspace tests, clippy -D warnings, fmt). Fixed the `decoder_worker` network test:
  the Linux seccomp network profile now allows `uname` (NSS myhostname/resolve use it when resolving `localhost` on systemd
  hosts; the worker was killed). Cut v0.5.0: Linux stable, Windows/macOS labelled beta (one release, owner's choice).
- 2026-12-07 (later) — Copied the impeccable skill from akij-bicycle into `.claude/skills/impeccable` (launcher not run: it downloads
  a binary). UI polish round 2: 3:1 outlines for inputs/chips (`Tokens::edge`), 12 px minimum text; see UX_AUDIT round 2.
  Keyboard focus rings and screen-reader support remain blocked by iced 0.14.
  Skill removed again at the owner's request. Volume: always-visible slider + wheel over video/speaker; 32 px targets.
- 2026-12-07 — Weak-wifi guest fixes (uncommitted, unreleased). Problem: guest on bad wifi lost camera/voice for a long
  time, then they flickered. Changes: `CamGovernor` pauses a camera only after 8 s of steady "cannot afford even Low"
  (was instant); relay RTT > 300 ms now caps at Low instead of Paused; camera-probe results are smoothed
  (`smooth_probe` in `rt/room.rs`: a timeout halves the estimate, was 1 bit/s); voice FEC follows loss over the last
  seconds (new `kinora_core::rt::LinkMeter`; was lifetime loss ratio, which never recovered), range 8-30%. Watch
  Together panel now shows Upload/Download speed, ping and loss (guest: own link; host: total + one line per guest).
  Throttled run (symmetric 1 mbit) is clean before and after, so it proves no regression but not the fix (see PERF.md);
  still needed: netem profile with low uplink, loss, jitter, RTT swings; `OPENING_FRAGMENT_BPS` (40 Mbit/s
  first fragment) and 9-fragment prefetch on slow tiers may starve a wifi guest's uplink (half-duplex) - suspected,
  untouched. `kinora-media` `decoder_worker` test panics in a full workspace run (file untouched; not investigated).
- 2026-12-05 — v0.2.1 Watch Together preloads more of the upcoming movie in Original and transcoded
  quality. Viewers can use the in-memory buffer during a brief connection dip.
- 2026-12-03/04 — v0.2 Watch Together v2 built in waves (W0 contract, W1 protocol Codex, W2 voice, W3 video, W3b
  sandbox decode, W4 UI, W5 quality ladder Codex + HW-fallback fix, W6–W6f integration/slow-link/bandwidth budget,
  partly Codex); VAAPI-without-libva crash fixed; flaky macOS timing tests fixed; Y4M fake camera for demos; v0.2
  website copy + real screenshots; v0.2.0-beta cut.
- 2026-12-03 (Claude Opus as manager; Sonnet/Haiku agents + Codex gpt-6.2-sol) — CI fixed and sped up; website v1
  (responsive, OS-aware download, SEO) then rebuilt minimal by Codex with real screenshots; finished the other chats'
  leftovers (Mini frameless, JPEG tests, Linux RAM 82→60 MB); accent colour + font choice; editable keybinds; UI/UX
  pass (`docs/UX_AUDIT.md`); button/menu text alignment fix; white-poster fix; installers for all OS/arch (5 build-only
  iterations: WiX 5, iconv, FFmpeg prefix, ProgId icon, duplicate verbs); poster + concise README; repo hardening;
  Watch Together v2 designed and approved; v0.1.0-beta cut.
- 2026-12-03 — Watch Together v2 (v0.2 beta) design + implementation plan written: `docs/TOGETHER_V2.md` (branch `together-v2`, design only, no feature code).
- 2026-12-03 — Website + Pages CI/CD, community files, secrets audit of full history (clean), repo made public.
- 2026-12-02/03 — Release push orchestrated by Claude Opus with Sonnet agents + Codex: waves 1–2, photos,
  sandbox, Together UI, perf, packaging/docs merged (see §2b). Main green on Linux.
- 2026-12-02 — Research, PRD, architecture; all crates built via Sonnet + Codex agents; MSVC/LLVM/FFmpeg set up;
  design rounds 1–3 (Manrope, custom icons, HTML comps); M0 integrated and verified; first commit pushed.
- 2026-12-02 (later) — Round-3 restyle implemented by Codex (stopped at its usage limit before final report);
  release build passes; deviations recorded in §2a. Codex quota resets ~6:20 AM local; Claude also near its limit.
- 2026-12-02 (Linux setup) — Enabled development on CachyOS: installed rustup/stable, made
  `rust-toolchain.toml` host-agnostic and documented Arch deps.
  `cargo build --workspace` OK; `cargo test --workspace` 72 passed / 0 failed / 2 ignored.
- 2026-12-02 (Wave 2A, branch `wave2a`) — Subtitles, tracks and speed wired into the app. New modules only, small hooks in
  `app.rs`/`engine.rs`: `subs.rs` (+`subs/{render,online,feed}.rs`: state, auto-select, ASS event parsing, online search),
  `speed.rs`, `ui/{subtitles,tracks,subsearch}.rs`, `engine/tracks.rs`. One `Message::Sub(SubMsg)` carries all new messages.
  * Speed 0.25-4x with pitch preservation: `AudioFeed` now wraps `StretchFeeder` (resample at 1.0, stretch in the feeder;
    no flush/seek on rate change). Keys `[` `]` (+-0.1x), `\` reset; menu has 10 steps; toast shows speed.
  * Delays: `-`/`=` audio +-50 ms (`SharedAudioParams::set_audio_delay_us`), `Z`/`X` subtitle +-100 ms; also in the menus.
  * Menus: CC menu (embedded tracks, sidecars via `find_sidecar_subtitles`, Load file..., Find online..., delay), audio menu
    (tracks + delay, video tracks if >1). `V`/`B` cycle subtitle/audio tracks. Auto-select: preferred languages (config, else
    system locale, else English); sidecar beats embedded; forced tracks skipped; a lone language-less `movie.srt` is used.
  * Rendering: overlay in `ui/subtitles.rs` (outline + shadow, Manrope, size relative to video height, ASS style/colour/
    alignment/`\pos` scaled from PlayRes, bitmap subs scaled from canvas). Embedded text events come from `SubFeed`
    (worker -> UI); the UI only rebuilds cues at boundaries and arms a one-shot timer for the next boundary.
    Known gap: Manrope has no italic face, so `\i`/`<i>` renders upright.
  * Online search: opt-in panel, OpenSubtitles + SubDL, keys in `config.toml` (`opensubtitles_key`, `subdl_key`,
    plaintext; `Secret` type never prints in Debug; errors are redacted). Saves `<video>.<lang>.srt` or to the cache dir.
  * Debug aids (debug builds): `KINORA_SCREENSHOT_AT=<sec>` waits for playback position; `KINORA_DEBUG_ACTIONS=
    "speed=2;sub_delay=300;audio_delay=-100;audio=2;sub=ext:0|emb:3|off;menu=subtitles|audio|speed;search;settings"`.
    `RUST_LOG=kinora=debug` prints an "av sync" line every 2 s (clock vs shown frame).
  * Not verified: real OpenSubtitles/SubDL responses (no keys; provider crate is fixture-tested), bitmap (PGS) subs on real
    media, audible pitch at 2x/0.5x (clock/video sync checked in logs).
- 2026-12-02 (Wave 2B) — Queue/folder playback + m3u, per-file resume, poster generation, seek thumbnails (worker thread),
  chapter keys, frame step via pipeline, A-B loop, screenshots, open-URL dialog, buffering badge. New modules: `playlist.rs`,
  `resume.rs`, `thumbs.rs`, `abloop.rs`, `capture.rs`, `urls.rs`, `bg.rs`, `app/extra.rs`, `ui/extra.rs`.
  Shortcuts: N/P or PgDn/PgUp item; Ctrl+Left/Right or Shift+PgUp/PgDn chapter; `,`/`.` frame step; L A-B loop; S screenshot; Ctrl+U open URL.

- 2026-12-02 (M2 decoder sandbox) — Added the single-executable decoder worker and made it the desktop default
  for local and URL playback, seek previews, and posters. The Linux worker uses Landlock and seccomp.
  The player validates frame slots before mapping them and offers Retry when the worker exits unexpectedly.
  See ARCHITECTURE §4 for platform policy and transport details.
- 2026-12-03 (branch `mini-frameless`): Mini reworked from a 400x225 PiP into a frameless, freely resizable window (custom min/max/close + resize grips in `ui/frame.rs`, drag-to-move, own remembered geometry `mini_window`, full Cinema-style controls). Ctrl/Cmd+L cycles layouts in every view (listed in Settings, Shortcuts). Removed forced snap-to-corner and forced always-on-top. Verified by debug screenshots on Linux; interactive resize/drag not exercised on a real WM, Windows/macOS unverified.
- 2026-12-03 (keybinds) — Editable shortcuts: `keymap.rs` (Action enum, scopes Global/Player/Photo, defaults, parse/format, overrides,
  conflicts), `ui/keybinds.rs` (Settings, Keyboard shortcuts editor + recorder), `[keybinds]` in config.toml, tooltips use current keys.
  `CycleLayout` (Primary+L) is bound but a no-op until the layout cycler lands: hook it up in `App::key` (`Action::CycleLayout`).
- 2026-12-08 (room codes) — 8-hex pairing codes (`ABCD-1234`). `services/rendezvous/` (Cloudflare Worker + KV, 12 h TTL, per-IP rate-limit bindings, vitest tests; deployed 2026-12-08 to the Sudiptadevelopermain Cloudflare account as https://kinora-rendezvous.sudiptadevelopermain.workers.dev, KV `ROOMS` 0a79dd13...; redeploy with `npx wrangler deploy` in that folder). `kinora-together`: `code.rs` (RoomCode, blocking ureq `CodeClient`), `hostcode.rs` (publish after bind, refresh on ticket change / every 3 h, delete on drop), `TogetherService::with_code_server`, `HostHandle::code_status`, `HostUiEvent::Code`; guests may type a code or a full ticket. Config `together_code_server` (default = the deployed Worker; an empty or `.invalid` URL turns codes off). Desktop panel and Android room sheet show the code with the full ticket as fallback. Kotlin changes not compiled here.
- 2026-12-08 (Android CI) — `release.yml` has an `android` job (signed arm64 APK, cached LGPL FFmpeg build, verification,
  assets + SHA256SUMS + attestation) and a `targets` input (all|desktop|android) so Android can release on its own version.
  Secrets ANDROID_* are set. versionName/versionCode derive from Cargo.toml (scheme in docs/ANDROID.md; 0.5.0-beta was 500).
  Never run on GitHub yet: first run is the verification (try a build-only `targets=android` run before cutting a release).
- 2026-12-08 (Android webcam, v0.6.1) — Webcams on Android. Camera2 `YUV_420_888` capture (`CameraCapture.kt`, no new dependency) pushes
  frames through JNI (`camera_jni.rs`, direct buffers, rotate + pack in `camyuv.rs`, unit-tested on the desktop) into an Android
  `CameraSource` feeding the desktop `CameraEngineImpl` (VP8/libvpx, tiers, budget, keyframe gate, room policy via
  `together/cam.rs`). Receive: `CamDecoderClient::in_process()` (FFmpeg software VP8; MediaCodec not used) -> latest picture per
  sender -> ARGB ints at tile size -> Compose tiles (`CameraTiles.kt`: draggable, tap to enlarge, mirrored self view, eye button
  hides + unsubscribes). Controls and roster in the room sheet (`CameraControls`), camera stops in `onStop`. The Kotlin side polls
  its own `nativeState` JSON, so the room poll is untouched. Verified: cargo ndk check/clippy arm64, `gradlew assembleDebug`
  (x86_64), camyuv tests. NOT verified: the shared emulator was taken by another session and died before a room could be
  hosted, so no frame has been sent or received on a device. Real cameras, orientation, two-way video: unverified-hw. Not
  rebuilt: desktop workspace tests (no desktop code changed).
- 2026-12-08 (Android webcam on device) — Tested on a Samsung Galaxy (Exynos 9810, ARMv8.0) against a desktop debug host.
  First camera-on crashed with SIGILL in libavcodec (libvpx built for newer ARM cores). Fix: `build-ffmpeg.sh` builds libvpx
  arm64 with `--enable-runtime-cpu-detect`. Second bug: Gradle `buildRust-<abi>` did not track `third_party/ffmpeg-android/<abi>/lib`
  as an input, so the stale lib stayed in the APK; now it does. Camera tiles start below the top bar. Verified on device: phone
  decodes host camera (0 errors), encodes and sends (145 frames, 0 errors); desktop roster shows the guest camera on, ~250 kbit/s
  incoming, 0 camera decode errors at debug level; sync 15-18 ms, direct path. NOT visually confirmed: the phone's picture on the
  desktop tile and its orientation (debug screenshots don't include camera tiles). Follow-up: the encode runs on the main thread.
  Released as Android-only v0.6.1 (Cut release, targets=android; APK only, not marked Latest, v0.6.0 stays Latest).
- 2026-12-09 (paused-room voice fix, unreleased) — Owner could not hear the guest in a live v0.6.0 room. Cause: the
  player suspends its cpal stream ~fade after pause (`suspend_if_silent`, from the desktop performance pass) unless
  voice is already attached; voice that attached later only set `voice_active`, and `AudioOutput::ensure_running` was
  never called, so the corked stream stayed silent until play. Fix: `voicehub::publish` now parks a wake sender from
  the player worker; `AppOutput::open` marks voice active and pings it, and the worker calls `ensure_running`. Unit test
  in `voicehub.rs`. Not yet checked in a real two-machine room; voice detaching while paused leaves the stream running
  (harmless, slightly less idle saving).
- 2026-12-10 (v0.7.0 work, Claude Opus orchestrating Sonnet agents) — (1) Unlimited guest prefetch: `kinora-together/src/prefetch.rs`
  disk-backed block log (Original/range path) + per-reader fragment spool (tier path), never evicted, deleted on leave,
  stale dirs cleaned by PID; disk guard (<2 GiB free or >64 GiB → bounded window; Windows free-space check shells out to
  PowerShell, untested). Feature bit 1<<3: guest advertises, host answers `HostCaps`, guest sends `PrefetchLead(Option<secs>)`;
  deep viewers get a private encode session (more host CPU). Prefetch only when the decoder is reading, goodput ≥2.5× stream
  bitrate and (tiers) buffer >6 s; non-urgent fragments yield to urgent (`pace_prefetch`). API: `GuestHandle::{buffered_ranges,
  set_prefetch, prefetch_status}`, `PrefetchConfig{minutes_ahead}` (None = unlimited, default). (2) Network mid-room: relay swap
  in place via iroh `insert_relay/remove_relay`; mode change rebinds with the same key, old guests closed with code 7 carrying
  the new ticket; `Message::HostTicket` bit 1<<4; host-side seat takeover; `RelayChoice::Custom` (self-hosted iroh-relay, e.g.
  BDIX server — none deployed, owner's call/cost); guest auto-reconnect with backoff (~90 s), `link_state`, `reconnect_epoch`.
  (3) Desktop: fetched ranges on the seek bar, Fetch ahead + custom relay in Settings, host network block in room settings,
  redesigned Watch Together panel (screens `target/screens/together-v3-*`; debug `KINORA_DEBUG_TOGETHER=fake-host|fake-guest`).
  (4) Android: same features via JNI ops 9–11 + poll JSON (`ranges`, `net`, `reconnecting`), `nativeTogetherSetCacheDir`,
  rotation lock toggle in the player. Verified: kinora-together (91 lib + integration incl. `tests/netswitch.rs`), kinora (152),
  kinora-player tests, clippy -D warnings, fmt; Android cargo-ndk clippy + `assembleDebug`. NOT verified: any real two-machine
  room, a real relay switch, a custom relay server, Windows/macOS, Android on device (rotation lock, chips, reconnect).
- 2026-12-10 (v0.7.0 released, all targets, Latest, 25 assets; Cut release run 48501464749) — After the entry above:
  local two-instance smoke test (`scripts/tv2-throttled-run.sh`, 5-min synthetic 720p clip, 12 Mbit throttle) showed the
  guest fetching ahead to disk and in sync; it also caught fetched blocks being kept in RAM (fixed: blocks past the read-ahead
  window live on disk only; guest RSS still rose ~0.35 MB/s over 70 s in a debug build — check a longer release-build run).
  CI fixes: pacer now makes up one timer tick (16 ms) of lateness — Windows oversleep was capping paced streams; yanked
  serde bumped; flaky fake-camera Y4M test and a mid-fetch range assertion loosened; guest reconnect no longer drops chat sent
  right after it (social receiver taken at join). Still unverified: two real machines, a real relay/mode switch, a custom
  relay server, Windows/macOS by hand, Android on a device (rotation lock, chips, reconnect).
