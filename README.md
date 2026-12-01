# Kinora

A fast, light, secure, open-source media player written in Rust — for Windows, macOS and Linux.

- **Plays everything** (FFmpeg-powered), with a memory-safe Rust core and a sandboxed decoder.
- **Beautiful by default** — built-in themes and layouts.
- **Watch Together** — share a movie from your disk with a friend; they stream only what they watch, end-to-end encrypted.

Status: early development (M0). See [docs/PRD.md](docs/PRD.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Building
```sh
cargo build --release
```
FFmpeg development libraries are required for the `ffmpeg` feature (see docs/BUILDING.md).

## License
[MPL-2.0](LICENSE)
