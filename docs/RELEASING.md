# Releasing Kinora

Packaging lives in `packaging/`; the workflow is `.github/workflows/release.yml`.

## Cutting a release
1. Update `version` in the root `Cargo.toml` (`[workspace.package]`), move the `CHANGELOG.md` entries under a
   dated `## [x.y.z]` heading, run `cargo update -w` and commit.
2. Tag and push: `git tag vX.Y.Z && git push origin vX.Y.Z`. The tag must equal `v` + the Cargo version.
3. The workflow builds Linux, Windows and macOS packages, writes `SHA256SUMS`, attests build provenance
   (`actions/attest-build-provenance`) and creates a **draft** GitHub release. Review it, then publish.

## Packages
| Platform | Script | Output (`target/dist/`) |
|---|---|---|
| Linux | `packaging/linux/build-appimage.sh` | `.AppImage`, `.tar.gz` |
| Windows | `packaging/windows/build-windows.ps1` (WiX v4, `kinora.wxs`) | `.zip`, `.msi` |
| macOS | `packaging/macos/build-macos.sh` | `.dmg` containing `Kinora.app` |

Local Linux run: `packaging/linux/build-appimage.sh` (bundles system FFmpeg when `FFMPEG_DIR` is unset; never
publish such a build because distribution FFmpeg builds are frequently GPL).

## LGPL compliance (FFmpeg)
FFmpeg is always shipped as shared libraries built without GPL/non-free options. Every package carries
`FFMPEG-LICENSE.txt`, `FFMPEG-SOURCE-OFFER.txt` and `FFMPEG-BUILD-INFO.txt`, and the release carries
`ffmpeg-source-<commit>.tar.gz`. `THIRD_PARTY_RUST_CRATES.txt` is generated per build by
`packaging/common/gen-rust-notices.py` (a script over `cargo metadata`; `cargo about` is an equivalent alternative).
Windows and Linux builds use BtbN's rolling `latest` builds; if you need byte-for-byte reproducibility pin a dated
BtbN release in the workflow.

## Manual steps
- **Windows signing:** MSI and exe are unsigned. Sign with `signtool` (or Azure Trusted Signing) before publishing to
  avoid SmartScreen warnings.
- **macOS notarization** (needs an Apple Developer ID):
  1. Build with `SIGN_IDENTITY="Developer ID Application: <Name> (<TEAMID>)" packaging/macos/build-macos.sh`
     (adds the hardened runtime and a secure timestamp).
  2. `xcrun notarytool submit target/dist/Kinora-*.dmg --apple-id <id> --team-id <TEAMID> --password <app-specific> --wait`
  3. `xcrun stapler staple target/dist/Kinora-*.dmg`
  Without this the app is ad-hoc signed and users must right-click, Open on first launch.
- **Linux:** AppImages are unsigned; the release checksums and attestations are the verification path.

## Known issue to resolve before tagging
The Linux decoder worker's seccomp profile for local files (`crates/kinora-media/src/remote/policy.rs`) does not allow
`access(2)`. When the loader search path is non-empty (an RPATH/RUNPATH such as the `$ORIGIN/../lib` the AppImage and
tar.gz use, or any user-set `LD_LIBRARY_PATH`) something in the worker calls `access`, the kernel kills it (audit
`syscall=21`, thread `decoder-control`) and playback fails with "The decoder stopped unexpectedly". Until the policy
returns an errno for `access` (as it does for the CPU-probe `openat`), the AppImage only plays with `KINORA_NO_SANDBOX=1`.
