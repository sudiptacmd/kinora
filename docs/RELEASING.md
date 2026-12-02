# Releasing Kinora

Packaging lives in `packaging/`; the workflow is `.github/workflows/release.yml`.

## Cutting a release
One click (`.github/workflows/cut-release.yml`):
1. Put the release notes under `## [Unreleased]` in `CHANGELOG.md` on `main`.
2. GitHub: **Actions -> Cut release -> Run workflow**, enter the version (`1.0.0`, `1.1.0-rc.1`; no leading `v`).
   Tick *dry run* first if you only want to see the diff; tick *draft* if you want to review the release before it
   goes public.
3. The workflow bumps `[workspace.package] version`, refreshes `Cargo.lock`, dates the changelog section, commits
   "Release vX.Y.Z" to `main`, pushes the annotated tag and calls `release.yml`, which builds Linux, Windows and macOS
   packages, writes `SHA256SUMS`, attests build provenance and **publishes** the GitHub release with the installers
   attached (pre-release versions such as `1.1.0-rc.1` are marked pre-release and never become "latest").
4. The website's Download button reads the latest published release from the GitHub API and links each visitor's
   OS straight to its installer, so nothing on the site needs editing. (Draft releases are invisible to it until
   you click **Publish**.)

Local alternative (if you prefer to tag yourself): run `.github/scripts/cut-release.sh X.Y.Z` (or edit `Cargo.toml`
and `CHANGELOG.md` by hand and run `cargo update -w`), commit, then `git tag -a vX.Y.Z -m "Kinora vX.Y.Z" &&
git push origin main vX.Y.Z`. The tag push triggers `release.yml` directly; the tag must equal `v` + the Cargo version.
An existing tag can also be rebuilt with Actions -> Release -> Run workflow (enter the tag).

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
