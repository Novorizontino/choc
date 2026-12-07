# Builds the signed Choc installer (native, Rust + Slint) and publishes it as a release on the
# public repo (Novorizontino/choc), with the latest.json the in-app updaters read.
#
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "What changed"
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -DryRun -TargetDir native\target-pkg
#
# Before a new release, bump "version" in native/Cargo.toml.
#
# Steps: cargo build --release (native) -> packaging\pack-msix.ps1 (the notifications package:
# needs the Windows SDK and the CN=ChocDev certificate in CurrentUser\My; back it up with its
# private key, or users must trust a new one) -> makensis packaging\installer.nsi ->
# Choc_<version>_x64-setup.exe -> signed with tools\sign (minisign, Tauri's format) -> signature
# checked by the updater's own code (native updater test release_artifact_verifies) -> latest.json
# -> gh release create. -DryRun does everything except gh release create.
#
# latest.json carries the native installer under both platform keys: `windows-x86_64-native` (read by
# the native updater) and `windows-x86_64` (read by the web versions, v0.1.x: their update installs
# the native version over them).
#
# -TargetDir: cargo --target-dir of the release build (default native\target). A release build
# cannot overwrite native\target\release\choc-native.exe while that Choc runs: use another folder,
# e.g. native\target-pkg (gitignored).
#
# Needs: Rust, NSIS (makensis in PATH, or the copy Tauri installed in %LOCALAPPDATA%\tauri),
# gh logged in, the signing key at ~/.tauri/choc.key (back it up: without it, installed copies can
# never be updated again). Its password, if any, in $env:CHOC_SIGNING_KEY_PASSWORD (Choc's: none).
param(
  [string]$Notes = "",
  [string]$Repo = "Novorizontino/choc",
  [string]$TargetDir = "",
  [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# --- Version -------------------------------------------------------------------------------------
$cargoToml = Get-Content "native/Cargo.toml" -Raw
$m = [regex]::Match($cargoToml, '(?ms)^\[package\].*?^version\s*=\s*"([^"]+)"')
if (-not $m.Success) { throw "No version in native/Cargo.toml" }
$version = $m.Groups[1].Value
$numeric = [regex]::Match($version, '^\d+\.\d+\.\d+')
if (-not $numeric.Success) { throw "Bad version '$version' in native/Cargo.toml" }
$tag = "v$version"
Write-Host "Choc $version" -ForegroundColor Cyan

$keyPath = Join-Path $HOME ".tauri/choc.key"
if (-not (Test-Path $keyPath)) { throw "Signing key not found: $keyPath" }

# --- Native build --------------------------------------------------------------------------------
if (-not $TargetDir) { $TargetDir = Join-Path $root "native/target" }
if (-not [IO.Path]::IsPathRooted($TargetDir)) { $TargetDir = Join-Path $root $TargetDir }
$TargetDir = [IO.Path]::GetFullPath($TargetDir)
cargo build --release --manifest-path native/Cargo.toml --target-dir $TargetDir
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
$exe = Join-Path $TargetDir "release/choc-native.exe"
if (-not (Test-Path $exe)) { throw "Missing $exe" }

# --- Installer -----------------------------------------------------------------------------------
function Find-Makensis {
  $cmd = Get-Command makensis -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }
  $candidates = @(
    (Join-Path $env:LOCALAPPDATA "tauri/NSIS/makensis.exe"),
    (Join-Path $env:LOCALAPPDATA "tauri/NSIS-3.13/makensis.exe"),
    (Join-Path ${env:ProgramFiles(x86)} "NSIS/makensis.exe"),
    (Join-Path $env:ProgramFiles "NSIS/makensis.exe")
  )
  foreach ($c in $candidates) { if (Test-Path $c) { return $c } }
  throw "makensis not found (install NSIS: winget install NSIS.NSIS)"
}
$makensis = Find-Makensis
$outDir = Join-Path $TargetDir "release/installer"
New-Item -ItemType Directory -Force $outDir | Out-Null
$setupName = "Choc_${version}_x64-setup.exe"
$setup = Join-Path $outDir $setupName
if (Test-Path $setup) { Remove-Item $setup }
# Sparse package (notifications), signed with the CN=ChocDev certificate of this machine.
& (Join-Path $root "packaging/pack-msix.ps1") -Version $numeric.Value -OutDir $outDir
$msix = Join-Path $outDir "choc.msix"
$cer = Join-Path $outDir "ChocDev.cer"
& $makensis /V2 /INPUTCHARSET UTF8 "/DVERSION=$version" "/DVIVERSION=$($numeric.Value).0" "/DEXE=$exe" "/DOUTFILE=$setup" "/DMSIX=$msix" "/DCER=$cer" "packaging/installer.nsi"
if ($LASTEXITCODE -ne 0) { throw "makensis failed" }

# --- Signature -----------------------------------------------------------------------------------
cargo build --release --quiet --manifest-path tools/sign/Cargo.toml
if ($LASTEXITCODE -ne 0) { throw "building tools/sign failed" }
& (Join-Path $root "tools/sign/target/release/choc-sign.exe") $keyPath $setup
if ($LASTEXITCODE -ne 0) { throw "signing failed" }
$sig = "$setup.sig"

# The native updater's own check (updater::verify with its embedded key, the web's key too).
$env:CHOC_VERIFY_FILE = $setup
$env:CHOC_VERIFY_SIG = $sig
cargo test --quiet --manifest-path native/Cargo.toml --bin choc-native updater::tests::release_artifact_verifies -- --ignored --exact
$testExit = $LASTEXITCODE
Remove-Item Env:CHOC_VERIFY_FILE, Env:CHOC_VERIFY_SIG
if ($testExit -ne 0) { throw "the signature does not verify with the updater's key" }
Write-Host "Signature verified with the updater's public key." -ForegroundColor Green

# --- latest.json ---------------------------------------------------------------------------------
$signature = (Get-Content $sig -Raw).Trim()
$asset = [ordered]@{
  signature = $signature
  url       = "https://github.com/$Repo/releases/download/$tag/$setupName"
}
$latest = [ordered]@{
  version   = $version
  notes     = $Notes
  pub_date  = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
  platforms = [ordered]@{
    "windows-x86_64-native" = $asset
    "windows-x86_64"        = $asset
  }
}
$latestPath = Join-Path $outDir "latest.json"
# UTF-8 without BOM (Windows PowerShell's Set-Content would add one).
[IO.File]::WriteAllText($latestPath, ($latest | ConvertTo-Json -Depth 5))

# The url must point at this repo's release asset (v0.3.9 shipped a broken one and every update 404ed).
$expectedUrl = "https://github.com/$Repo/releases/download/$tag/$setupName"
$written = Get-Content $latestPath -Raw | ConvertFrom-Json
foreach ($key in "windows-x86_64-native", "windows-x86_64") {
  $p = $written.platforms.$key
  if (-not $p -or $p.url -ne $expectedUrl -or -not $p.signature) { throw "latest.json: bad entry for $key" }
}
if ($written.version -ne $version) { throw "latest.json: version $($written.version) is not $version" }

Write-Host "Installer: $setup"
Write-Host "Signature: $sig"
Write-Host "Manifest:  $latestPath"

if ($DryRun) {
  Write-Host "Dry run: not publishing $tag." -ForegroundColor Yellow
  return
}

# --- Publish -------------------------------------------------------------------------------------
$title = "Choc $version"
$body = if ($Notes) { $Notes } else { "Choc $version" }
gh release create $tag $setup $sig $latestPath --repo $Repo --title $title --notes $body
if ($LASTEXITCODE -ne 0) { throw "gh release create failed" }
Write-Host "Published $tag to https://github.com/$Repo/releases/tag/$tag"

# --- Check what installed copies will see --------------------------------------------------------
# The app reads releases/latest/download/latest.json and downloads exactly the url inside it.
$endpoint = "https://github.com/$Repo/releases/latest/download/latest.json"
$live = $null
foreach ($try in 1..6) {
  try {
    $live = Invoke-RestMethod -Uri $endpoint -Headers @{ "Cache-Control" = "no-cache" }
    if ($live.version -eq $version) { break }
  } catch { }
  Start-Sleep -Seconds 5
}
if (-not $live -or $live.version -ne $version) { throw "the live latest.json does not show $version yet: check $endpoint" }
$url = $live.platforms."windows-x86_64-native".url
try {
  $head = Invoke-WebRequest -Uri $url -Method Head -UseBasicParsing -MaximumRedirection 5
  if ($head.StatusCode -ne 200) { throw "HTTP $($head.StatusCode)" }
} catch { throw "the installer url in the live latest.json does not download ($url): $_" }
Write-Host "Live latest.json shows $version and its installer url answers 200." -ForegroundColor Green
