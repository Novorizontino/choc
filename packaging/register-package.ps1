<#
.SYNOPSIS
  Registers Choc's sparse package (choc.msix) so choc.exe can read Windows notifications.

.DESCRIPTION
  The installer copies this script, choc.msix and ChocDev.cer next to choc.exe and runs it.
  1. The package is signed with Choc's self-signed certificate, which Windows must trust in
     LocalMachine\TrustedPeople. That is the only step that needs admin: a UAC prompt, once per
     certificate. With -NoPrompt (updates, silent installs) an untrusted certificate stops here.
  2. Add-AppxPackage -ExternalLocation <this folder>, for the current user, unless that version
     is already registered.

  Exit codes: 0 registered, 2 certificate not trusted (-CheckOnly / -NoPrompt), 3 elevation
  refused or failed, 4 Add-AppxPackage failed, 5 files missing.
#>
param(
  # Only says whether the certificate is trusted (0) or not (2).
  [switch]$CheckOnly,
  # Never asks for elevation.
  [switch]$NoPrompt,
  # The folder with choc.exe (the package's external location).
  [string]$ExeDir = $PSScriptRoot,
  [string]$Msix = (Join-Path $PSScriptRoot 'choc.msix'),
  [string]$Cer = (Join-Path $PSScriptRoot 'ChocDev.cer'),
  # Removes any registered Choc.Bar first (developer use: same version, new content).
  [switch]$Replace,
  # Choc's settings ("Registrar pacote"): once registered, quit the Choc with this process id and
  # start it again, since package identity is given when a process starts.
  [int]$RestartPid = 0
)

$ErrorActionPreference = 'Stop'
$PackageName = 'Choc.Bar'

function Say($msg) { Write-Host $msg }

foreach ($f in @($Msix, $Cer, (Join-Path $ExeDir 'choc.exe'))) {
  if (-not (Test-Path -LiteralPath $f)) { Say "Missing: $f"; exit 5 }
}

# --- Certificate -------------------------------------------------------------------------------
$x509 = New-Object Security.Cryptography.X509Certificates.X509Certificate2 -ArgumentList (Resolve-Path -LiteralPath $Cer).Path
function Test-Trusted { [bool](Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object { $_.Thumbprint -eq $x509.Thumbprint }) }

if (-not (Test-Trusted)) {
  if ($CheckOnly -or $NoPrompt) { Say 'Certificate not trusted yet.'; exit 2 }
  Say 'Trusting the certificate in LocalMachine\TrustedPeople (UAC prompt)'
  # The certificate goes in as base64, so no path quoting is involved in the elevated command.
  $b64 = [Convert]::ToBase64String($x509.RawData)
  $cmd = "`$s = New-Object Security.Cryptography.X509Certificates.X509Store 'TrustedPeople','LocalMachine'; " +
    "`$s.Open('ReadWrite'); `$s.Add((New-Object Security.Cryptography.X509Certificates.X509Certificate2 -ArgumentList (,[Convert]::FromBase64String('$b64')))); `$s.Close()"
  $enc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($cmd))
  try {
    Start-Process powershell.exe -Verb RunAs -Wait -WindowStyle Hidden `
      -ArgumentList @('-NoProfile', '-NonInteractive', '-EncodedCommand', $enc)
  } catch {
    Say "Elevation refused: $($_.Exception.Message)"; exit 3
  }
  if (-not (Test-Trusted)) { Say 'The certificate is still not trusted.'; exit 3 }
}
if ($CheckOnly) { exit 0 }

# --- Register ----------------------------------------------------------------------------------
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $Msix).Path)
try {
  $reader = New-Object IO.StreamReader ($zip.GetEntry('AppxManifest.xml').Open())
  [xml]$manifest = $reader.ReadToEnd()
  $reader.Close()
} finally { $zip.Dispose() }
$want = $manifest.Package.Identity.Version

$existing = Get-AppxPackage -Name $PackageName
if ($existing -and $Replace) {
  Say "Removing $($existing.PackageFullName)"
  $existing | Remove-AppxPackage
  $existing = $null
}
if ($existing -and "$($existing.Version)" -eq $want -and $RestartPid -le 0) {
  Say "Already registered: $($existing.PackageFullName)"
  exit 0
}

if (-not ($existing -and "$($existing.Version)" -eq $want)) {
  try {
    Add-AppxPackage -Path $Msix -ExternalLocation $ExeDir -ForceUpdateFromAnyVersion
  } catch {
    Say "Add-AppxPackage failed: $($_.Exception.Message)"; exit 4
  }
}
$pkg = Get-AppxPackage -Name $PackageName
if (-not $pkg) { Say 'The package is not listed after Add-AppxPackage.'; exit 4 }
Say "Registered: $($pkg.PackageFullName)"

if ($RestartPid -gt 0) {
  # Choc must be gone first: a second Choc only opens settings. `--quit` sets the quit event and
  # closes its handle (one kept open here would keep the event set for the new Choc).
  Start-Process -FilePath (Join-Path $ExeDir 'choc.exe') -ArgumentList '--quit' -Wait -WindowStyle Hidden
  Wait-Process -Id $RestartPid -Timeout 20 -ErrorAction SilentlyContinue
  Start-Process -FilePath (Join-Path $ExeDir 'choc.exe')
}
exit 0
