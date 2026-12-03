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
3. Point the build at FFmpeg and LLVM from the same Developer Command Prompt (adjust if installed elsewhere):
   ```cmd
   set "FFMPEG_DIR=%CD%\third_party\ffmpeg"
   set "LIBCLANG_PATH=C:\Program Files\LLVM\bin"
   ```
4. `cargo run -p kinora -- <file>`
   FFmpeg is enabled by default. The Windows build copies the DLLs from `FFMPEG_DIR/bin` alongside `kinora.exe` and the test executables.

Use `cargo run -p kinora --no-default-features -- synthetic://test` for a build without FFmpeg.
Set `KINORA_LOG_FILE` to a writable path to capture startup, playback, and error logs from the Windows GUI executable.

## macOS
`brew install ffmpeg llvm` then `cargo +stable build`.

## Linux
Install `libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev libavdevice-dev libavfilter-dev clang pkg-config`,
then `cargo +stable build`.

Arch-based distros (Arch, CachyOS, EndeavourOS, Manjaro):
```sh
sudo pacman -S --needed rustup ffmpeg clang pkgconf alsa-lib \
  libx11 libxcursor libxrandr libxi libxkbcommon wayland vulkan-icd-loader
rustup default stable
cargo build
```

On Linux and macOS, Cargo finds system FFmpeg through `pkg-config`.
`rust-toolchain.toml` pins `channel = "stable"` (MSVC on Windows, GNU on Linux/macOS).

## Packaging
Release packages (AppImage/tar.gz, MSI/zip, app/dmg) are built by the scripts in `packaging/`; see `docs/RELEASING.md`.

## Webcam (Watch Together v2)

* `kinora-capture` uses `nokhwa` (feature `native`, on by default); on Linux its V4L2 binding needs libclang
  (already required for FFmpeg).
* The webcam encoder needs an FFmpeg with the `libvpx` VP8 encoder: BtbN `lgpl-shared` and most distro builds have
  it; the macOS release workflow builds libvpx 1.15.0 into FFmpeg (`--enable-libvpx`). Tests that need it skip with a
  notice when it is missing, and fail when `KINORA_REQUIRE_VPX=1` (set this in CI).
* No camera needed for tests: `KINORA_FAKE_CAMERA=pattern|bars|motion[:WxH@fps]` (or `denied`, `nodevice`, `busy`,
  `lost[:N]`) selects the fake camera in `kinora_capture::default_source()`.
