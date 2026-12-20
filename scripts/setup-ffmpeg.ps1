<#
.SYNOPSIS
    Checks or installs an AMD AMF-enabled FFmpeg build (with vsrc_amf, gfxcapture, and av1_amf).
.DESCRIPTION
    Verifies ffmpeg and ffprobe on PATH and checks that the active FFmpeg binary
    exposes vsrc_amf, gfxcapture, and av1_amf. When missing and -CheckOnly is not set,
    installs Gyan.FFmpeg (full build) via winget.
#>
[CmdletBinding()]
param(
    [switch]$CheckOnly,
    [switch]$Yes
)

$ErrorActionPreference = 'Stop'

function Test-FfmpegCapabilities {
    $ffmpegCmd = Get-Command ffmpeg -ErrorAction SilentlyContinue
    $ffprobeCmd = Get-Command ffprobe -ErrorAction SilentlyContinue
    if (-not $ffmpegCmd -or -not $ffprobeCmd) {
        return [pscustomobject]@{
            Ok      = $false
            Missing = @('ffmpeg/ffprobe on PATH')
            Source  = $null
        }
    }

    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $filters = (& $ffmpegCmd.Source -hide_banner -filters 2>$null)
        $filtersExit = $LASTEXITCODE
        $encoders = (& $ffmpegCmd.Source -hide_banner -encoders 2>$null)
        $encodersExit = $LASTEXITCODE
        & $ffprobeCmd.Source -version 2>$null | Out-Null
        $ffprobeExit = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevEap
    }
    if ($filtersExit -ne 0 -or $encodersExit -ne 0) {
        $code = if ($filtersExit -ne 0) { $filtersExit } else { $encodersExit }
        return [pscustomobject]@{
            Ok      = $false
            Missing = @("working ffmpeg binary (exit code $code)")
            Source  = $ffmpegCmd.Source
        }
    }
    if ($ffprobeExit -ne 0) {
        return [pscustomobject]@{
            Ok      = $false
            Missing = @("working ffprobe binary (exit code $ffprobeExit)")
            Source  = $ffprobeCmd.Source
        }
    }
    $filterNames = @{}
    foreach ($line in $filters) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        $parts = ($line.Trim() -split '\s+')
        if ($parts.Count -ge 2) { $filterNames[$parts[1]] = $true }
    }
    $encoderNames = @{}
    foreach ($line in $encoders) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        $parts = ($line.Trim() -split '\s+')
        if ($parts.Count -ge 2) { $encoderNames[$parts[1]] = $true }
    }

    $missing = @()
    if (-not $filterNames.ContainsKey('vsrc_amf')) { $missing += 'vsrc_amf' }
    if (-not $filterNames.ContainsKey('gfxcapture')) { $missing += 'gfxcapture' }
    if (-not $encoderNames.ContainsKey('av1_amf')) { $missing += 'av1_amf' }

    return [pscustomobject]@{
        Ok      = ($missing.Count -eq 0)
        Missing = $missing
        Source  = $ffmpegCmd.Source
    }
}

$status = Test-FfmpegCapabilities
if ($status.Ok) {
    Write-Host "[OK] FFmpeg ready at $($status.Source) (vsrc_amf, gfxcapture, av1_amf verified)." -ForegroundColor Green
    exit 0
}

Write-Host "[WARN] Missing FFmpeg requirements: $($status.Missing -join ', ')" -ForegroundColor Yellow
if ($CheckOnly) {
    Write-Host "Install an AMF-enabled build (e.g. 'winget install --id Gyan.FFmpeg -e') and restart your shell."
    exit 1
}

if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
    [Console]::Error.WriteLine("[ERROR] winget was not found. Install Gyan.FFmpeg full build manually from https://www.gyan.dev/ffmpeg/builds/ and add its bin\ folder to PATH.")
    exit 1
}

if (-not $Yes) {
    $reply = Read-Host "Install Gyan.FFmpeg (full AMF build) via winget now? [y/N]"
    if ($reply.Trim() -notmatch '^(y|yes)$') {
        Write-Host "Cancelled."
        exit 1
    }
}

Write-Host "Installing Gyan.FFmpeg via winget..." -ForegroundColor Cyan
winget install --id Gyan.FFmpeg --exact --source winget --accept-package-agreements --accept-source-agreements
if ($LASTEXITCODE -ne 0) {
    $code = $LASTEXITCODE
    [Console]::Error.WriteLine("[ERROR] winget install failed with exit code $code.")
    exit $code
}

Write-Host "Done. Open a new terminal (or restart rec) so updated PATH entries take effect, then re-run scripts\setup-ffmpeg.ps1 -CheckOnly." -ForegroundColor Green
