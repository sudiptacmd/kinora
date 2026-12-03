# Kinora — Handoff / Project State

> Living document. **Update it at the end of every working session** (what changed, what's next).
> Last updated: 2026-12-03 (v0.1.0-beta).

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

## 6. Next steps (priority order) — v0.2.0-beta in progress (2026-12-04)
**State:** v0.1.0-beta released. Watch Together v2 waves W0–W6e are merged on `main` (CI green): voice
(`kinora-voice`), cameras (`kinora-capture`, `kinora-media::rt`, sandboxed decode `--decoderd-rt`), protocol 2 + relay
+ lock/policy/kick (`kinora-together::rt`), per-viewer quality ladder (`transcode.rs`, `rt/movie/*`, guest ABR, app
`engine/switch.rs`), floating tiles/roster/room settings/device pickers (`apps/kinora`), e2e tests + CI job
`together-e2e`. Briefs and history: `docs/TOGETHER_V2_WAVES.md`; design: `docs/TOGETHER_V2.md`.
1. **W6f (running in Codex, worktree `.claude/worktrees/tv2-budget`, branch `tv2-budget`, brief `W6F_BRIEF.md` there):**
   per-guest bandwidth budget — voice first, then movie tier, cameras step down/pause — to remove 1–3 s stalls on
   1 Mbit/s links when the host camera is on. Codex can't bind sockets: run `cargo test -p kinora-together --features
   ffmpeg-tests --lib smooth -- --test-threads=1` (KINORA_TRANSCODE_NO_HW=1) yourself, then the real runs:
   `scripts/tv2-throttled-run.sh` + `scripts/tv2-stall-report.sh` (needs user namespaces + display).
2. **Website v0.2 copy is ready on branch `tv2-docs`** (worktree `.claude/worktrees/tv2-docs`), with placeholder images
   `website/assets/img/shots/together-{call,quality}-{800,1600}.webp`: capture real two-instance screenshots (Sintel
   trailer in `target/openmedia/`, fake cam/mic, temp XDG dirs; see `target/openmedia/shots.sh` pattern and W6's
   `target/run2.sh`), convert to WebP, merge `tv2-docs`, push (Pages deploys).
3. Update README poster/screens if desired, CHANGELOG [Unreleased] is filled; then Actions → Cut release `0.2.0-beta`.
4. Known gaps: exe +3.15 MiB vs v0.1 (budget 2.5); host CPU with 7 guests high (docs/PERF.md); real-camera and
   real-mic/AEC not tested on hardware; Windows/macOS untested on real machines; 24 MP JPEG 80 ms target missed.

## 7. Session log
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
