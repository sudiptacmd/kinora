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
- **Zero-copy video:** HW decode surfaces (D3D11 / VideoToolbox / VAAPI) imported into wgpu where supported;
  fallback uploads NV12 planes directly (two textures) and converts in shader — never CPU YUV->RGB.
- **Allocation discipline:** frame/packet pools, `bytes::Bytes` for packets, bounded crossbeam channels.
- **Idle = zero:** when paused, no timers tick, no redraw; UI auto-hide uses a single deadline.
- **Build profile:** `lto = "fat"`, `codegen-units = 1`, `opt-level = 3`, `strip = true`, `panic = "abort"` for release;
  `mimalloc` global allocator; `opt-level = "s"` considered for UI crates if size matters more.
- **Benchmarks:** `criterion` for hot paths; CI perf job measuring startup, first frame, seek, RAM.

## 4. Security plan
- `#![forbid(unsafe_code)]` in `core`, `theme`, `together`, `audio` (unless cpal interop demands otherwise).
  `unsafe` allowed only in `media` (FFmpeg FFI) and `render` (GPU interop), each block with a `// SAFETY:` comment.
- **Decoder sandbox (M2):** demux+decode run in `kinora-decoderd`, a child process with reduced privileges
  (Windows: AppContainer/restricted token + job object; macOS: sandbox profile; Linux: seccomp-bpf + namespaces/landlock).
  Frames cross via shared memory ring; control over a pipe with a tiny length-prefixed protocol. A malicious
  file can crash the decoder, never the player — player shows an error and offers to retry.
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
