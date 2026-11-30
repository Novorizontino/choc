<#
.SYNOPSIS
  Builds Choc's signed sparse package (choc.msix) and the public certificate (ChocDev.cer).

.DESCRIPTION
  The package gives choc.exe package identity, which UserNotificationListener (reading Windows
  notifications) requires. register-package.ps1 registers it next to choc.exe.

  Signs with the self-signed code-signing certificate CN=ChocDev in CurrentUser\My, created here
  once if missing. Keep it (export it with its private key): a new certificate makes every user
  trust it again (one UAC prompt) before notifications work.

  Needs makeappx.exe and signtool.exe (Windows SDK: winget install Microsoft.WindowsSDK.10.0.26100).

    powershell -ExecutionPolicy Bypass -File packaging\pack-msix.ps1 -Version 0.2.0 -OutDir out
#>
param(
  # App version, x.y.z or x.y.z.w (the package version must grow with each release).
  [Parameter(Mandatory = $true)][string]$Version,
  [Parameter(Mandatory = $true)][string]$OutDir
)

$ErrorActionPreference = 'Stop'
$Subject = 'CN=ChocDev'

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

# --- Certificate -------------------------------------------------------------------------------
$codeSigning = '1.3.6.1.5.5.7.3.3'
$cert = Get-ChildItem Cert:\CurrentUser\My |
  Where-Object { $_.Subject -eq $Subject -and $_.HasPrivateKey -and $_.NotAfter -gt (Get-Date) -and
    ($_.EnhancedKeyUsageList.ObjectId -contains $codeSigning) } |
  Sort-Object NotAfter -Descending | Select-Object -First 1
if (-not $cert) {
  Write-Host "Creating self-signed certificate $Subject in CurrentUser\My"
  $cert = New-SelfSignedCertificate -Type Custom -Subject $Subject -KeyUsage DigitalSignature `
    -FriendlyName 'Choc package signing' -CertStoreLocation Cert:\CurrentUser\My `
    -TextExtension @("2.5.29.37={text}$codeSigning", '2.5.29.19={text}') -NotAfter (Get-Date).AddYears(10)
}

New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$cer = Join-Path $OutDir 'ChocDev.cer'
Export-Certificate -Cert $cert -FilePath $cer -Force | Out-Null

# --- Pack and sign -----------------------------------------------------------------------------
$stage = Join-Path $OutDir 'msix-stage'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
$manifest = Get-Content (Join-Path $PSScriptRoot 'AppxManifest.xml') -Raw
$manifest = [regex]::Replace($manifest, '(<Identity\b[^>]*\bVersion=")[^"]+(")', "`${1}$pkgVersion`${2}")
[IO.File]::WriteAllText((Join-Path $stage 'AppxManifest.xml'), $manifest, (New-Object Text.UTF8Encoding $false))
Copy-Item (Join-Path $PSScriptRoot 'Assets') $stage -Recurse

$msix = Join-Path $OutDir 'choc.msix'
& $makeappx pack /d $stage /p $msix /nv /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw "makeappx failed ($LASTEXITCODE)" }
& $signtool sign /q /fd SHA256 /sha1 $cert.Thumbprint /s My $msix
if ($LASTEXITCODE -ne 0) { throw "signtool failed ($LASTEXITCODE)" }
Remove-Item -Recurse -Force $stage

Write-Host "Package $pkgVersion signed by $($cert.Thumbprint): $msix"
