<#
Build Kinora's Windows packages: a portable zip and an MSI (WiX v5).

  pwsh packaging/windows/build-windows.ps1 [-Arch x64|arm64] [-Version 1.0.0] [-SkipBuild]

Needs: Rust MSVC toolchain for the same architecture (build on a native x64 or arm64 machine),
FFMPEG_DIR pointing at the matching BtbN win64-lgpl-shared / winarm64-lgpl-shared tree,
LLVM (LIBCLANG_PATH), and for the MSI the WiX CLI:  dotnet tool install --global wix --version 5.0.2
followed by  wix extension add -g WixToolset.UI.wixext/5.0.2
Output goes to target\dist.
#>
param(
  [ValidateSet('x64', 'arm64')][string]$Arch = 'x64',
  [string]$Version,
  [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
Set-Location $root
if (-not $env:FFMPEG_DIR) { throw 'Set FFMPEG_DIR to the FFmpeg shared build (BtbN win64/winarm64-lgpl-shared).' }
if (-not $Version) {
  $Version = (cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).packages |
    Where-Object name -eq 'kinora' | Select-Object -ExpandProperty version
}
$msiVersion = ($Version -split '[-+]')[0]
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$dist = Join-Path $target 'dist'
$stage = Join-Path $target 'win-stage'
$name = "Kinora-$Version-windows-$Arch"
$triple = if ($Arch -eq 'arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }

# Native build: the host toolchain must match -Arch.
if ((rustc -vV | Select-String '^host: (.*)$').Matches[0].Groups[1].Value -ne $triple) { throw "rustc host is not $triple" }
if (-not $SkipBuild) { cargo build --release --locked -p kinora; if ($LASTEXITCODE) { throw 'cargo build failed' } }

Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
$payload = Join-Path $stage $name
New-Item -ItemType Directory -Force $payload, $dist | Out-Null
Copy-Item (Join-Path $target 'release\kinora.exe') $payload
Copy-Item (Join-Path $env:FFMPEG_DIR 'bin\*.dll') $payload
Copy-Item LICENSE, THIRD_PARTY_NOTICES.md, packaging\common\FFMPEG-SOURCE-OFFER.txt $payload
Copy-Item apps\kinora\assets\fonts\OFL.txt (Join-Path $payload 'OFL-Manrope.txt')
Copy-Item apps\kinora\assets\fonts\OFL-Inter.txt (Join-Path $payload 'OFL-Inter.txt')
$ffLicense = Join-Path $env:FFMPEG_DIR 'LICENSE.txt'
if (Test-Path $ffLicense) { Copy-Item $ffLicense (Join-Path $payload 'FFMPEG-LICENSE.txt') }
if ($env:FFMPEG_BUILD_INFO -and (Test-Path $env:FFMPEG_BUILD_INFO)) { Copy-Item $env:FFMPEG_BUILD_INFO (Join-Path $payload 'FFMPEG-BUILD-INFO.txt') }
python packaging\common\gen-rust-notices.py (Join-Path $payload 'THIRD_PARTY_RUST_CRATES.txt') --target $triple
if ($LASTEXITCODE) { throw 'notice generation failed' }

# Portable zip
$zip = Join-Path $dist "$name.zip"
Remove-Item $zip -ErrorAction SilentlyContinue
Compress-Archive -Path $payload -DestinationPath $zip -CompressionLevel Optimal

# MSI
$wix = Get-Command wix -ErrorAction SilentlyContinue
if (-not $wix) { Write-Warning 'wix CLI not found; skipping the MSI.'; return }
# The MSI license page needs RTF; wrap the plain-text license.
$rtf = Join-Path $stage 'license.rtf'
$text = (Get-Content LICENSE -Raw) -replace '\\', '\\' -replace '\{', '\{' -replace '\}', '\}' -replace "`r?`n", '\par '
Set-Content $rtf "{\rtf1\ansi\deff0{\fonttbl{\f0\fmodern Consolas;}}\f0\fs18 $text}"
# Payload for the MSI is the same folder without the top-level directory wrapper.
$msi = Join-Path $dist "$name.msi"
wix build -arch $Arch -ext WixToolset.UI.wixext `
  -d Version=$msiVersion -d "Payload=$payload" -d "License=$rtf" -d "Icon=$root\apps\kinora\assets\kinora.ico" `
  -o $msi packaging\windows\kinora.wxs
if ($LASTEXITCODE) { throw 'wix build failed' }
# wix writes a debug symbol file next to the MSI; it is not a deliverable.
Remove-Item (Join-Path $dist "$name.wixpdb") -ErrorAction SilentlyContinue
Get-ChildItem $dist | Format-Table Name, Length
