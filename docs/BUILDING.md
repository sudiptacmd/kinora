# Building Kinora

## Requirements
- Rust (stable, edition 2024).
- **FFmpeg 9.x shared development libraries** (LGPL build) for the `ffmpeg` feature.
- **libclang** (LLVM) — used by `bindgen` to generate the FFmpeg bindings.

## Windows
1. Install Visual Studio 2022 Build Tools with the C++ workload and Windows SDK, and install LLVM with `winget install LLVM.LLVM`. Run Cargo from an x64 Developer Command Prompt for Visual Studio.
2. Download `ffmpeg-n9.1-latest-win64-lgpl-shared-9.1.zip` from
   https://github.com/BtbN/FFmpeg-Builds/releases and extract it to `third_party/ffmpeg`
   (or set `FFMPEG_DIR` to wherever you put it).
3. `.cargo/config.toml` sets `FFMPEG_DIR` and `LIBCLANG_PATH` defaults; real env vars override them.
4. `cargo run -p kinora -- <file>`
   FFmpeg is enabled by default. The Windows build copies the DLLs from `FFMPEG_DIR/bin` alongside `kinora.exe` and the test executables.

Use `cargo run -p kinora --no-default-features -- synthetic://test` for a build without FFmpeg.
Set `KINORA_LOG_FILE` to a writable path to capture startup, playback, and error logs from the Windows GUI executable.

## macOS
`brew install ffmpeg llvm` then `cargo +stable build`.

## Linux
Install `libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev libavdevice-dev libavfilter-dev clang pkg-config`,
then `cargo +stable build`.
