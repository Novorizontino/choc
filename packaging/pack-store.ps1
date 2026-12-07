<#
.SYNOPSIS
  Builds Choc's full MSIX package for the Microsoft Store and signs it locally (CN=ChocDev) for testing.

.DESCRIPTION
  Builds choc-native with the cargo feature "store" (no self-updater, StartupTask autostart, no
  sparse identity in the exe manifest) into its own target dir, stages choc.exe + the manifest from
  packaging\store + Assets, packs Choc-<version>-store.msix and signs it with the CN=ChocDev
  certificate from CurrentUser\My (the same one pack-msix.ps1 uses; it is NOT created here).

  The signed package is only for local tests. The Store re-signs what you upload, and the identity
  in store\AppxManifest.xml must first be replaced with the one Partner Center assigns.

    powershell -ExecutionPolicy Bypass -File packaging\pack-store.ps1
#>
param(
  # App version, x.y.z or x.y.z.w. Default: native\Cargo.toml.
  [string]$Version,
  [string]$OutDir = (Join-Path $PSScriptRoot 'out\store'),
  # Separate from native\target so a running choc.exe there never blocks the build.
  [string]$TargetDir = (Join-Path $PSScriptRoot '..\native\target-store'),
  [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$Subject = 'CN=ChocDev'
$native = (Resolve-Path (Join-Path $PSScriptRoot '..\native')).Path

if (-not $Version) {
  $line = Select-String -Path (Join-Path $native 'Cargo.toml') -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
  if (-not $line) { throw 'Could not read the version from native\Cargo.toml' }
  $Version = $line.Matches[0].Groups[1].Value
}
$m = [regex]::Match($Version, '^(\d+)\.(\d+)\.(\d+)(?:\.(\d+))?')
if (-not $m.Success) { throw "Bad version '$Version'" }
$pkgVersion = '{0}.{1}.{2}.{3}' -f $m.Groups[1].Value, $m.Groups[2].Value, $m.Groups[3].Value,
  $(if ($m.Groups[4].Success) { $m.Groups[4].Value } else { '0' })

function Find-SdkTool($name) {
  $roots = @("${env:ProgramFiles(x86)}\Windows Kits\10\bin", "$env:ProgramFiles\Windows Kits\10\bin")
  $arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }
  foreach ($root in $roots) {
    if (-not (Test-Path $root)) { continue }
    $hit = Get-ChildItem -Path $root -Directory -ErrorAction SilentlyContinue |
      Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
      Sort-Object { [version]$_.Name } -Descending |
      ForEach-Object { Join-Path $_.FullName "$arch\$name" } |
      Where-Object { Test-Path $_ } |
      Select-Object -First 1
    if ($hit) { return $hit }
  }
  $cmd = Get-Command $name -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }
  throw "$name not found: install the Windows SDK (winget install --id Microsoft.WindowsSDK.10.0.26100 -e)"
}
$makeappx = Find-SdkTool 'makeappx.exe'
$signtool = Find-SdkTool 'signtool.exe'

# --- Certificate (must already exist: run pack-msix.ps1 once to create it) -----------------------
$codeSigning = '1.3.6.1.5.5.7.3.3'
$cert = Get-ChildItem Cert:\CurrentUser\My |
  Where-Object { $_.Subject -eq $Subject -and $_.HasPrivateKey -and $_.NotAfter -gt (Get-Date) -and
    ($_.EnhancedKeyUsageList.ObjectId -contains $codeSigning) } |
  Sort-Object NotAfter -Descending | Select-Object -First 1
if (-not $cert) { throw "Certificate $Subject not found in CurrentUser\My (run packaging\pack-msix.ps1 once to create it)" }

# --- Build -------------------------------------------------------------------------------------
if (-not $SkipBuild) {
  Push-Location $native
  try {
    & cargo build --release --features store --target-dir $TargetDir
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
  } finally { Pop-Location }
}
New-Item -ItemType Directory -Force $TargetDir | Out-Null
$exe = Join-Path (Resolve-Path $TargetDir).Path 'release\choc-native.exe'
if (-not (Test-Path $exe)) { throw "$exe not found (run without -SkipBuild)" }

# --- Stage, pack, sign -------------------------------------------------------------------------
New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$stage = Join-Path $OutDir 'stage'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $exe (Join-Path $stage 'choc.exe')
Copy-Item (Join-Path $PSScriptRoot 'store\Assets') $stage -Recurse
$manifest = Get-Content (Join-Path $PSScriptRoot 'store\AppxManifest.xml') -Raw
$manifest = [regex]::Replace($manifest, '(<Identity\b[^>]*\bVersion=")[^"]+(")', "`${1}$pkgVersion`${2}")
[IO.File]::WriteAllText((Join-Path $stage 'AppxManifest.xml'), $manifest, (New-Object Text.UTF8Encoding $false))

$msix = Join-Path $OutDir "Choc-$Version-store.msix"
& $makeappx pack /d $stage /p $msix /nv /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw "makeappx failed ($LASTEXITCODE)" }
& $signtool sign /q /fd SHA256 /sha1 $cert.Thumbprint /s My $msix
if ($LASTEXITCODE -ne 0) { throw "signtool failed ($LASTEXITCODE)" }
Remove-Item -Recurse -Force $stage
$cer = Join-Path $OutDir 'ChocDev.cer'
Export-Certificate -Cert $cert -FilePath $cer -Force | Out-Null

Write-Host "Store package $pkgVersion signed by $($cert.Thumbprint):"
Write-Host "  $msix"
Write-Host @"

To test locally:
  1. Trust $cer in LocalMachine\TrustedPeople (admin, once; skip if already done for the sparse package).
  2. Quit the running Choc:  choc.exe --quit
  3. Add-AppxPackage '$msix'
  4. Start Choc from the Start menu.
Remove with:  Get-AppxPackage Choc.Store.Dev | Remove-AppxPackage
"@
