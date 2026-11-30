<#
.SYNOPSIS
  Developer shortcut: builds choc.msix (pack-msix.ps1) and registers it for a folder with choc.exe
  (register-package.ps1), so that choc.exe can read Windows notifications.

  The installer does the same with the choc.msix built by scripts\release.ps1. Run this from a
  normal (non-elevated) PowerShell:
    powershell -ExecutionPolicy Bypass -File packaging\register.ps1
    powershell -ExecutionPolicy Bypass -File packaging\register.ps1 -ExeDir C:\some\folder\with\choc.exe

  Restart Choc afterwards. Rebuilding choc.exe does not require registering again.
#>
param(
  # Folder that contains choc.exe (the package's external location): the installed Choc by default.
  [string]$ExeDir = (Join-Path $env:LOCALAPPDATA 'Choc')
)

$ErrorActionPreference = 'Stop'
if (-not (Test-Path (Join-Path $ExeDir 'choc.exe'))) { throw "choc.exe not found in $ExeDir" }
$ExeDir = (Resolve-Path $ExeDir).Path

$cargo = Get-Content (Join-Path $PSScriptRoot '..\native\Cargo.toml') -Raw
$version = [regex]::Match($cargo, '(?ms)^\[package\].*?^version\s*=\s*"([^"]+)"').Groups[1].Value

$out = Join-Path $PSScriptRoot 'out'
& (Join-Path $PSScriptRoot 'pack-msix.ps1') -Version $version -OutDir $out
& (Join-Path $PSScriptRoot 'register-package.ps1') -ExeDir $ExeDir -Replace `
  -Msix (Join-Path $out 'choc.msix') -Cer (Join-Path $out 'ChocDev.cer')
if ($LASTEXITCODE -ne 0) { throw "register-package.ps1 failed ($LASTEXITCODE)" }
Write-Host 'Restart Choc, open the notification center and allow access when asked.' -ForegroundColor Green
