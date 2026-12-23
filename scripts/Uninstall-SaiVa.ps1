<#
.SYNOPSIS
    Remove a per-user SaiVa install created by Install-SaiVa.ps1.
.DESCRIPTION
    Deletes %LOCALAPPDATA%\SaiVa and the optional Start Menu shortcut.
    Pass -RemoveUserData to also delete voiceprints, audit logs, and downloaded models
    under %USERPROFILE%\.saiva. Secrets and .env files are never created by the installer.
#>
[CmdletBinding()]
param(
    [switch]$RemoveUserData
)

$ErrorActionPreference = "Stop"
$dest = Join-Path $env:LOCALAPPDATA "SaiVa"
$lnk = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\SaiVa.lnk"

Get-Process -Name "saiva" -ErrorAction SilentlyContinue | Stop-Process -Force
if (Test-Path $lnk) {
    Remove-Item -Force $lnk
}
if (Test-Path $dest) {
    Remove-Item -Recurse -Force $dest
    Write-Host "Removed $dest"
} else {
    Write-Host "No install found at $dest"
}

if ($RemoveUserData) {
    $userData = Join-Path $env:USERPROFILE ".saiva"
    if (Test-Path $userData) {
        Remove-Item -Recurse -Force $userData
        Write-Host "Removed $userData"
    }
}
