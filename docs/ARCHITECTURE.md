# Kinora — Architecture, Performance & Security

## 1. Workspace layout
```
crates/
  kinora-core      Player state machine, commands/events, master clock, A/V sync policy. No I/O, no FFI.
  kinora-media     Demux/decode abstraction (MediaSource trait) + FFmpeg backend (feature "ffmpeg").
  kinora-audio     cpal output, resampling, volume, EQ, dialogue boost, night mode. Realtime-safe callback.
  kinora-render    wgpu video renderer: YUV(NV12/I420/P010) -> RGB shaders, scaling, letterboxing.
  kinora-together  Watch Together: iroh transport, range-streaming protocol, sync protocol.
  kinora-theme     Theme + layout tokens (TOML), built-in themes, loader.
  kinora-image     Photo decoding (pure-Rust decoders), EXIF, downscaled decode, prefetch + LRU cache.
apps/
  kinora           Desktop app (iced UI + wgpu video surface), wires everything together.
```
Dependency rule: `core` depends on nothing internal. `media`, `audio`, `render`, `together` depend only on `core`.
`theme` is standalone. Only `apps/kinora` depends on everything.

## 2. Threading model
| Thread | Work | Rules |
|---|---|---|
| UI (main) | iced event loop, rendering | Never blocks; redraws only on state change or new video frame |
| Demux | read packets, route to queues | bounded queues (backpressure) |
| Video decode | decode -> frame pool | reuses frame buffers, no per-frame alloc |
| Audio decode | decode + resample | |
| Audio callback (cpal) | mix/EQ/output | **realtime-safe**: no alloc, no locks, no logging; lock-free SPSC ring |
| Network (tokio, only when Together active) | iroh | runtime created lazily |

Master clock = audio clock (samples played). Video frames presented when `pts <= clock + half_vsync`;
late frames dropped; early frames wait. Clock exposed via atomics.

## 3. Performance plan
- **Startup:** no blocking work before first window paint; FFmpeg/codec probing and device enumeration are lazy;
  config loaded from a tiny TOML; fonts subset and embedded; no tokio runtime unless needed.
- **Video rendering:** Linux can sample VAAPI NV12 and P010 surfaces directly through EGL DMA-BUF.
  The renderer retains each surface until the GPU finishes using it. Other configurations use
  planar texture uploads. The same shader handles color conversion and scaling for both paths.
- **Allocation discipline:** frame/packet pools, `bytes::Bytes` for packets, bounded crossbeam channels.
- **Idle = zero:** when paused, no timers tick, no redraw; UI auto-hide uses a single deadline.
- **Build profile:** `lto = "fat"`, `codegen-units = 1`, `opt-level = 3`, `strip = true`, `panic = "abort"` for release;
  `mimalloc` global allocator; `opt-level = "s"` considered for UI crates if size matters more.
- **Benchmarks:** `criterion` for hot paths; CI perf job measuring startup, first frame, seek, RAM.

## 4. Security plan
- `#![forbid(unsafe_code)]` in `core`, `theme`, `together`, `audio` (unless cpal interop demands otherwise).
  `unsafe` is allowed only in `media` (FFmpeg and decoder IPC) and `render` (GPU interop). Each block has a
  `// SAFETY:` comment.

### Decoder sandbox (M2)

- Local playback opens the selected file as a seekable input to in-process FFmpeg. Hardware video
  decoding is attempted where available, with software fallback. The optional
  `KINORA_SANDBOX_LOCAL=1` mode uses the isolated software decoder.
- Network playback, Watch Together movie streams, seek previews and posters use the hidden
  `kinora --decoderd` mode. The installed executable enters worker mode before UI and logging
  initialization. On Linux, a persistent launcher thread owns process creation so a worker
  survives when a temporary Watch Together setup thread finishes. `KINORA_NO_SANDBOX=1` runs
  standalone network playback and previews in-process for debugging. Synthetic playback uses
  the built-in Rust source.
- `kinora-media::remote::SandboxedSource` adapts decoded frames and audio/subtitle events to the existing
  `MediaSource` and pipeline. Track selection, chapters, exact seeks and timestamps still flow through the
  pipeline. Control uses versioned, length-prefixed postcard messages capped at 256 KiB. The client validates
  metadata, time and format bounds, plane count, strides and derived ranges, PCM format and bitmap rectangles.
  The worker monitor reports connection loss or a stalled decoder as a playback error, including while paused.
  The player offers **Retry**, which starts a fresh worker for the same media. Close interrupts and reaps it.
- **Reader sources** (Watch Together guest streams, in-memory data) are decoded in the same worker via
  `SandboxedSource::open_reader`. The parent keeps the `Read + Seek` and serves the child's `ReadAt{seq, offset,
  len}` requests (len at most 1 MiB, replies at most 128 KiB, short reads allowed) with `ReadData`/`ReadEof`/
  `ReadError` messages on the existing pipe; the child wraps that in its custom AVIO. The child gets the strict
  local-file profile (no sockets, no file opens). Every request is validated (offset
  within the declared size, length bounds, increasing sequence, at most 4 queued). Reads run on a dedicated
  parent thread and are never joined, so closing playback or the interrupt handle kills the child immediately
  even if the reader is stuck; the thread ends when the stuck read returns (Together's `ReadCanceller` does that).
- Video, bitmap subtitles and previews use shared memory. The Linux transport cycles through 16 logical slot
  numbers. Each publication has a byte capacity derived from its actual format and strides (128 MiB maximum).
  The child writes FFmpeg video planes directly into a memfd and seals it against writes, shrink and growth.
  The parent verifies the seals and length before making a read-only mapping available to the renderer.
  Replacing a slot's backing object keeps mappings already held by the renderer immutable across reuse and seeks.
  On Windows and macOS the parent owns a reusable shared section. The parent snapshots each published image
  through an OS copy because the worker can still mutate the section. Control messages carry descriptors,
  and pixel data stays in shared memory.
- For **local files on Linux**, the worker opens the selected regular file before confinement and gives FFmpeg only custom
  AVIO over that descriptor. Landlock grants no filesystem paths. A seccomp-BPF allowlist forbids new sockets,
  new file access, executable mappings and subprocesses. The read-only glibc CPU-probe form of `openat` returns
  an error so libc can fall back to CPU affinity. The worker sets `PR_SET_NO_NEW_PRIVS` and
  `PR_SET_PDEATHSIG`, closes inherited descriptors outside stdio, and limits address space and core dumps.
- For **URLs on Linux**, a separate seccomp profile allows IPv4/IPv6 TCP and UDP. Landlock grants read access to
  resolver settings and system trust roots, and the existing FFmpeg protocol allowlist applies. The worker
  supplies a PEM trust bundle to FFmpeg's TLS opener and nested stream requests, including HLS segments.
  It uses the system bundle or a file selected through `SSL_CERT_FILE`. The URL worker requires
  Landlock. On older kernels the local seccomp policy still blocks fresh filesystem access.
- On **Windows**, the worker is created suspended with a privilege-stripped, low-integrity primary token and only
  its private stdio handles inherited. The parent assigns it to a job with kill-on-close, a one-process limit,
  and a 3 GiB memory limit before resuming. Token or job setup failures are logged and the worker starts with
  the restrictions that succeeded.
- On **macOS**, `sandbox_init` attempts to deny file writes, spawning and exec. The local profile also denies
  network access. When installing the profile fails, the app logs the error and continues with process isolation.
- **Real-time camera streams** (Watch Together v2 remote webcams, untrusted) are decoded by a second worker mode,
  `kinora --decoderd-rt` (`kinora-media::remote::camera`, `SandboxedBackend`, the default `CamDecoderBackend`;
  `KINORA_NO_SANDBOX=1` keeps `InProcessBackend`). One worker serves every remote camera stream of a room under the
  same Landlock + seccomp profile as local playback, with a 2 GiB address-space cap and at most 16 streams. A
  supervisor thread in the parent (which also owns the child, since the Linux parent-death signal follows the spawning
  thread) takes packets from a bounded 8-deep queue: a full queue or a packet older than 300 ms is dropped, which the
  stream client turns into a keyframe request. Packets go to the worker as a small postcard header plus the raw payload
  (at most 256 KiB); frames come back as sealed memfd I420 slots on Linux (a 16-slot ring per stream, the same checks
  as playback frames) or raw bytes on the pipe elsewhere. A worker that dies, hangs for 2 s or sends an invalid reply is
  killed and replaced with exponential back-off (250 ms up to 4 s); every stream is re-opened and refuses delta frames
  until its next keyframe, so each sender is asked for one. The worker never takes the app down.
- The sandbox uses software video decoding. The local in-process path can access hardware
  decoders, including Linux VAAPI through `/dev/dri`.

- **Untrusted input parsers we own** (subtitles, playlists, Together protocol) are fuzzed with `cargo-fuzz`.
- **Supply chain:** `cargo-deny` (licenses, advisories, bans), `cargo-audit` in CI, pinned `Cargo.lock`,
  minimal dependency tree, reproducible release builds, signed artifacts.
- **Network (Together):** iroh QUIC with TLS 1.3, peers identified by public keys, host approves joins,
  server only serves byte ranges of the single shared file (no paths from peer), rate-limited, all messages
  size-capped and versioned.
- **Plugins (M3):** WASM (wasmtime) with explicit capabilities; no filesystem/network unless granted.

## 5. Watch Together protocol (M2)
ALPN `kinora/together/1`. Streams over one iroh connection:
- **Control stream** (bi): `Hello{version, file_meta}`, `JoinRequest/Accept`, `Sync{state, pos_us, rate, host_time_us}`,
  `Ping/Pong` (clock offset), `Chat`, `Reaction`. postcard-encoded, length-prefixed, max 64 KiB.
- **Range streams** (bi, one per request): guest sends `Range{offset, len}` (len <= 4 MiB), host streams bytes.
  Guest side exposes a seekable `Read + Seek` over a sparse in-memory block cache (LRU, default 256 MiB cap)
  with sequential readahead; FFmpeg reads through a custom AVIO context.
- **Sync-only mode:** if guest has a file with equal size and equal BLAKE3 of first/middle/last 1 MiB.
