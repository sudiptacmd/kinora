# Releasing Kinora

Packaging lives in `packaging/`; the workflow is `.github/workflows/release.yml`.

## Cutting a release
One click (`.github/workflows/cut-release.yml`):
1. Put the release notes under `## [Unreleased]` in `CHANGELOG.md` on `main`.
2. GitHub: **Actions -> Cut release -> Run workflow**, enter the version (`1.0.0`, `1.1.0-rc.1`; no leading `v`).
   Tick *dry run* first if you only want to see the diff; tick *draft* if you want to review the release before it
   goes public.
3. The workflow bumps `[workspace.package] version`, refreshes `Cargo.lock`, dates the changelog section, commits
   "Release vX.Y.Z" to `main`, pushes the annotated tag and calls `release.yml`, which builds all installers (table below), writes `SHA256SUMS`, attests build provenance and **publishes** the GitHub release with the installers
   attached (pre-release versions such as `1.1.0-rc.1` are marked pre-release and never become "latest").
4. The website's Download button reads the latest published release from the GitHub API and links each visitor's
   OS straight to its installer, so nothing on the site needs editing. (Draft releases are invisible to it until
   you click **Publish**.)

Local alternative (if you prefer to tag yourself): run `.github/scripts/cut-release.sh X.Y.Z` (or edit `Cargo.toml`
and `CHANGELOG.md` by hand and run `cargo update -w`), commit, then `git tag -a vX.Y.Z -m "Kinora vX.Y.Z" &&
git push origin main vX.Y.Z`. The tag push triggers `release.yml` directly; the tag must equal `v` + the Cargo version.
An existing tag can also be released with Actions -> Release -> Run workflow: tick *publish* and enter the tag.

### Separate Android and desktop releases (`targets`)
Android can ship on its own version track (for example desktop `v0.6.0`, then an Android-only `v0.6.1`). Cut release,
Release (workflow_dispatch) and the `workflow_call` interface take `targets`:
- `all` (default; also what a tag push does): every desktop package and the APK.
- `desktop`: Linux, Windows and macOS only; the `android` job is skipped (no signing secrets needed).
- `android`: only the APK. The desktop jobs are skipped, the release gets `Kinora-<version>-android-arm64.apk`,
  `SHA256SUMS`, an attestation, `FFMPEG-BUILD-INFO-android-arm64.txt`, `ffmpeg-source-n9.1.tar.gz` and
  `libvpx-source-v1.15.0.tar.gz`, and is created with `--latest=false` so it does not displace the desktop release as
  "latest" on GitHub. The website button takes each package from the newest release that has it, so desktop
  visitors still get the desktop installers.
Cut release for an Android-only version still bumps the workspace version and tags `vX.Y.Z` like any release (the tag
must equal the Cargo version), so the desktop version number moves too; put the notes under `## [Unreleased]` as usual.
Build-only runs accept `targets` as well (e.g. `android` to test just the APK).

### Build only (verify before tagging)
Actions -> Release -> Run workflow with **publish unticked** (the default) builds every package from `ref`
(any branch or tag; blank = the branch the workflow is started from) and uploads them as workflow artifacts
(`pkg-<os>-<arch>`, kept 14 days). Nothing is released, no tag is needed and a tag/version mismatch is only a
warning. Run it on the commit you are about to release; when all jobs are green, run Cut release. Publishing runs
(tag push, Cut release, *publish* ticked) still require the tag to equal `v` + the Cargo version.

## Packages
One parallel job per target on free GitHub-hosted runners; each target is built once and every package for it is
made from that build. Asset names are `Kinora-<version>-<os>-<arch>.<ext>`.

| Target | Runner | Assets | Script |
|---|---|---|---|
| Linux x86_64 | `ubuntu-24.04` | `-linux-x86_64`: `.AppImage`, `.tar.gz`, `.deb`, `.rpm` | `packaging/linux/build-appimage.sh`, then `build-native-packages.sh` |
| Linux aarch64 | `ubuntu-24.04-arm` | `-linux-aarch64`: `.AppImage`, `.tar.gz`, `.deb`, `.rpm` | same |
| Windows x64 | `windows-2022` | `-windows-x64`: `.msi`, `.zip` | `packaging/windows/build-windows.ps1 -Arch x64` (WiX v5, `kinora.wxs`) |
| Windows ARM64 | `windows-11-arm` | `-windows-arm64`: `.msi`, `.zip` | `build-windows.ps1 -Arch arm64` |
| Android arm64 | `ubuntu-24.04` | `-android-arm64`: `.apk` (signed) | `android/scripts/build-ffmpeg.sh arm64-v8a`, then `cd android && ./gradlew assembleRelease` |
| macOS (Apple Silicon + Intel) | `macos-15` and `macos-15-intel`, merged on `macos-15` | `-macos-universal.dmg` | `packaging/macos/build-macos.sh --app-only` per arch, then `--universal` |

Design notes:
- **Android** is one signed arm64 APK (`Kinora-<version>-android-arm64.apk`; the 0.5.0-beta asset was lower-case
  `kinora-...`). The job installs JDK 21, platform 35, build-tools 35.0.1 and NDK 29.0.14206865 (pinned in
  `android/app/build.gradle.kts`), cargo-ndk 4.1.2, builds an LGPL-only FFmpeg 9.1 + libvpx with
  `android/scripts/build-ffmpeg.sh` (cached on the script's hash + NDK version; the first run takes a while), then
  `./gradlew assembleRelease`. `versionName` is the Cargo version; `versionCode` is derived from it (scheme in
  `docs/ANDROID.md`). Checks: `apksigner verify` (prints the signer certificate SHA-256 only), versionName equals the
  Cargo version, `zipalign -c -P 16`, ELF LOAD alignment of every `.so`, `libkinora_android.so` and the FFmpeg libraries
  present, arm64 only, licence files present. The FFmpeg source is the upstream `n9.1` archive the macOS job already
  attaches; libvpx source is attached as `libvpx-source-v1.15.0.tar.gz`.
- **macOS is one universal dmg.** Each architecture builds its own LGPL FFmpeg and `Kinora.app` natively (no
  cross-compiling, so bindgen/pkg-config/asm stay simple), then `lipo` merges the executable and the dylibs and the
  merged app is ad-hoc signed. One download works on every Mac. If GitHub retires the Intel runner label (announced
  end: August 2027), drop to a cross-compile on `macos-15` or ship Apple Silicon only.
- **.deb / .rpm** are built by [nfpm](https://nfpm.goreleaser.com) (Apache-2.0; pinned version and SHA-256 in
  `packaging/linux/get-nfpm.sh`), chosen over cargo-deb/cargo-generate-rpm because one config produces both formats
  from the already-staged tree (no second cargo build, works for the prebuilt-FFmpeg layout). They install to
  `/opt/kinora` (bundled FFmpeg found via the `$ORIGIN/../lib` RPATH) with `/usr/bin/kinora`, the desktop file
  (MIME associations), icons and AppStream metainfo in `/usr/share`. `.deb` depends on Debian package names, `.rpm` on
  sonames (`libvulkan.so.1()(64bit)` ...) so one file serves Fedora and openSUSE; there is no ffmpeg dependency.
  Debian's `amd64`/`arm64` appear only inside the package metadata; file names use `x86_64`/`aarch64`.
- CI smoke checks: AppImage extract + `ldd`; `.deb` installed on the runner, `ldd` clean, removed again; `.rpm` listing
  and a real `dnf install` inside a Fedora container; MSI `msiexec /a` extract + PE machine type of the exe; dmg
  mounted, `lipo` shows arm64 + x86_64 for the app and every dylib, no external link paths, signature verifies.

Local Linux run: `packaging/linux/build-appimage.sh && packaging/linux/build-native-packages.sh` (bundles system FFmpeg when `FFMPEG_DIR` is unset; never
publish such a build because distribution FFmpeg builds are frequently GPL).

## Android signing secrets (one-time setup, run by the owner)
The release APK must always be signed with the same key (`~/.kinora-signing/kinora-release.jks`), otherwise installed
copies cannot be updated in place. A publishing run (Cut release, tag push, or Release with *publish* ticked) **fails**
in the `android` job, before building anything, if one of the four secrets is missing, and the release is not created.
A build-only run without them still builds, but signs with a throwaway key and names the file
`...-TEST-KEY-not-a-release.apk`. Forks therefore build fine and can never publish.

The four secrets are already set on `sudiptacmd/kinora`. To rotate or re-set them (the commands read the keystore and never print it):
```
base64 -w0 ~/.kinora-signing/kinora-release.jks | gh secret set ANDROID_KEYSTORE_B64 -R sudiptacmd/kinora
gh secret set ANDROID_KEYSTORE_PASSWORD -R sudiptacmd/kinora    # paste storePassword from ~/.kinora-signing/signing.properties
gh secret set ANDROID_KEY_ALIAS -R sudiptacmd/kinora            # keyAlias from the same file
gh secret set ANDROID_KEY_PASSWORD -R sudiptacmd/kinora         # keyPassword from the same file
```
Open `signing.properties` yourself and paste each value when `gh` prompts; do not put the passwords on a command line.
Optional but recommended: after the first release, run `gh variable set ANDROID_CERT_SHA256 -R sudiptacmd/kinora --body <digest>`
with the signer certificate SHA-256 the `android` job prints (or `apksigner verify --print-certs` on the 0.5.0-beta APK).
Once set, CI refuses to publish an APK signed with any other key. The keystore is written to `RUNNER_TEMP` with mode
600 and deleted in an `always()` step; the secrets are only passed as step environment variables.

`cut-release.yml` passes them to `release.yml` with `secrets: inherit`.

## LGPL compliance (FFmpeg)
FFmpeg is always shipped as shared libraries built without GPL/non-free options. Every package carries
`FFMPEG-LICENSE.txt`, `FFMPEG-SOURCE-OFFER.txt` and `FFMPEG-BUILD-INFO.txt`, and the release carries
`ffmpeg-source-<commit>.tar.gz` (one per distinct FFmpeg commit), plus an `FFMPEG-BUILD-INFO-<os>-<arch>.txt` per build
(including `-android-arm64`; the Android APK carries the notice files under `assets/licenses/`). BtbN builds are
LGPL-3.0-or-later (`--enable-version3`), the macOS source build LGPL-2.1-or-later (see THIRD_PARTY_NOTICES.md). `THIRD_PARTY_RUST_CRATES.txt` is generated per build by
`packaging/common/gen-rust-notices.py` (a script over `cargo metadata`; `cargo about` is an equivalent alternative).
Windows and Linux builds (x64/x86_64 and arm64/aarch64: `win64`, `winarm64`, `linux64`, `linuxarm64`) use BtbN's rolling `latest` builds; if you need byte-for-byte reproducibility pin a dated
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
- **Linux:** AppImages, .deb and .rpm are unsigned (no apt/dnf repository is published); the release checksums and attestations are the verification path.
