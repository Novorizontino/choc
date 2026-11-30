# Builds a signed Choc installer and publishes it as a release on the public repo (Novorizontino/choc),
# with the latest.json the in-app updater reads (tauri.conf.json > plugins.updater).
#
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "What changed"
#
# Before a new release, bump "version" in src-tauri/tauri.conf.json (and Cargo.toml).
# Needs: gh logged in, the signing key at ~/.tauri/choc.key (back it up: without it, installed
# copies can never be updated again).
param(
  [string]$Notes = "",
  [string]$Repo = "Novorizontino/choc"
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$conf = Get-Content "src-tauri/tauri.conf.json" -Raw | ConvertFrom-Json
$version = $conf.version
$tag = "v$version"
Write-Host "Choc $version"

$keyPath = Join-Path $HOME ".tauri/choc.key"
if (-not (Test-Path $keyPath)) { throw "Signing key not found: $keyPath" }
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content $keyPath -Raw
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ""

npx tauri build
if ($LASTEXITCODE -ne 0) { throw "tauri build failed" }

$nsis = "src-tauri/target/release/bundle/nsis"
$setupName = "Choc_${version}_x64-setup.exe"
$setup = Join-Path $nsis $setupName
$sig = "$setup.sig"
if (-not (Test-Path $sig)) { throw "Missing signature $sig (createUpdaterArtifacts / signing key)" }

$latest = [ordered]@{
  version   = $version
  notes     = $Notes
  pub_date  = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
  platforms = [ordered]@{
    "windows-x86_64" = [ordered]@{
      signature = (Get-Content $sig -Raw).Trim()
      url       = "https://github.com/$Repo/releases/download/$tag/$setupName"
    }
  }
}
$latestPath = Join-Path $nsis "latest.json"
# UTF-8 without BOM (Windows PowerShell's Set-Content would add one).
[IO.File]::WriteAllText((Resolve-Path $nsis).Path + "\latest.json", ($latest | ConvertTo-Json -Depth 5))

$title = "Choc $version"
$body = if ($Notes) { $Notes } else { "Choc $version" }
gh release create $tag $setup $sig $latestPath --repo $Repo --title $title --notes $body
if ($LASTEXITCODE -ne 0) { throw "gh release create failed" }
Write-Host "Published $tag to https://github.com/$Repo/releases/tag/$tag"
