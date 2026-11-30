<#
.SYNOPSIS
  Removes Choc's sparse package registration (choc.exe goes back to running without identity).

.PARAMETER RemoveCertificate
  Also deletes the CN=ChocDev certificate from CurrentUser\My and LocalMachine\TrustedPeople
  (the second one asks for elevation).

  powershell -ExecutionPolicy Bypass -File src-tauri\packaging\unregister.ps1 [-RemoveCertificate]
#>
param([switch]$RemoveCertificate)

$ErrorActionPreference = 'Stop'
$Subject = 'CN=ChocDev'

$pkg = Get-AppxPackage -Name 'Choc.Bar'
if ($pkg) {
  Write-Host "Removing $($pkg.PackageFullName)"
  $pkg | Remove-AppxPackage
} else {
  Write-Host 'Choc.Bar is not registered for this user.'
}

if ($RemoveCertificate) {
  $mine = Get-ChildItem Cert:\CurrentUser\My | Where-Object { $_.Subject -eq $Subject }
  $thumbs = @($mine | ForEach-Object { $_.Thumbprint })
  $mine | Remove-Item
  $machine = Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object { $_.Subject -eq $Subject }
  if ($machine) {
    Write-Host 'Removing the certificate from LocalMachine\TrustedPeople (accept the UAC prompt)'
    $cmd = "Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object { `$_.Subject -eq '$Subject' } | Remove-Item"
    Start-Process powershell.exe -Verb RunAs -Wait -WindowStyle Hidden `
      -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command', $cmd)
  }
  Write-Host "Certificates removed ($($thumbs.Count) from CurrentUser\My)."
}
Write-Host 'Done. Restart Choc.'
