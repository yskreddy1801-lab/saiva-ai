<#
.SYNOPSIS
    Build a reproducible SaiVa Windows release ZIP with SHA-256 checksums.
.DESCRIPTION
    Packs saiva.exe, Launch-SaiVa.ps1, LICENSE, README.md, docs/, and the
    install/uninstall scripts. Does not download models, sign binaries, or
    write secrets. Run from the repository root after `cargo build --release -p saiva-cli`.
#>
[CmdletBinding()]
param(
    [string]$Binary = "",
    [string]$OutDir = "",
    [string]$Version = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
if (-not $Binary) {
    $Binary = Join-Path $RepoRoot "target\release\saiva.exe"
}
if (-not (Test-Path $Binary)) {
    throw "saiva.exe not found at $Binary. Build with: cargo build --release -p saiva-cli"
}
if (-not $Version) {
    $Version = (Select-String -Path (Join-Path $RepoRoot "Cargo.toml") -Pattern '^version\s*=' | Select-Object -First 1).Line
    if ($Version -match '"([^"]+)"') { $Version = $Matches[1] } else { $Version = "0.1.0" }
}
if (-not $OutDir) {
    $OutDir = Join-Path $RepoRoot "dist"
}

$stageName = "SaiVa-$Version-windows-x64"
$stage = Join-Path $OutDir $stageName
if (Test-Path $stage) {
    Remove-Item -Recurse -Force $stage
}
New-Item -ItemType Directory -Path $stage | Out-Null
New-Item -ItemType Directory -Path (Join-Path $stage "docs") | Out-Null

Copy-Item $Binary (Join-Path $stage "saiva.exe")
Copy-Item (Join-Path $RepoRoot "Launch-SaiVa.ps1") (Join-Path $stage "Launch-SaiVa.ps1")
Copy-Item (Join-Path $RepoRoot "LICENSE") (Join-Path $stage "LICENSE")
Copy-Item (Join-Path $RepoRoot "README.md") (Join-Path $stage "README.md")
Copy-Item (Join-Path $RepoRoot "docs\*") (Join-Path $stage "docs") -Recurse
Copy-Item (Join-Path $RepoRoot "scripts\Install-SaiVa.ps1") (Join-Path $stage "Install-SaiVa.ps1")
Copy-Item (Join-Path $RepoRoot "scripts\Uninstall-SaiVa.ps1") (Join-Path $stage "Uninstall-SaiVa.ps1")

$zip = Join-Path $OutDir "$stageName.zip"
if (Test-Path $zip) {
    Remove-Item -Force $zip
}
Compress-Archive -Path $stage -DestinationPath $zip

$hashLines = @()
Get-ChildItem -Path $stage -Recurse -File | ForEach-Object {
    $hash = (Get-FileHash -Algorithm SHA256 -Path $_.FullName).Hash.ToLowerInvariant()
    $rel = $_.FullName.Substring($stage.Length).TrimStart('\', '/')
    $hashLines += "$hash  $stageName/$rel"
}
$zipHash = (Get-FileHash -Algorithm SHA256 -Path $zip).Hash.ToLowerInvariant()
$hashLines += "$zipHash  $stageName.zip"
$sums = Join-Path $OutDir "SHA256SUMS.txt"
$hashLines | Set-Content -Path $sums -Encoding ascii

Write-Host "Wrote $zip"
Write-Host "Wrote $sums"
