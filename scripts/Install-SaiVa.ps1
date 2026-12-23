<#
.SYNOPSIS
    Install a packaged SaiVa Windows ZIP or extracted folder for the current user.
.DESCRIPTION
    Copies files to %LOCALAPPDATA%\SaiVa and optionally creates a Start Menu shortcut.
    Does not install an auto-updater, write API keys, or download models.
#>
[CmdletBinding()]
param(
    [string]$Source = "",
    [switch]$StartMenuShortcut
)

$ErrorActionPreference = "Stop"
if (-not $Source) {
    $Source = Split-Path -Parent $MyInvocation.MyCommand.Path
}
$exe = Join-Path $Source "saiva.exe"
if (-not (Test-Path $exe)) {
    throw "saiva.exe not found in $Source"
}

$dest = Join-Path $env:LOCALAPPDATA "SaiVa"
New-Item -ItemType Directory -Path $dest -Force | Out-Null
Copy-Item -Path (Join-Path $Source "*") -Destination $dest -Recurse -Force

if ($StartMenuShortcut) {
    $programs = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
    $lnkPath = Join-Path $programs "SaiVa.lnk"
    $shell = New-Object -ComObject WScript.Shell
    $lnk = $shell.CreateShortcut($lnkPath)
    $lnk.TargetPath = Join-Path $dest "saiva.exe"
    $lnk.Arguments = "daemon --mode drive"
    $lnk.WorkingDirectory = $dest
    $lnk.Save()
}

Write-Host "Installed SaiVa to $dest"
Write-Host "Next: download the free STT model, then launch:"
Write-Host "  `"$dest\saiva.exe`" models download parakeet:v3"
Write-Host "  powershell -File `"$dest\Launch-SaiVa.ps1`""
Write-Host "Uninstall with: powershell -File `"$dest\Uninstall-SaiVa.ps1`""
