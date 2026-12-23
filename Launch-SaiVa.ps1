<#
.SYNOPSIS
    One-click launcher for SaiVa AI on Windows.
.DESCRIPTION
    Checks OPENAI_API_KEY (prompting securely with a masked prompt if not set),
    lets you pick Safe Dry-Run or Live Desktop Control, starts saiva.exe daemon
    in the background, and opens the interactive saiva ui control center.
#>
[CmdletBinding()]
param(
    [ValidateSet("dry_run", "drive")]
    [string]$Mode
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$PackagedExe = Join-Path $RepoRoot "saiva.exe"
$ReleaseDir = Join-Path $RepoRoot "target\release"
$ReleaseExe = Join-Path $ReleaseDir "saiva.exe"

if (Test-Path $PackagedExe) {
    $Exe = $PackagedExe
    $ReleaseDir = $RepoRoot
} elseif (Test-Path $ReleaseExe) {
    $Exe = $ReleaseExe
} else {
    Write-Host "saiva.exe not found next to this script or in target\release. Building release binary..." -ForegroundColor Yellow
    Push-Location $RepoRoot
    cargo build --release --workspace
    Pop-Location
    $Exe = $ReleaseExe
}

Write-Host ""
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  SaiVa AI - Live Windows Voice Agent" -ForegroundColor White
Write-Host "========================================" -ForegroundColor Cyan
Write-Host ""

# 1. Check OPENAI_API_KEY (never printed or logged)
$hasKey = -not [string]::IsNullOrWhiteSpace($env:OPENAI_API_KEY)
if (-not $hasKey) {
    $userKey = [Environment]::GetEnvironmentVariable("OPENAI_API_KEY", "User")
    if (-not [string]::IsNullOrWhiteSpace($userKey)) {
        $env:OPENAI_API_KEY = $userKey
        $hasKey = $true
    }
}

if ($hasKey) {
    Write-Host "[OK] OPENAI_API_KEY detected -> brain will use openai:gpt-4o-mini" -ForegroundColor Green
} else {
    Write-Host "OPENAI_API_KEY is not set." -ForegroundColor Yellow
    $sec = Read-Host -AsSecureString "Paste your OpenAI API key (masked), or press Enter for local demo mode"
    $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec)
    try {
        $plain = [Runtime.InteropServices.Marshal]::PtrToStringAuto($bstr)
    } finally {
        [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
    }
    if (-not [string]::IsNullOrWhiteSpace($plain)) {
        $env:OPENAI_API_KEY = $plain.Trim()
        $save = Read-Host "Save OPENAI_API_KEY to your Windows User environment? [Y/n]"
        if ([string]::IsNullOrWhiteSpace($save) -or $save -match '^[Yy]') {
            [Environment]::SetEnvironmentVariable("OPENAI_API_KEY", $env:OPENAI_API_KEY, "User")
            Write-Host "[OK] Saved OPENAI_API_KEY to Windows User environment." -ForegroundColor Green
        }
        Write-Host "[OK] Brain set to openai:gpt-4o-mini" -ForegroundColor Green
    } else {
        Write-Host "[INFO] Continuing in local demo mode (fake:demo + parakeet:v3 STT)." -ForegroundColor DarkCyan
    }
}

# 2. Pick execution mode
if (-not $Mode) {
    Write-Host ""
    Write-Host "Choose execution mode:" -ForegroundColor White
    Write-Host "  [1] Safe Dry-Run (plans actions without clicking/typing) [default]"
    Write-Host "  [2] Live Desktop Control (drive mode - executes actions on screen)"
    $choice = Read-Host "Selection [1/2]"
    if ($choice -eq "2") {
        $Mode = "drive"
    } else {
        $Mode = "dry_run"
    }
}

# 3. Restart daemon cleanly so it picks up the chosen mode and API key
$existing = Get-Process -Name "saiva" -ErrorAction SilentlyContinue
if ($existing) {
    Write-Host "Stopping existing saiva daemon..." -ForegroundColor DarkGray
    $existing | Stop-Process -Force
    Start-Sleep -Milliseconds 400
}

Write-Host "Starting SaiVa daemon (mode: $Mode)..." -ForegroundColor Cyan
$proc = Start-Process -FilePath $Exe -ArgumentList "daemon", "--mode", $Mode -WorkingDirectory $ReleaseDir -WindowStyle Hidden -PassThru

# Wait for Named Pipe to come online (parakeet:v3 takes ~1-2s to load)
$ready = $false
$prevEap = $ErrorActionPreference
$ErrorActionPreference = "Continue"
for ($i = 0; $i -lt 40; $i++) {
    Start-Sleep -Milliseconds 250
    $out = & $Exe --json status 2>$null
    if ($LASTEXITCODE -eq 0 -and $out) {
        $null = & $Exe --json listen 2>$null
        $ready = $true
        break
    }
}
$ErrorActionPreference = $prevEap

if ($ready) {
    Write-Host "[OK] SaiVa daemon running (PID $($proc.Id)) - HUD pill is live at top-center!" -ForegroundColor Green
} else {
    Write-Host "[WARN] Daemon started (PID $($proc.Id)), opening UI..." -ForegroundColor Yellow
}

# 4. Open interactive control center
& $Exe ui
