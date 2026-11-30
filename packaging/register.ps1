<#
.SYNOPSIS
  Registers Choc's sparse package so choc.exe gets package identity (needed to read Windows
  notifications through UserNotificationListener).

.DESCRIPTION
  1. Creates (once) a self-signed code-signing certificate CN=ChocDev in CurrentUser\My.
  2. Trusts it machine-wide (LocalMachine\TrustedPeople). Only this step needs admin: the script
     asks for elevation (UAC) just for it, so the package itself is registered for YOU.
  3. Packs packaging\AppxManifest.xml + Assets with makeappx and signs it with signtool
     (both from the Windows SDK).
  4. Add-AppxPackage -ExternalLocation <folder of choc.exe>.

  Run it from a normal (non-elevated) PowerShell:
    powershell -ExecutionPolicy Bypass -File packaging\register.ps1
    powershell -ExecutionPolicy Bypass -File packaging\register.ps1 -ExeDir C:\some\folder\with\choc.exe

  Restart Choc afterwards. Re-run after changing AppxManifest.xml; rebuilding choc.exe does not
  require re-registering.
#>
param(
  # Folder that contains choc.exe (the package's external location): the installed Choc by default.
  [string]$ExeDir = (Join-Path $env:LOCALAPPDATA 'Choc')
)

$ErrorActionPreference = 'Stop'
$Subject = 'CN=ChocDev'
$PackageName = 'Choc.Bar'

function Fail($msg) { Write-Host "ERROR: $msg" -ForegroundColor Red; exit 1 }

# --- Inputs ------------------------------------------------------------------------------------
if (-not (Test-Path $ExeDir)) { Fail "Folder not found: $ExeDir (build Choc first)" }
$ExeDir = (Resolve-Path $ExeDir).Path
if (-not (Test-Path (Join-Path $ExeDir 'choc.exe'))) { Fail "choc.exe not found in $ExeDir (build Choc first)" }

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
  [Security.Principal.WindowsBuiltInRole]::Administrator)
if ($isAdmin) {
  Write-Host 'Note: running elevated. The package is registered for the elevated account; run from a normal shell if that is a different user.' -ForegroundColor Yellow
}

# --- Windows SDK tools -------------------------------------------------------------------------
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
  return $null
}

$makeappx = Find-SdkTool 'makeappx.exe'
$signtool = Find-SdkTool 'signtool.exe'
if (-not $makeappx -or -not $signtool) {
  Write-Host 'makeappx.exe / signtool.exe not found. They come with the Windows SDK. Install it with:' -ForegroundColor Red
  Write-Host '  winget install --id Microsoft.WindowsSDK.10.0.26100 -e'
  Write-Host 'or the Visual Studio Installer (Individual components > Windows 11 SDK), then run this script again.'
  exit 1
}
Write-Host "makeappx: $makeappx"
Write-Host "signtool: $signtool"

# --- Certificate -------------------------------------------------------------------------------
$codeSigning = '1.3.6.1.5.5.7.3.3'
$cert = Get-ChildItem Cert:\CurrentUser\My |
  Where-Object { $_.Subject -eq $Subject -and $_.HasPrivateKey -and $_.NotAfter -gt (Get-Date) -and
    ($_.EnhancedKeyUsageList.ObjectId -contains $codeSigning) } |
  Sort-Object NotAfter -Descending | Select-Object -First 1
if (-not $cert) {
  Write-Host "Creating self-signed certificate $Subject in CurrentUser\My"
  $cert = New-SelfSignedCertificate -Type Custom -Subject $Subject -KeyUsage DigitalSignature `
    -FriendlyName 'Choc development signing' -CertStoreLocation Cert:\CurrentUser\My `
    -TextExtension @("2.5.29.37={text}$codeSigning", '2.5.29.19={text}') -NotAfter (Get-Date).AddYears(5)
}
Write-Host "Certificate: $($cert.Thumbprint)"

$out = Join-Path $PSScriptRoot 'out'
New-Item -ItemType Directory -Force $out | Out-Null
$cer = Join-Path $out 'ChocDev.cer'
Export-Certificate -Cert $cert -FilePath $cer -Force | Out-Null

$trusted = Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object { $_.Thumbprint -eq $cert.Thumbprint }
if (-not $trusted) {
  Write-Host 'Trusting the certificate in LocalMachine\TrustedPeople (needs admin: accept the UAC prompt)'
  $cmd = "Import-Certificate -FilePath '$cer' -CertStoreLocation Cert:\LocalMachine\TrustedPeople | Out-Null"
  try {
    Start-Process powershell.exe -Verb RunAs -Wait -WindowStyle Hidden `
      -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command', $cmd)
  } catch {
    Fail "Elevation was refused. As admin, run: Import-Certificate -FilePath '$cer' -CertStoreLocation Cert:\LocalMachine\TrustedPeople"
  }
  $trusted = Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object { $_.Thumbprint -eq $cert.Thumbprint }
  if (-not $trusted) { Fail 'The certificate is still not trusted in LocalMachine\TrustedPeople.' }
}

# --- Pack and sign -----------------------------------------------------------------------------
$stage = Join-Path $out 'stage'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item (Join-Path $PSScriptRoot 'AppxManifest.xml') $stage
Copy-Item (Join-Path $PSScriptRoot 'Assets') $stage -Recurse

$msix = Join-Path $out 'choc.msix'
& $makeappx pack /d $stage /p $msix /nv /o
if ($LASTEXITCODE -ne 0) { Fail "makeappx failed ($LASTEXITCODE)" }

& $signtool sign /fd SHA256 /sha1 $cert.Thumbprint /s My $msix
if ($LASTEXITCODE -ne 0) { Fail "signtool failed ($LASTEXITCODE)" }

# --- Register ----------------------------------------------------------------------------------
$existing = Get-AppxPackage -Name $PackageName
if ($existing) {
  Write-Host "Removing previous registration $($existing.PackageFullName)"
  $existing | Remove-AppxPackage
}
Write-Host "Registering $PackageName with external location $ExeDir"
Add-AppxPackage -Path $msix -ExternalLocation $ExeDir

$pkg = Get-AppxPackage -Name $PackageName
if (-not $pkg) { Fail 'Add-AppxPackage reported success but the package is not listed.' }
Write-Host "Registered: $($pkg.PackageFullName)" -ForegroundColor Green
Write-Host 'Restart Choc, open the notification center and allow access when asked.'
Write-Host 'If access is denied later: Settings > Privacy & security > Notifications > let apps access your notifications.'
