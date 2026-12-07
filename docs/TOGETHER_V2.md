# Watch Together v2 (v0.2 beta): voice, webcam, room controls

> Status: DESIGN + IMPLEMENTATION PLAN. No feature code yet. Written 2026-12-03 on branch `together-v2`.
> Scope: owner's v0.2 beta requirements (mic/cam/PTT, host quality controls, per-viewer volume and camera hiding,
> floating camera tiles for 2-8 people, room lock, room A/V policy, excellent UI, tests).
> Read with `HANDOFF.md` (locked decisions), `ARCHITECTURE.md` (sandbox), `design/DESIGN.md` (UI language).

> **Status (2026-12-03): owner approved all recommended defaults in the owner-decisions list** (pure-Rust audio
> deps, nokhwa, libvpx in the macOS FFmpeg build + pinned BtbN, sandboxed remote-video decode before beta, macOS
> usage strings, session-only per-friend settings, policy applies to guests only, Experimental movie transcode that
> may slip to 0.2.1, protocol 2, legacy mode for v0.1 guests, no global PTT hotkey in beta, first-run
> headphones/speakers prompt with AEC on). Implementation starts after v0.1.0-beta is tagged.

## 0. TL;DR

| Question | Decision |
|---|---|
| Topology | **Host-as-relay (SFU-style forwarding, no re-encode).** Star stays as today: guests connect only to the host. Receivers subscribe per stream; host enforces policy by dropping. Full mesh rejected. |
| Transport | One iroh/QUIC connection per guest. **Audio = QUIC datagrams** (1 Opus packet each). **Video = one unidirectional stream per frame** with sender-side deadline. Control/policy = existing bidi control stream (append-only v2 messages). Movie ranges = low-priority bidi streams, paced. |
| QoS | control > voice > movie-when-guest-buffer-low > webcam > movie prefetch. Datagrams are written before stream frames inside noq packets (verified in source). Host paces movie sends; BBR3 evaluated for the A/V connection. |
| Audio | cpal capture -> **sonora** (pure-Rust WebRTC AEC3 + NS + AGC2, BSD-3) -> **earshot** VAD -> **ropus** (pure-Rust Opus, BSD-3) 48 kHz mono 24 kbps VOIP, FEC+DTX. Decode -> adaptive jitter buffer (reuses WSOLA stretcher) -> per-participant gain mix **inside the output callback** via a new aux ring (not through the movie's 250 ms ring). AEC reference = final mix tap. |
| Video | **VP8 (libvpx) baseline** via FFmpeg encoder, 360p15 ~250 kbps default, tiers 180p/360p/540p. Capture with **nokhwa** behind our own trait in a new `forbid(unsafe)` crate, MJPEG decoded by zune-jpeg. Decoders: **FFmpeg native VP8 in a sandboxed RT worker** (extension of `--decoderd`). HW H.264/VP9/AV1 are later capability-negotiated options. |
| Render | New multi-surface path in `kinora-render` (today the iced pipeline is a singleton, so N tiles cannot share it). Tiles are an app-level custom iced widget. |
| Host controls | Room policy (lock, allow cam, allow mic, cam quality cap, movie stream mode) enforced on the host, mirrored to clients. Movie cap = **shared live transcode session on the host with HW encoders only** (Experimental), default stays "Original". |
| Compat | New ALPN `kinora/together/2`; host also accepts `/1` and serves v1 guests in **legacy mode (movie+sync+chat, no A/V)**. v2 guest to v1 host shows a clear banner. |
| New deps | `ropus`, `sonora`, `earshot`, `nokhwa` (+ optional `nnnoiseless`, `noq-proto`). All permissive. No C deps added to the Rust build (no cmake). macOS FFmpeg build gains `--enable-libvpx` (BSD). |
| Waves | W0 contract -> (W1 protocol/relay/policy, W2 voice, W3 video, W4 UI) in parallel -> W3b sandbox + W5 movie transcode -> W6 integration/perf/tests. |

## 1. What exists today (and what that implies)

Facts read from the code at `506bf19`:

1. `kinora-together`: star topology. Guests dial the host ticket only (`GuestSession::connect`, ALPN `kinora/together/1`, frame
   version byte `1`). One bidi **control stream** (postcard, 64 KiB cap) plus up to `MAX_ACTIVE_RANGES = 8` bidi **range streams**.
   `MAX_PEERS = 16`. Guests have `max_concurrent_*_streams = 0` (uni and bidi) and the host `uni = 0`, so **uni streams and
   datagram tuning must be enabled** for v2.
2. There are **no display names** on the wire (UI shows `PeerId::short()`), and endpoints are **ephemeral** (new key per session),
   so "remember per friend" cannot survive sessions without a persistent identity. Chat has no author field toward guests.
3. `RangeLimiter` caps a guest at 32 MiB/s (256 Mbit/s), i.e. effectively unpaced. With QUIC's default **Cubic** and a 1 MiB
   datagram send buffer, a movie transfer will build a deep bottleneck queue and ruin voice latency unless we pace it.
4. `kinora-audio`: the output callback owns a 250 ms SPSC ring fed by the decoder (`OutputEngine::render`). Voice cannot go
   through that ring (latency budget is < 250 ms mouth-to-ear in total). It needs an **aux input mixed in the callback**.
   No input (capture) path exists. `kinora-audio` is `forbid(unsafe_code)`.
5. `kinora-render`: `VideoPipeline` is stored once in iced's pipeline storage and wraps **one** `VideoRenderer`. N shader widgets
   would overwrite each other. I420 and RGBA are already supported formats; the YUV shader can be reused.
6. Decoder sandbox: `kinora --decoderd` handles one source per worker (local file, URL, or `open_reader`). Frames go through
   shared-memory slots; control is postcard. There is a warm spare (+39 MB RSS). Spawning one worker per remote camera would
   cost 7 x 30-40 MB, so an RT multi-stream mode is required.
7. FFmpeg: Windows/Linux = BtbN `lgpl-shared` (verified from BtbN's build scripts: `x264`/`x265`/`xvid` are disabled for `lgpl*`;
   **libvpx, libaom, SVT-AV1, openh264, libopus, NVENC (ffnvcodec), AMF, oneVPL/QSV, VAAPI scripts are enabled**). **macOS** is
   built from source with `--disable-autodetect` and **no external codec libraries**, so it has no libvpx/libopus today; it does have
   `--enable-videotoolbox`. Note: BtbN's lgpl variants pass `--enable-version3`, so those binaries are LGPL-3.0, while
   `THIRD_PARTY_NOTICES.md` says LGPL-2.1-or-later for all platforms. Fix the notice wording in W6.
8. Wire numbering: the **Together** wire is currently **v1** (`protocol::VERSION = 1`). HANDOFF's "wire v3" refers to the decoder
   sandbox wire. This design makes Together **protocol 2** (ALPN `kinora/together/2`). If the owner wants the label "v4" for
   marketing, it is only a constant; see decision D9.
9. Existing keys (HANDOFF §7 + code): Space, arrows, Shift+arrows, Esc, F, M, Ctrl/Cmd+T (pin), `,` `.`, `[` `]` `\`, `-` `=`,
   Z, X, V, B, N, P, L, S, PgUp/PgDn, Shift+PgUp/PgDn, Ctrl+Left/Right, Ctrl+U, Tab. Branch `keybinds` currently has no commits
   beyond main, so the Action registry is not available yet; this doc defines ids and defaults to be registered when it lands.

## 2. Numbered decisions

| # | Decision | Why (short) |
|---|---|---|
| 1 | Host-as-relay SFU, no mesh | Fits the existing star, one NAT traversal per guest, host can enforce lock/policy/rate, no peer-to-peer introductions or authz. Costs host upload (math in §3), mitigated by tiers + subscriptions. |
| 2 | Audio on QUIC datagrams | Loss is better handled by Opus FEC/PLC than by retransmit; datagrams are written before stream data in noq (`populate_packet`: DATAGRAM before STREAM). |
| 3 | Video frame = one uni stream | QUIC does loss recovery and flow control; no custom NACK/FEC/fragmentation code; per-frame RESET when stale; stream priority works. |
| 4 | Pure-Rust audio stack (ropus + sonora + earshot) | No cmake/C++ on 3 OS CI, memory-safer, BSD-3. Fallback: cargo feature for C libopus. |
| 5 | VP8/libvpx baseline, codec id in stream header | Patent-clean BSD codec, available in BtbN builds, trivially cheap decode, realtime-friendly. Others negotiated later. |
| 6 | nokhwa behind `CameraSource` trait in new `kinora-capture` (`forbid(unsafe_code)`) | Keeps `unsafe` policy intact; replaceable by per-OS backends if it disappoints (see risk R3). |
| 7 | Remote video decoded in sandboxed RT worker; Opus decoded in-process (pure Rust) | Extends §4 of ARCHITECTURE; Opus is memory-safe-ish Rust with fuzzing; FFmpeg C decoders are the real attack surface. |
| 8 | Voice mixed inside the output callback via aux ring | Keeps voice latency independent of the 250 ms movie ring; movie DSP (EQ, night mode) does not colour voices. |
| 9 | AEC reference = tap of the final device mix | Movie + voices are both what the mic hears. |
| 10 | Policy lives on the host; clients honour it and the host drops violations | Requirement 5. Policy is versioned by `epoch`. |
| 11 | Protocol 2 is append-only on top of v1 enum + new ALPN; v1 guests get legacy mode | Graceful both ways at low cost. |
| 12 | Movie cap via one shared live transcode on the host (HW encoders), Experimental in beta | Only O(1) encode per room; keeps Original mode untouched. |
| 13 | Camera is never captured until the user turns it on; mic device opens only when "armed" | Privacy. |

## 3. Topology, bandwidth, QoS

### 3.1 Options compared

| | Full mesh | **Host relay (chosen)** | Hybrid (host relay + direct guest links) |
|---|---|---|---|
| Connections for 8 people | 28 | 7 | 7 + up to 21 |
| NAT traversal failures | any of 21 guest pairs may fall back to relay | only guest-host (already needed) | both |
| Host upload (A/V only, 8 ppl, Std tier) | ~2.2 Mbps | ~15 Mbps worst, ~14 avg | ~2.2 Mbps |
| Guest upload | 2.2 Mbps (7 copies) | 0.32 Mbps | 0.32-2.2 |
| Lock / A-V disable enforcement | not enforceable (guests can ignore) | enforced by drop | partial |
| New protocol work | peer introductions, authz, per-pair clock sync | forwarding + subscriptions | both |
| Decision | no | **yes** | keep door open: `MediaRoute` abstraction in W1 |

### 3.2 Bandwidth model (per direction, including ~6% QUIC/UDP/IP overhead)

Assumptions: voice Opus 24 kbps (60 B/20 ms) -> **~48 kbps on the wire per active talker** (61 B of headers per datagram), DTX
makes silence ~1.5 kbps; talk duty cycle ~25% average, 100% worst case. Webcam tiers (VP8, 15 fps unless stated):

| Tier | Resolution | Target bitrate | Wire (x1.07) |
|---|---|---|---|
| Low | 320x180 @15 | 100 kbps | 107 kbps |
| Standard (default <= 5 ppl) | 640x360 @15 | 250 kbps | 268 kbps |
| High (host opt-in) | 960x540 @24 | 600 kbps | 640 kbps |

Eight participants (host + 7 guests), each camera on, forwarded to every other participant:

| Peer | Standard tier | **Auto tier (Low at 6-8 ppl)** |
|---|---|---|
| Guest up | cam 268 + voice 13..48 = **0.28-0.32 Mbps** | 0.12-0.16 Mbps |
| Guest down | 7 x 268 + voice 91..336 = **1.97-2.2 Mbps** | 0.84-1.1 Mbps |
| Host down | 7 x (cam+voice) = 1.97-2.2 Mbps | 0.84-1.1 Mbps |
| **Host up (A/V)** | 7 guests x (6 other guests + host cam) streams = **13.8-15.4 Mbps** | **5.9-6.6 Mbps** |
| Mesh, any peer up/down | 2.2 / 2.2 Mbps | 1.1 / 1.1 |

Four people at Standard: host up = 3 x (3 x 268 + voice) ~ 2.9 Mbps. Two people: ~0.3 Mbps each way.

Rules that keep the host viable:

1. **Auto tier by room size** (host can override): <= 3 -> Standard (High allowed), 4-5 -> Standard capped at 180 kbps, 6-8 -> Low.
2. **Receiver subscriptions** (`Subscribe`): a hidden tile (per-viewer "hide camera"), a collapsed tile, or a minimized window
   subscribes to audio-only. Volume 0% also unsubscribes that voice.
3. **Voice-activity gating**: DTX means non-talkers cost almost nothing.
4. The host UI shows the room's **projected A/V upload** and warns when it exceeds the user-entered or measured upload
   (reuses `bandwidth.rs`, which today only checks the movie).
5. The movie dominates anyway: Original mode = N guests x media bitrate (e.g. 7 x 8 Mbps = 56 Mbps). The room panel must say
   so and suggest "Everyone has the file" (sync-only) or the capped stream (§9).

### 3.3 QoS on one connection

Priorities are strict inside noq (`SendStream::set_priority`) and datagrams are emitted before streams. Because CWND is shared,
the host also **paces** movie sends (replace the unpaced 32 MiB/s `RangeLimiter`).

| Class | Carrier | Priority | Notes |
|---|---|---|---|
| Control, policy, sync, chat | control bidi stream | 100 | tiny |
| Voice | datagram | before all streams | send buffer shrunk 1 MiB -> 16 KiB, drop-oldest |
| Movie, guest buffer **below 6 s** ("urgent") | range streams | 20 | guest sets an `urgent` flag in `Range` (new v2 field) |
| Webcam keyframe | uni stream | 15 | |
| Webcam delta | uni stream | 10 | RESET if not sent within 250 ms |
| Movie prefetch (buffer healthy) | range streams | 0 | paced to <= max(2 x media bitrate, 8 Mbps) per guest |

Governor on the host (per guest, from `ConnectionQuality.download_bps` and RTT): if throughput < movie x 1.2 + A/V budget, **video is
dropped first**, then the room tier is lowered for that guest, voice last. Voice-only fallback is automatic when path is relayed
with RTT > 300 ms (shown as a chip "Audio only: connection too slow").

Congestion control: noq default is Cubic (loss-based, bufferbloat prone). `noq-proto` ships **Bbr3**, but iroh 1.5 re-exports
only the `Controller`/`ControllerFactory` traits, not the implementation, so W1 spike: depend on `noq-proto` at the exact version
iroh pins and install `Bbr3Config` through `QuicTransportConfig::congestion_controller_factory`. Acceptance test in §12 decides
between Cubic+pacing and BBR3. A separate second QUIC connection for A/V was considered and **rejected** (shares the same
bottleneck queue; costs a second handshake and approval).

NAT/relay: unchanged iroh behaviour. Datagrams and uni streams work over relay paths (higher RTT). Payload cap per datagram =
`min(conn.max_datagram_size(), 1000)`. When `Route` flips to relay, show the existing quality chip; the governor handles the rest.

## 4. Protocol 2

ALPN `kinora/together/2`. Frame envelope unchanged (`u32 len | version byte | postcard`), version byte = 2. The enum **appends**
variants after v1's, so v1 discriminants keep their meaning and a v2 host can serve a v1 guest by only emitting v1 variants with
version byte 1.

Handshake negotiation: guest uses `connect_with_opts` with `ALPN=/2` and `additional_alpns=[/1]` (API present in iroh 1.5);
host `alpns([/2, /1])`; `connection.alpn()` selects the dialect.

New control messages (host <-> guest unless noted):

| Message | Direction | Fields / notes |
|---|---|---|
| `JoinRequest` (extended) | G->H | `profile{name<=32 chars, color}`, `client_version`, `features` bitset, `local_file` |
| `JoinReject{reason}` | H->G | `Declined`, **`Locked`**, `Full`, `Kicked`, `Incompatible` |
| `JoinAccept` (extended) | H->G | `participant_id: u8`, `RoomState`, `Roster` |
| `RoomState` | H->G | `epoch`, `locked`, `allow_cam`, `allow_mic`, `cam_cap`, `movie_stream`, `anyone_controls` |
| `RosterDelta` | H->G | joined/left/updated `Participant{id, name, role, mic, cam, route_quality}` |
| `MyMedia{mic, cam}` | G->H | `mic: Off/Muted/Live`, `cam: Off/On`; host rebroadcasts via `RosterDelta` |
| `PeerPolicy{id, allow_cam, allow_mic, cam_cap}` | H->G | per-participant overrides; target applies it |
| `Subscribe{items}` | G->H | `(participant, kind, wanted)` replacing previous set |
| `KeyframeRequest{participant}` | G->H->sender | rate-limited to 1/s per stream |
| `Kick` / `Closed{reason}` | H->G | host closes connection with code |
| `Chat`/`Reaction` | author id added in v2 | |
| `Range` (v2) | G->H | adds `urgent: bool` (v1 form still accepted on v1 connections) |

Media plane (not in the control stream):

* **Audio datagram**: `[0x01][sender u8 (host stamps it)][seq u16][ts_20ms u32 host-time][flags: vad|dtx|fec][opus ...]`, <= 200 B.
* **Video frame stream** (uni, opened by sender, host re-opens to each subscriber): header `{0x02, sender, frame_no u32,
  capture_ts_us (host clock), codec u8, flags(keyframe), width u16, height u16, len u32}` then payload (<= 256 KiB, <= 1280x720).
* The host never parses payloads; it validates header fields, sender id (= authenticated connection), size, rate, and policy.

Versioning and compat:

| Pair | Result |
|---|---|
| v2 guest, v2 host | full feature set |
| v1 guest, v2 host | accepted on `/1`, **legacy mode**: movie, sync, chat; host UI badge "Alex: older Kinora, no voice/video"; if room is locked, `JoinReject` (v1 understands it) |
| v2 guest, v1 host | connects on `/1`; guest sees banner "Host runs an older Kinora; voice and video are unavailable" and A/V buttons are disabled with that explanation |
| Features unknown to a peer | ignored via `features` bitset |

## 5. Audio

### 5.1 Pipeline

```
mic (cpal input, device rate/ch) -> to 48k mono (rubato) -> 10 ms frames
   -> sonora APM: high-pass, AEC3 (render ref = output tap), NS, AGC2        [capture thread, normal priority]
   -> earshot VAD (16 kHz, 16 ms) -> gate: open mic / voice-activity / PTT / mute
   -> ropus encode 20 ms, 24 kbps VOIP, FEC on (packet_loss_perc adaptive 5-15), DTX on, complexity 5
   -> datagram (seq, host-time ts, vad bit)

receive datagram -> per-sender jitter buffer (reorder by seq, adaptive target 40-200 ms)
   -> ropus decode (PLC on gap, FEC when next packet present) -> per-sender gain (0..200%)
   -> mixer thread (10 ms tick) -> device-rate stereo ring -> aux input of OutputEngine::render
   -> sum with movie after DSP chain, soft limiter -> device
                                                  \-> render tap (mono, 48k) -> AEC reference
```

Jitter buffer: NetEQ-lite. Target delay = clamp(p95 inter-arrival jitter + 20 ms, 40, 200); play-out adaptation by
**WSOLA accelerate/decelerate** using the existing `kinora-audio` `TimeStretcher` (no hard drops, covers capture/playback clock
drift of +-50 ppm). Reordering window 5 packets. PLC = Opus PLC; two consecutive losses -> fade to comfort noise. Unit-testable with a
seeded `SimLink`.

Speaking indicators: sender sets `vad` in the flags (from earshot, 16 ms hop); receivers smooth with 120 ms attack / 300 ms release
and also compute RMS from decoded PCM as a fallback. Local self indicator uses the post-APM level.

### 5.2 Crate evaluation (spikes run in a scratch crate, 2026-12-03)

| Need | Candidate | Licence | Verdict |
|---|---|---|---|
| Opus | **`ropus` 0.12.18** pure-Rust port of libopus (bit-exact claims, 12 `unsafe` get_unchecked macros, deps: `wide`) | BSD-3 | **chosen**. Young (21k downloads): mitigate with differential tests against FFmpeg's libopus (BtbN has it) in CI, fuzzing |
| Opus | `opus-rs` 0.1.42 pure Rust, ~2x faster encode in my spike, but ~286 `unsafe` mentions | BSD-3 | second choice behind the `VoiceCodec` trait |
| Opus | `opus` 0.4.0 (-> `opusic-sys`, builds libopus with **cmake**: failed in my spike, no cmake installed) | MIT/Apache + BSD-3 | rejected for default; cargo feature `libopus` later if wanted |
| Opus | `audiopus`/`audiopus_sys` | ISC (stale since 2021) | rejected |
| Opus | FFmpeg native `opus` encoder / `libopus` wrapper | LGPL / BSD-3 | native encoder is flagged experimental; `libopus` is in BtbN but **not** in the macOS source build. Rejected as the codec path; BtbN `libopus` is used only for CI differential tests |
| AEC/NS/AGC | **`sonora` 0.3.0** (pure-Rust port of WebRTC APM: AEC3, NS, AGC2, HPF; 1.6M downloads) | BSD-3 | **chosen** |
| AEC/NS/AGC | `webrtc-audio-processing` 2.1.0 (C++ wrapper, meson/bundled build) | WebRTC BSD-style ("non-standard" on crates.io) | rejected (C++ toolchain on Windows) |
| AEC | `aec3` 0.4.0 / `sonora-aec3` | MIT OR BSD-3 / BSD-3 | `sonora` already includes AEC3 |
| NS (optional strong) | `nnnoiseless` 0.5.2 (RNNoise port) with `default-features = false` | BSD-3 (pulls `anymap3` BlueOak-1.0.0 via `easyfft`: **add `BlueOak-1.0.0` to `deny.toml`**) | optional "Enhanced noise suppression", off by default |
| VAD | **`earshot` 2.0.0** pure Rust, 16 ms frames | MIT/Apache | **chosen** |

Measured in the spike (release build, 8-thread machine under **load average ~33**, so treat as upper bounds; share of one core):

| Item | Result |
|---|---|
| ropus encode, 20 ms @48k mono 24 kbps VOIP + FEC | 7.1% |
| opus-rs encode, same | 3.6% |
| ropus decode / opus-rs decode | 0.7% / 1.0% |
| sonora AEC3 + NS + AGC2 capture + render | 7.3% + 0.9% |
| earshot VAD | 0.07% |
| nnnoiseless | 2.2% |
| Binary: all five crates in a trivial non-LTO test binary | 4.1 MiB stripped (upper bound; expect +1-2 MiB in the LTO release exe, budget <= +2.5 MiB over today's 16.7 MiB) |
| `cargo deny check licenses` with Kinora's `deny.toml` | all pass except `BlueOak-1.0.0` (nnnoiseless path only) |

### 5.3 Echo cancellation with movie playback (hard problem)

* The mic hears speakers = movie + friends. Reference is the **final device mix** (post movie DSP, post voice mix), mono-downmixed,
  resampled to 48 kHz on the voice thread (never in the callback), delivered through an SPSC ring from the callback.
* Delay hint to AEC3 = output latency (`EngineHandle::latency`) + capture latency; AEC3 refines. Reference is silence while the movie is paused.
* AEC is **on by default**, but we cannot promise perfect cancellation with 5.1 downmixes and loud explosions. First-run mini-wizard when
  enabling the mic: "Headphones -> open mic" or "Speakers -> push-to-talk" (PTT avoids movie dialogue triggering VAD and leaking).
* Residual risk noted as R2 with test fixture (§12): play movie-like audio + known speech, measure ERLE and speech preservation.
* Bluetooth: opening the mic on a headset can force HFP and drop output quality/sample-rate; show hint "Use a separate microphone for best
  movie sound" when the input and output devices share a Bluetooth name (R8).

### 5.4 Controls and mixing

| Feature | Spec |
|---|---|
| Mic states | **Off** (device closed), **Muted** (device open for instant unmute/PTT/AEC warm-up, frames discarded before any network), **Live**. OS indicator stays on in Muted; UI says so. |
| Modes | Open mic / Voice activation (earshot, hang 400 ms) / Push-to-talk (hold) |
| PTT | key press and release events (new subscription for key release); works only while the Kinora window is focused in beta (D11); 80 ms release tail |
| Per-participant volume | 0-200% (default 100%), "Mute for me", persisted for the session |
| Master | "Voice volume" slider separate from movie volume; Deafen = mute all remote voices |
| Ducking | optional movie -4 dB while others speak (150 ms attack, 600 ms release), **off by default** |
| Quality | 24 kbps (voice), host cap 16-32 kbps; stereo not used |

## 6. Video

### 6.1 Capture

`kinora-capture` (new, `#![forbid(unsafe_code)]`): trait `CameraSource { devices(), open(device, preferred_mode), frames() -> Receiver<RawFrame> }`.

| Option | Licence | Backends | Notes |
|---|---|---|---|
| **nokhwa 0.10.11**, `default-features = false, features = ["input-native"]` | Apache-2.0 | Windows Media Foundation, macOS AVFoundation, Linux V4L2 (`v4l`, MIT) | ~39 normal-edge crates in my tree; Linux binding generation uses bindgen (libclang already required). **Disable `decoding`** (pulls mozjpeg): decode MJPEG ourselves with `zune-jpeg` (already a workspace dep). Concern: macOS binding uses the older `cocoa`/`objc` crates; maintenance cadence modest. |
| Own per-OS backends (`v4l`, `objc2-av-foundation`, `windows` MF) | MIT/Apache | same | needs `unsafe` in a new crate: only if owner extends the unsafe policy (D2) |
| FFmpeg `avdevice` (dshow, avfoundation, v4l2) | LGPL | | BtbN/macOS builds do not guarantee avdevice inputs; not sandbox-friendly; rejected |
| PipeWire camera portal (`ashpd`, MIT) | | Linux Flatpak/Snap | later; AppImage/tar.gz use direct V4L2 today |

Frame path: raw (MJPEG / YUYV / NV12) -> I420 -> scale to the active tier (`fast_image_resize` or swscale) -> self-view texture (raw frame,
before encode) and encoder. Capture requests 640x480/1280x720 and downsizes; the capture thread drops frames when the encoder lags
(no queue growth). Default 15 fps; 24 fps only in High tier.

### 6.2 Permissions

| OS | What is needed | UX |
|---|---|---|
| macOS | `packaging/macos/Info.plist`: `NSCameraUsageDescription`, `NSMicrophoneUsageDescription` (strings: "Kinora uses your camera/microphone only while you have them turned on in Watch Together."). Hardened-runtime/notarized builds need entitlements `com.apple.security.device.camera` and `com.apple.security.device.audio-input` (add an entitlements plist to `build-macos.sh`; today it is ad-hoc signed). | System prompt on first use; if denied, in-app panel with deep link `x-apple.systempreferences:com.apple.preference.security?Privacy_Camera` / `Privacy_Microphone` |
| Windows | Settings -> Privacy -> Camera / Microphone ("let desktop apps access"). MSMF returns access-denied; cpal returns silence | panel with `ms-settings:privacy-webcam` / `ms-settings:privacy-microphone`; detect "1 s of exact zeros" as likely-blocked mic |
| Linux | `/dev/video*` needs `video` group (rare issue); Flatpak would need the Camera portal | clear error text with the device path |
| All | Nothing is opened until the user presses Camera/Mic. First enable shows a **self-preview sheet** ("This is what others will see. [Turn on]") |

### 6.3 Codec choice

Measured on this machine with the system FFmpeg (same libvpx/SVT code as BtbN; machine under load ~33, 640x360 @15, 90 frames of noisy
synthetic content, 1 thread, includes ~0.2-0.3 s FFmpeg start-up; **upper bounds, re-measure unloaded in W3**):

| Codec | Encode user-CPU (90 frames) | Achieved bitrate (target 300) | Decode user-CPU |
|---|---|---|---|
| VP8 libvpx rt cpu-used 8 | 1.49 s | 325 kbps | 0.31 s |
| VP9 libvpx rt cpu-used 8 | 1.78 s | 510 kbps | 0.44 s |
| AV1 SVT-AV1 preset 11 | 1.81 s | 295 kbps | 0.38 s |

| Codec | In BtbN LGPL | In macOS source build | Licence/patents | Verdict |
|---|---|---|---|---|
| **VP8 (libvpx)** | yes (Win/Linux x64, not winarm64) | **no, add `--enable-libvpx`** (build libvpx BSD-3 statically in CI) | BSD + royalty-free grant | **baseline, mandatory-to-decode and default encode** |
| VP9 (libvpx-vp9) | yes | with the same libvpx | same | later (SVC) |
| AV1 (SVT-AV1 / libaom) | yes | no | same | later; decode via dav1d/libaom wrapper |
| H.264 SW | **openh264 is present but its patent licence only covers Cisco's binary**; x264 is GPL -> impossible | | | not used |
| H.264/HEVC HW (VideoToolbox, `h264_mf`, NVENC, AMF, QSV, VAAPI) | yes except per-machine availability | VideoToolbox yes | OS-provided | optional sender codec, negotiated; poor at 100-250 kbps on some GPUs |
| rav1e pure Rust | n/a | | BSD-2 | too slow for realtime multi-core budget; rejected |

Decoders (FFmpeg native `vp8`, `vp9`, `h264`) exist in every build, so any peer can *receive* whatever a capable peer sends.
Encoder choice is per sender: VP8 unless a `codecs` feature bit says everyone in the room can decode something better.
Settings: realtime deadline, `cpu-used 8`, `error-resilient`, `-g 75` (5 s keyframes) + `KeyframeRequest`, CBR-ish with a small VBV
(`bufsize` = 0.5 s), 2 threads max. Simulcast and temporal layers are **out of scope for beta** (FFmpeg's libvpx wrapper does not expose
per-packet temporal-layer ids; the host can only switch tiers, which restarts the encoder with a keyframe).

Pre-publish pins: the macOS build change, BtbN pin to a dated release (the `latest` rolling tag already noted in RELEASING.md), and a CI
check that runs `ffmpeg -encoders | grep libvpx` on each platform's artifact (I could not execute the BtbN binaries here without
downloading them; the conclusion above is from BtbN's own build scripts).

### 6.4 Rendering tiles

* `kinora-render`: split `VideoRenderer` into shared `YuvPipelines` (pipeline, layout, sampler, dummy) and per-surface `Surface`
  (params buffer, textures, bind group). A new `TileProgram`/`TilePrimitive` carries `tile_id` and the pipeline stores `HashMap<TileId, Surface>`
  with `trim()` eviction of tiles not prepared this frame. Mirror flag (self view), `cover` vs `contain`, corner radius, and an
  `opacity` multiplier for fades.
* Decoded frames arrive as `Arc<VideoFrame>` (I420) from the RT worker; upload only when the serial changes (existing pattern).
  7 tiles x 15 fps x 346 KB ~ 36 MB/s of GPU upload, negligible.
* Avatars (initial on stable colour) are plain iced widgets drawn instead of the shader when the cam is off or the tile is collapsed.

## 7. Security and privacy

| Topic | Design |
|---|---|
| Remote video decoding | New **RT mode of `kinora --decoderd`**: one extra worker hosting up to 7 VP8 decoders. Parent pushes length-prefixed packets (postcard control + payload), worker returns I420 frames through the existing shared-memory slots (slot namespace per stream, bounded to 4 each). Same seccomp/Landlock/job/`sandbox_init` profile as the local-file profile (no sockets, no files). Validation: max 1280x720, <= 256 KiB packets, <= 8 streams, memory cap from existing limits, frame dimensions from the worker re-validated by the parent exactly like movie frames. Worker crash => tiles show "camera interrupted", worker restarts, `KeyframeRequest`s are sent. `KINORA_NO_SANDBOX=1` keeps in-process decode for debugging only. |
| Opus decoding | In-process pure Rust (`ropus`), 1275 B packet cap, `cargo-fuzz` target for packet decode, and a differential test against FFmpeg libopus in CI. Option D4b: move to the RT worker later. |
| Host relay | Treats media as opaque. Validates header, sender id = connection identity, size, rate (token buckets: audio 64 kbps burst, video = cap x 1.5), stream count (1 cam, 1 mic per peer), and policy; fuzz target for headers and reassembly. |
| Indicators | A persistent "Camera on" / "Mic live" pill (red dot + text, not colour-only) in the transport bar, in the title scrim, and in Mini/PiP hover chrome; also on self tile ("LIVE"). OS-level indicators remain the authority. |
| Nothing captured by default | Camera/mic start Off every session; joining a room never auto-enables; shortcuts can only *turn on* a device that was armed through the UI in the current session. |
| Lock | `locked = true` makes the host reject new `JoinRequest`s immediately with `Locked` and **without prompting the host**; existing guests stay; unlocking is instant. Reconnect of an already-admitted peer id within 60 s is allowed (network blips). |
| Policy | `allow_cam=false` / `allow_mic=false`: host sends `RoomState`, drops any offending frames/datagrams, resets offending streams, and sets the sender's `Roster` state to Off; clients stop devices immediately and show "Host turned off cameras". Applies to guests; the host's own devices are separate (D7). Per-participant overrides via `PeerPolicy`. |
| Kick | Host closes the connection (`Kicked`) and bans the endpoint id for the session. Endpoint ids are ephemeral so it is a courtesy not a ban (stated in the UI). |
| Display names | Sanitised (no control chars, <= 32 chars), rendered as plain text. |
| Privacy of per-friend settings | Session-only in beta (no persistent identity, D6). |
| Compat | v1 guests receive neither A/V nor policy; they cannot be exposed to camera data. |

## 8. Host controls

| Control | Scope | Mechanism |
|---|---|---|
| Lock room | room | `RoomState.locked` |
| Allow cameras / microphones | room (guests) and per participant | `RoomState`, `PeerPolicy` |
| Webcam quality cap | room tier (Low/Std/High, Auto by size) and per participant | `cam_cap`; senders clamp resolution+bitrate and restart encoder; host drops > 1.5x cap |
| Movie stream | room | `Original` or `Capped{max_height 480/720/1080, max_kbps}` |
| Guests control playback | room | `RoomState.anyone_controls` (off by default). A guest sends `PlaybackRequest(Play, Pause, Seek(abs_us) or Skip(delta_us))` only while the room state it holds says `true`. No host that predates the feature ever sets it, so an old host never receives the message; the guest also advertises feature bit `1<<2`, which the host requires. The host drops, without closing the connection, any request when the policy is off, from a removed or unknown peer, or beyond a burst of 5 and 5/s per guest; seeks are clamped to the movie. Accepted requests reach the host app as `HostUiEvent::PlaybackRequest`; the host player acts and the normal `Sync` moves everyone. Speed stays host-only. |
| Kick | participant | cheap, included |
| Mute a participant's mic / hide their camera for everyone | participant | `PeerPolicy` (same message) |

### 8.1 Movie resolution/bitrate cap (answering "does the host transcode?")

Today guests range-stream the original file, no re-encode (PRD §5). A cap necessarily means a transcode. Options considered:

| Option | Idea | Verdict |
|---|---|---|
| T1 live re-stream of what the host plays (decode -> encode) | one encode, trivial sync | loses guest seek/tracks/subtitles; mixes with host-local scaling |
| T2 progressive proxy file | guests keep full local controls | seeks beyond the frontier break; container index problems |
| T3 on-demand HLS inside sandbox | | the sandbox reader accepts one Read+Seek only |
| **TL shared live transcode session** | host runs **one** FFmpeg pipeline from the file (HW decode -> scale -> HW encode -> MPEG-TS/fMP4 chunks) following host playback; chunks go to all guests over reliable uni streams; guests open it as a **non-seekable live reader** in the sandbox; host seeks/tracks changes restart the session with a new epoch; subtitles sent as text events | **chosen** (Experimental in beta) |

Details: cost is O(1) in guest count; HW-only encoders (`h264_videotoolbox`, `h264_nvenc`, `h264_amf`, `h264_qsv`, `h264_vaapi`, `h264_mf`)
are probed at runtime with a 1-frame trial encode; **no SW fallback** except `libvpx` VP8 <= 480p; if none work the option is greyed with the reason.
HDR is tone-mapped by the host. Guests lose local seeking/tracks while capped (UI says "Host-controlled stream"). Start latency ~1-2 s, restart on host seek
~1-2 s. Host load: 1 extra decode + 1 encode (est. 15-35% of one core with HW assist at 1080p->720p; to be measured in W5). Fallback: on any error the room
reverts to Original with a toast. Sync-only guests (own the file) ignore the cap. The chunks use the QoS class "movie". This item can slip to 0.2.1 without blocking W1-W4/W6 (D8).

### 8.2 Owner revision 2026-12-03: per-viewer quality is a MUST for 0.2.0-beta

Owner: *"quality change is important as the viewer may have a slower internet in which case I'd like the viewer to
enjoy in lower quality."* This overrides D8 ("Experimental, may slip"): the movie quality ladder ships in 0.2.0-beta.

* **Who chooses:** each **viewer** picks their own quality from the player's quality chip: **Auto** (default) /
  Original / 1080p / 720p / 480p / 360p (tiers above the source resolution are hidden). The host can additionally set
  a room-wide **maximum** (e.g. cap everyone at 720p to protect the host's upload) and sees each viewer's tier in the roster.
* **Auto:** guest-side ABR from measured goodput + buffer level, never above the host cap. **Start right:** a joining
  guest first times a 64 KiB range read of the original; a fast link (>= 6 Mbit/s and >= 1.2x the file's bitrate)
  opens the original as before (zero-transcode path, full local seek/tracks), anything slower starts directly on the
  highest tier whose bitrate is < 70 % of the measured rate (never the original first) and holds the first picture
  until the host reaches it. **React fast:** the link is judged by the rate of the fragment in flight and by the
  arrival rate over the last ~2 s, not by the per-fragment average; when the current tier cannot be carried, Auto
  jumps straight to the tier that fits (no stepping) after 0 s (buffer < 3 s), 0.6 s (< 8 s) or 2 s (more), the
  replacement is fetched ahead of the old tier's prefetch and takes over once it has a few fragments in hand (the
  old tier's buffer pays for the wait). **Climbing:** after joining the ladder goes straight to the tier the link
  carries after 4 s with >= 6 s buffered; a step down that follows a falling estimate (a collapse) goes to the
  lowest tier and keeps that quick climb, any other step down ends it (then one tier per 20 s of healthy buffer).
  Going up needs extra headroom so a link that only just carries a tier does not flap. **Original:** its read-ahead
  cache says nothing about the link (it jitters between empty and full), so it counts only when range reads are
  piling up unanswered. **Landing:** the replacement's keyframe boundary is the playhead plus the time the last
  replacements took to arrive (so it lands ahead, not behind); fragments are requested one ahead of the last so a
  slow link is never idle for a round trip. **Voice first:** tiers a slow link plays (up to 1.2 Mbit/s) are sent at 2.2x
  their own bitrate instead of 8 Mbit/s, so the bottleneck queue stays short and voice is not held behind the movie.
* **How (extends TL):** the host runs **one transcode session per tier in use** (not per viewer), shared by all
  viewers on that tier, following host playback; at most **2 concurrent transcoded tiers** (configurable), further
  requests snap to the nearest active tier. Bitrate ladder (H.264 / VP9), video only: 1080p 5 / 3.5 Mbps, 720p 2.8 / 1.8,
  480p 0.9 / 0.8, 360p 0.45 / 0.45 Mbps; audio Opus 96 kbps stereo (so 360p is about 0.55 Mbit/s on the wire and the
  ladder fits a 1 Mbit/s link).
* **Encoders:** HW first (as TL). **Software fallback is required** so it works on every host: libvpx **VP9 realtime**
  (`-deadline realtime -cpu-used 8 -row-mt 1`, LGPL-safe, BSD) for 360p/480p always, 720p only when a 3 s trial
  encode runs >= 1.3x realtime on the host; otherwise that tier is greyed with the reason. Probe once per session.
* **Switching:** tier switches happen at the next keyframe (2 s GOP) without a visible stall: the guest keeps playing
  the old tier's buffer while the new tier's first segment arrives; sync anchor unchanged.
* **UX:** quality chip shows the active tier ("Auto · 480p"); a toast when Auto steps down ("Lower quality to keep
  playing smoothly"); the host roster shows a small tier badge per viewer; room settings have "Max quality for guests".
* **Tests:** ABR state machine unit tests with synthetic throughput traces; loopback test with a token-bucket
  throttled link (e.g. 1 Mbps) proving playback continues at 360p/480p with no stall > 500 ms after the first switch;
  CPU budget measured for 2 concurrent tiers (HW and SW) on the dev laptop.
* **Wave:** W5 is promoted from optional to required for the beta; it starts as soon as W1 (protocol) merges.

### 8.3 Owner revision 2026-12-03: device selection

Owner: *"User should be able to select mic and audio source."* Required in 0.2.0-beta, app-wide (not only in rooms):
* Settings → Audio: **Output device** (default "System default", follows OS default changes) and **Microphone**
  (input device) with a live level meter and "Test mic" loopback (hear yourself for 5 s, AEC off).
* In a room, the mic button's caret opens the same two pickers plus camera; hot-swap without leaving the room;
  device unplug falls back to system default with a toast. Choices persist in config by device name (+ stable id where
  the platform provides one).
* Owned by W2 (`kinora-audio` output device selection + input enumeration) with UI hooks in W4.

## 9. UI/UX spec

Design language (docs/design/DESIGN.md): few boxes, gradient scrims instead of cards, Manrope, Kinora Line icons (20 px in 36 px targets),
8 px grid, motion 120 ms hover / 200 ms panel, status never colour-only.

### 9.1 Controls bar (Cinema/Classic transport, right group, before the Watch Together button)

`[mic ▾] [camera ▾]` as two icon buttons, each with a small caret that opens the **device popover**:

* Microphone: input device list, level meter (live while popover open), mode (Open / Voice activation / Push-to-talk), "Echo cancellation" (Auto/On/Off), "Enhanced noise suppression".
* Speaker: output device list (reopens the output stream).
* Camera: device list, quality (Auto/Low/Std/High, clamped by host), "Mirror my view", self-preview thumbnail.
* PTT hint chip next to the mic when PTT mode is selected: "Hold T to talk" (fades after 5 s, reappears on hover).
* Tooltips include the shortcut. States: Off (outlined), Muted (slashed + text "Muted" in popover), Live (accent dot).

### 9.2 Roster panel (the existing 320 px Watch Together panel)

Rows: avatar/camera mini, name, **Host** label, mic/cam glyphs, signal bars (route + RTT), speaking dot; hover reveals volume mini-slider and `more`
(per-person menu, same as tile menu). Host-only footer: **Room settings** (gear). Panel closing is separate from ending the session (existing rule).

### 9.3 Room settings (host, inline sheet inside the panel, no modal)

Lock room (switch + one-line explanation) · Allow cameras · Allow microphones · Webcam quality (Auto/Low/Standard/High + projected host upload) ·
Movie stream (Original / 1080p / 720p / 480p + bitrate slider, "Experimental", disabled with reason if no encoder) · Participants list with
per-person camera/mic toggles and Remove. Changes apply instantly and are acknowledged by an `epoch` echo (small "Applied" tick).

### 9.4 Floating camera tiles

Each remote participant with a camera on, plus the self view, is a **tile**: a window-within-the-app, draggable and resizable over the **whole app area**
in every layout and in fullscreen. Implementation: one custom iced `advanced::Widget` (`TileLayer`) that lays out children at normalised rects, handles
drag/resize/z-order, and is stacked above video and chrome gradients but below menus/toasts. The logic lives in a pure module (`apps/kinora/src/tiles.rs`)
unit tested with no iced.

| Aspect | Spec |
|---|---|
| Shape | 16:9, 8 px radius, 1 px `text`@16% outline + soft shadow for separation over video. Cameras with other aspects are cover-cropped (setting: Fit). |
| Size | default 224x126 (<= 4 tiles) shrinking to 160x90 (5-8); min 120x68; max 60% of area width; "Spotlight" (double-click) = 70% area, again to restore. |
| Move/resize | drag anywhere on tile; edge/corner resize handles (8 px hit area, 12 px at corners) keep aspect; no title bar. |
| Snapping | to area edges (16 px inset) and to other tiles (8 px gap) within 12 px; hold Alt to disable; centre guides for the area. |
| Clamping | at least 40 px (or 25%) must stay on screen; area resizes keep normalised positions. |
| Z-order | click or drag raises; self view starts lowest; Esc never hides tiles. |
| Chrome overlap | tiles sit above control scrims; default placement avoids top 56 px and bottom 120 px (safe areas), user may place anywhere. |
| Auto-arrange | button in roster/tile menu + shortcut: presets cycle Dock-right (column), Dock-bottom (row), Grid-corner; for n tiles choose the largest width in 240..120 step 8 that fits within 45% of area width and 85% of height. |
| Collapse | tiles below 96 px or with camera off become **avatar chips** (disc with initial on a stable colour + name); "Collapse all" = voice-only mode; `H` toggles all tiles. |
| Speaking | 2 px accent ring with 120 ms fade plus bold name; muted mic badge (slashed mic), cam-off badge, lock badge when host disabled it, signal glyph on poor connection. |
| Name | bottom-left over a `scrim_bottom`-style gradient (28 px), tabular numerals where numeric. |
| Hover menu | `more` button top-right (120 ms reveal, keyboard focusable): volume slider 0-200% with readout (double-click resets), Mute for me, **Hide camera for me** (local only, unsubscribes video), Spotlight, Reset position; host: Limit camera quality, Disable camera/mic, Remove from room. |
| Self view | mirrored by default (toggle), "LIVE"/"You" label, optional hide (still sending), always shows a red dot while transmitting. |
| Persistence | per session in memory keyed by participant id (normalised rects); last preset and default width saved to `config.toml`; positions re-applied after reconnect within the session. |
| Keyboard | Tab focuses tiles; arrows move 16 px (Shift 64), `+`/`-` resize, Enter opens menu, Esc closes menu. |
| Accessibility | names, mic/cam state as text in accessible labels; no colour-only status. |

### 9.5 Layout behaviour

| Layout | Behaviour |
|---|---|
| Cinema | tiles over video; chrome scrims fade as today; tile menus still reveal on hover when chrome is hidden (cursor wake). |
| Classic | tiles can float over the video, transport bar and playlist (whole window content area). |
| Mini/PiP | no tiles (too small); on hover show a compact row of up to 3 speaking avatars and mic/cam state pills. |
| Fullscreen | identical to Cinema; area = monitor; positions normalised so they survive toggling. |
| Photos/Home | tiles hidden; voice continues; small "In a room" pill. |

### 9.6 Keyboard shortcuts (Action ids for the `keybinds` branch)

| Action id | Default | Notes / conflicts |
|---|---|---|
| `together.toggle_mic` | `Shift+M` | `M` stays playback mute; may only enable an armed mic |
| `together.toggle_cam` | `Shift+C` | may only enable an armed camera |
| `together.push_to_talk` | `T` (hold) | press+release binding; `Ctrl/Cmd+T` stays Pin |
| `together.toggle_tiles` | `H` | show/hide all tiles |
| `together.arrange_tiles` | `Shift+H` | cycle presets |
| `together.mute_all` | `Shift+D` | "deafen": mute all remote voices |
| `together.toggle_panel` | `W` | existing panel button |
| `together.spotlight` | unbound | |
All checked against HANDOFF §7 plus the code; none collide. The registry must support **key-release bindings** and "disabled while a text field has focus".

### 9.7 Icons to add (Kinora Line, 24x24, 1.75 px, `currentColor`)

`mic`, `mic-off`, `video`, `video-off`, `mic-ptt`, `headphones` (deafen), `lock`, `lock-open`, `users`, `user-x` (remove), `grid` (arrange), `eye`, `eye-off`,
`signal-1/2/3`, `crown` or text "Host" label, `flip` (mirror), `sliders` (quality), `spotlight`, plus matching entries in `SPRITE.html` and `icons.rs`.

## 10. Performance budget (targets, to be verified in W6)

Reference: mid laptop (4C/8T, iGPU), 8 participants, 360p15 (Low in auto tier at 6-8), voice, 1080p H.264 movie playing.

| Item | Budget |
|---|---|
| Extra CPU, whole A/V feature, 8 people | <= 40% of **one** core (~5% of 8 threads): encode <= 8%, 7 decodes <= 21%, AEC/NS <= 8%, Opus enc <= 4%, 7 Opus decodes <= 5% (active talkers only), mixer/net/UI glue <= 5% |
| Extra RAM | <= 150 MB (RT worker <= 70 MB, tiles/frames <= 40 MB, audio/jitter <= 10 MB, encoder <= 20 MB) |
| GPU | one extra tiny draw per tile; < 1% on iGPU |
| Binary | <= +2.5 MiB exe; FFmpeg libs unchanged on Win/Linux (+~1.5 MB libvpx on macOS) |
| Voice mouth-to-ear (good network, 50 ms RTT each leg) | **< 250 ms; target ~190 ms**: capture buffer 20 + AEC/NS 10 + Opus frame 20 + encode 3 + network 2 x 25 + relay 2 + jitter buffer 40-60 + decode 2 + mixer 10 + output ring/callback 20-30 |
| Video glass-to-glass | < 400 ms good network; lip-sync: video presented at the same play-out instant as that sender's audio (offset <= +-60 ms) using host-time timestamps |
| Voice under movie load | audio one-way jitter p95 < 40 ms with a saturating movie transfer on a 20 Mbps/20 ms/100 ms-buffer link |
| Tile drag | 60 fps, no allocation per mouse move beyond event messages; layer widget redraw limited to the moved region |
| Idle | 0% CPU when mic muted and no cameras (device closed or soft-muted without processing) |

## 11. Testing strategy

**Unit / property (no devices):**
1. `kinora-together`: v2 codec round-trips, malformed frames, discriminant stability vs v1 golden bytes, dialect negotiation, policy engine (lock rejects before prompting, allow_cam/mic drops, per-peer overrides, epoch ordering, token buckets), relay forwarding with subscription filtering, kick/ban, header fuzz target.
2. `kinora-voice`: jitter buffer (reorder, duplicates, loss, late arrival, drift +-100 ppm, bounded delay, monotonic output) using a seeded `SimLink` (loss/latency/jitter/reorder profiles); mixer (gain, clip/limit, many sources); VAD gate hang times; PTT state machine; APM wiring (reference alignment unit test with synthetic echo path: ERLE >= 20 dB after 3 s on a pure echo, speech preservation on double-talk); codec differential test vs FFmpeg libopus both directions.
3. `tiles.rs`: snap idempotence, clamp, arrange fits for n = 1..8 at many area sizes, normalised persistence across resizes, z-order, min/max, keyboard moves.
4. `kinora-capture`: fake camera (`KINORA_FAKE_CAMERA=pattern|bars|motion[:WxH@fps]`, frame counter + timestamp encoded as 16 luma blocks for latency/loss checks); permission-denied and device-lost paths via a mock backend.
5. `kinora-media` RT worker: protocol validation (oversize, bad stream ids, truncated VP8), crash/restart, memory caps; extends the `decoder_worker` harness.

**Loopback multi-instance (CI, no hardware):** extend `KINORA_TOGETHER_LOOPBACK` to host + 2 guests with `KINORA_FAKE_MIC=sine:440|sweep|speech.wav` (distinct tone per participant) and `KINORA_FAKE_CAMERA`. Debug stats (`KINORA_DEBUG_TOGETHER`) emit JSON: audio packets, PLC count, underruns, jitter target, video frames, freezes, glass-to-glass p50/p95. Assertions: each guest hears the *other* tones (Goertzel), no spurious tone from itself (echo), tile frame counters advance, lock/policy actions take effect within 1 s.

**Network impairment (Linux CI job with `tc netem`, sudo):** profiles good (20 ms), lossy (5% loss, 60+-20 ms), bad (15% loss, 150 ms), capped (3 Mbps). Pass: voice stays intelligible (PLC rate within bound, no gap > 200 ms in `good`/`lossy`), video freezes recover via keyframe within 3 s, **movie never stalls in `capped` while A/V active** (priority test), host governor drops video before voice. Deterministic complement: `SimLink` implements the same `MediaTransport` trait so most logic is tested without sockets.

**Fuzzing:** `rt_header`, `opus_packet`, `video_frame_reassembly`, `control_v2` (extends existing together fuzzing).

**Visual:** `KINORA_SCREENSHOT` with fake cams at 2, 4, 8 tiles in Cinema/Classic/Mini/fullscreen compared to comps added under `docs/design/comps/`.

**Manual matrix (W6):** OS (Win 11, macOS arm64, Ubuntu/Arch X11+Wayland) x devices (built-in cam, USB cam, OBS virtual cam, no camera, BT headset, USB mic, speakers vs headphones) x network (LAN, same NAT, CGNAT/relay, phone hotspot) x room size (2, 4, 8) x movie (1080p H.264, 4K HEVC) x layout (Cinema, Classic, Mini, fullscreen) + permission denied flows, device unplug, sleep/wake, host/guest crash/rejoin, v1<->v2 compatibility, locked room, policy toggles, movie capped on/off.

## 12. Implementation plan

Contract first (W0), then four parallel branches with disjoint file ownership, then follow-ups.

| Wave | Branch | Owner scope / files | New deps | Acceptance tests | Risks |
|---|---|---|---|---|---|
| **W0 contract** (orchestrator, ~0.5 d) | `tv2-contract` | `crates/kinora-core/src/rt.rs` (new, pure types: `ParticipantId`, `MediaKind`, `AudioPacket`, `VideoFrameHeader`, `MediaState`, `RoomPolicy`, `Tier`, `MediaTransport` trait, `SimLink`); this doc's constants; `deny.toml` BlueOak; spikes below | none | compiles; types serde round-trip | keep minimal |
| **W1 protocol, relay, policy, lock** | `tv2-protocol` | `crates/kinora-together/src/{protocol/,policy.rs,rt/,host.rs,guest.rs,service.rs,session.rs,lib.rs}`; tests in `crates/kinora-together/tests/`; fuzz dir | maybe `noq-proto` (exact iroh pin) for BBR3 | §11 items 1; two-process loopback: lock, policy, kick, v1<->v2 legacy; priority test: movie never stalls while A/V saturates; BBR3 vs Cubic result recorded | CC choice, relay of video streams, stream limits |
| **W2 voice** | `tv2-voice` | **new `crates/kinora-voice/`** (capture, APM, VAD, codec trait, jitter, mixer, fake mic, device enumeration); `crates/kinora-audio/src/{engine.rs,output.rs,lib.rs}` (aux input, render tap, output device selection, input enumeration) | `ropus`, `sonora`, `earshot`, (opt) `nnnoiseless` | §11 item 2; loopback sine test; CPU budget bench (`criterion`); AEC fixture; binary-size delta recorded | AEC with movie, Bluetooth, callback format changes |
| **W3 video capture/encode/decode** | `tv2-video` | **new `crates/kinora-capture/`**; `crates/kinora-media/src/rt/` (VP8 encoder, tier control, RT decode client) and `remote/` RT mode (in W3b); `.github/workflows/release.yml` macOS libvpx build step; `packaging/macos/Info.plist`+entitlements; `docs/BUILDING.md` | `nokhwa` (features `input-native`, no `decoding`) | fake camera -> encode -> decode round-trip PSNR; keyframe request flow; permission mock; macOS FFmpeg has `libvpx` encoder (CI check); 3-OS camera smoke checklist | nokhwa quality, libvpx on macOS, encoder CPU |
| **W3b sandbox RT worker** | `tv2-sandbox-rt` | `crates/kinora-media/src/remote/*` (RT worker mode, per-stream slots, policy), `apps/kinora/src/*decoderd*` glue | none | §11 item 5; crash/restart; sandbox escape tests (no sockets/files); memory cap | complexity of slot namespaces; gate for beta |
| **W4 UI** | `tv2-ui` | `apps/kinora/src/{tiles.rs, ui/tiles.rs, ui/together.rs, ui/devices.rs, app/together.rs, room.rs, icons.rs, config.rs, actions_together.rs}`; `crates/kinora-render/src/{lib.rs,widget.rs}` (multi-surface); `docs/design/icons/*.svg`, `SPRITE.html`; `crates/kinora-theme` tokens if needed | none | §11 items 3 and visual; works against **fake services** (`FakeRoom` with synthetic participants) so it does not wait for W1-W3; keyboard-only operation; 60 fps drag | custom widget complexity, render refactor |
| **W5 host movie quality** | `tv2-transcode` | `crates/kinora-media/src/transcode.rs` + live-reader mode in `remote/reader.rs`; `crates/kinora-together/src/rt/movie.rs` (after W1 merges); UI sheet section | none (FFmpeg HW encoders) | HW probe tests; session restart on seek; capped stream plays for 2 guests; revert-on-error | HW availability, A/V sync, **can slip to 0.2.1** |
| **W6 integration, perf, tests, release** | `tv2-integrate` | wiring in `apps/kinora/src/app.rs`, `app/together.rs`; CI netem job; docs (`HANDOFF`, `PERF`, website copy), `THIRD_PARTY_NOTICES.md` (ropus, sonora, earshot, nokhwa, libvpx; LGPL wording), CHANGELOG | none | §10 budgets measured; §11 loopback and netem green; manual matrix executed; beta tag | late integration surprises |

Parallelism: after W0, **W1, W2, W3, W4 run concurrently** (2-4 agents). Conflicts avoided because: W1 owns `kinora-together`; W2 owns `kinora-voice` and
`kinora-audio`; W3 owns `kinora-capture`, `kinora-media/src/rt`, packaging/CI; W4 owns `apps/kinora` and `kinora-render`; shared types live in W0's `kinora-core::rt`.
W3b starts when W3's RT trait exists; W5 after W1; W6 last.

Pre-wave spikes (each <= 1 day, recorded in `docs/TOGETHER_V2.md` appendix or HANDOFF): (S1) nokhwa on Win/macOS/Linux with a real camera, NV12 vs MJPEG,
latency; (S2) BBR3 via `noq-proto` under a saturating movie transfer; (S3) libvpx in the macOS FFmpeg CI build and `ffmpeg -encoders` on BtbN artifacts;
(S4) sonora AEC on a real speaker+mic with movie audio; (S5) HW encoder availability on the three platforms; (S6) iced custom widget drag at 60 fps with 8 shader tiles.

### Contract (W0)

Landed on branch `tv2-contract`: `kinora_core::rt` (`crates/kinora-core/src/rt/{mod,consts,tier,sim}.rs`). Build against it, do not
redefine these types.

* Types: `ParticipantId`, `MediaKind`, `MicState`, `MicMode`, `CamState`, `MediaState`, `RoomPolicy`, `PeerPolicy`, `Tier` (movie ladder
  incl. `Auto`/`Original`), `CamTier`, `CamBudget`, `AudioPacket`, `AudioFlags`, `VideoCodec`, `VideoFrameHeader`, `EncodedVideoFrame`,
  `KeyframeRequest`, `Subscription`, `DeviceInfo`, `DeviceKind`, `PriorityClass`, `LinkStats`, `RtError`/`RtResult`.
* Traits (sync, `&self`, `Send + Sync`, crossbeam `Receiver`s): `MediaTransport` (W1), `VoiceEngine` (W2), `CameraEngine` (W3), `RoomControl` (W1).
* Constants: `kinora_core::rt::consts`. Ladder helpers: `Tier::available`, `Tier::highest_under_goodput`, `Tier::step_up/step_down/nearest`,
  `CamTier::auto_for_room_size`, `CamTier::highest_under`.
* Test helper: `kinora_core::rt::sim::{SimLink, SimConfig}` (virtual time, seeded; enable the `sim` feature of `kinora-core` from other crates'
  dev-dependencies).

## 13. Decisions the OWNER must make

| ID | Decision | Recommended default |
|---|---|---|
| D1 | Add pure-Rust audio deps `ropus`, `sonora`, `earshot` (BSD/MIT), no C libs | **Yes.** Alternative: C libopus via cmake (rejected default) |
| D2 | Camera capture via 3rd-party `nokhwa` (Apache-2.0) vs own backends needing `unsafe` in a new crate | **nokhwa**, `unsafe` policy unchanged; revisit after spike S1 |
| D3 | Add `--enable-libvpx` to the macOS FFmpeg build; pin BtbN to a dated build | **Yes** |
| D4 | Sandbox remote-video decode in an RT worker before beta | **Yes** (gate); Opus in-process |
| D5 | macOS camera/mic usage strings and entitlements; Windows privacy guidance | **Yes**, strings in §6.2 |
| D6 | Persistent identity/friend preferences across sessions | **No** for beta (session-only) |
| D7 | Policy "disable camera/mic for everyone" applies to guests, not the host | **Yes** |
| D8 | Movie transcode in beta | **Ship as Experimental, HW-only**; may slip to 0.2.1 |
| D9 | Protocol numbering: ALPN `kinora/together/2` (current is 1; not "4") | **2** |
| D10 | Legacy mode for v1 guests vs hard "update required" | **Legacy mode** + badge |
| D11 | Global (system-wide) push-to-talk hotkey | **No** in beta (window-focused only; OS permissions, Wayland) |
| D8r | **Revised by owner:** per-viewer quality ladder (Auto/Original/1080/720/480/360) ships in 0.2.0-beta, SW VP9 fallback required (§8.2) | **Must** |
| D13 | Mic + output device selection app-wide (§8.3) | **Must** |
| D12 | Default mic mode: first-run prompt (headphones -> open mic, speakers -> PTT); AEC on | **Yes** |
| D13 | Exe size increase (<= +2.5 MiB) and CPU budget in §10 | **Accept** |
| D14 | Kick included (ephemeral ids make it a courtesy) | **Yes** |
| D15 | Optional RNNoise enhancement and `BlueOak-1.0.0` licence in `deny.toml` | **Defer** RNNoise; allow licence only if added |

## 14. Top risks

| ID | Risk | Mitigation |
|---|---|---|
| R1 | Voice jitter/latency when the movie saturates the link (shared CWND, Cubic) | pacing, priorities, BBR3 spike S2, governor, netem acceptance test |
| R2 | AEC with loud movie audio and speakers | reference tap of final mix, first-run PTT guidance, S4, ERLE fixture; accept "headphones recommended" |
| R3 | nokhwa reliability/maintenance (MSMF, AVFoundation) | trait boundary, S1, fallback backends |
| R4 | ropus is young | differential + fuzz tests, `VoiceCodec` trait, opus-rs/libopus fallback |
| R5 | macOS lacks libvpx today | D3, CI step, VideoToolbox H.264 as optional sender |
| R6 | Host upload at 8 people + movie | auto tiers, subscriptions, projected-upload warning, sync-only/capped movie |
| R7 | RT worker complexity (many decoders, shm slots) | reuse existing transport, strict bounds, W3b gate, in-process escape hatch |
| R8 | Bluetooth headsets (HFP switch) | warning text, recommend separate mic |
| R9 | Multi-tile renderer refactor and custom iced widget performance | S6, small refactor of `VideoRenderer`, pure layout module |
| R10 | HW encoder availability for capped movie | runtime probe, Experimental label, can slip |
| R11 | Windows exclusive camera access / privacy toggles | clear errors and deep links |
| R12 | Scope: five large features in one beta | waves are independently mergeable; W5 can defer; W4 works on fakes |

## 15. Appendix: dependency and licence table

| Crate | Version | Licence | Kind | Added in | Notes |
|---|---|---|---|---|---|
| `ropus` | 0.12.18 | BSD-3-Clause | pure Rust (+`wide`) | W2 | |
| `sonora` (+aec3, ns, agc2, fft, simd, common-audio) | 0.3.0 | BSD-3-Clause | pure Rust | W2 | MSRV 1.91 (toolchain is stable) |
| `earshot` | 2.0.0 | MIT OR Apache-2.0 | pure Rust | W2 | |
| `nnnoiseless` (opt.) | 0.5.2 | BSD-3-Clause | pure Rust | later | `default-features = false`; allow `BlueOak-1.0.0` |
| `nokhwa` + `-core`, `-bindings-{linux,macos,windows}` | 0.10.11 | Apache-2.0 | OS APIs | W3 | `default-features = false`, no `decoding` |
| `v4l` / `v4l2-sys-mit` | 0.14 / 0.3 | MIT | transitive | W3 | |
| `noq-proto` (opt.) | = iroh's pin | MIT/Apache (same as iroh) | pure Rust | W1 | for `Bbr3Config` only |
| libvpx (inside FFmpeg) | n/a | BSD-3 + patent grant | C, static in FFmpeg | W3 CI | macOS build only; already in BtbN |
| rejected | `webrtc-audio-processing` (C++), `opus`/`opusic-sys` (cmake), `audiopus`, x264/x265 (GPL), openh264 (patent licence only for Cisco binary) | | | | |

All Rust crates above pass `cargo deny` with the current allow-list except `BlueOak-1.0.0` (nnnoiseless only). None are GPL, none need non-free components.

## 16. Appendix: spike log (2026-12-03, scratchpad only, nothing added to the repo)

* `cargo tree`/`cargo deny list` on a scratch crate with `sonora`, `ropus`, `opus-rs`, `earshot`, `nnnoiseless` (92 packages): licences as above; `opus` crate failed to build (no cmake).
* Micro-benchmark of the same crates (numbers in §5.2).
* `nokhwa` with `input-native` (no default features): 39 normal-edge crates; licences Apache/MIT/BSD-3/Zlib/ISC/Unlicense; needs libclang for the Linux binding.
* BtbN `FFmpeg-Builds` scripts inspected: `lgpl*` disables x264/x265/xvid etc.; libvpx, aom, svtav1, openh264, libopus, ffnvcodec, amf, onevpl, vaapi scripts are enabled; `--enable-version3`.
* `noq-1.5.0` / `noq-proto-1.5.0` source: datagrams written before stream frames, `datagram_send_buffer_size` default 1 MiB, Cubic default, Bbr3 present but not re-exported by iroh, `SendStream::set_priority`, `Connection::send_datagram/max_datagram_size`; iroh `connect_with_opts` + `additional_alpns` exist.
* FFmpeg (system build, GPL, but same libvpx/SVT code) VP8/VP9/AV1 360p15 encode/decode timings (§6.3), measured while the machine was heavily loaded.
