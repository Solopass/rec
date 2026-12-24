<#
.SYNOPSIS
    Runs the full local `rec` verification suite (optional build, CLI smoke checks, preset comparison, and multi-monitor tests).
.DESCRIPTION
    Designed for Antigravity or manual runs on Windows. Writes all reports under test-comparisons\<timestamp>\.
#>
[CmdletBinding()]
param(
    [string]$ConfigPath = "rec.toml",
    [string]$ExePath = "target\release\rec.exe",
    [int[]]$MonitorIndices = @(0, 1),
    [ValidateRange(1, 30)]
    [int]$Seconds = 4,
    [switch]$Build,
    [switch]$OpenReports
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
$rootOut = Join-Path "test-comparisons" "suite-$stamp"
New-Item -ItemType Directory -Path $rootOut -Force | Out-Null

$summary = New-Object System.Collections.Generic.List[object]

function Run-Step {
    param(
        [string]$Name,
        [scriptblock]$Action
    )
    Write-Host "`n>>> $Name" -ForegroundColor Cyan
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $ok = $true
    $detail = ""
    try {
        $detail = (& $Action | Out-String).Trim()
    } catch {
        $ok = $false
        $detail = $_.Exception.Message
    }
    $sw.Stop()
    $status = if ($ok) { "PASS" } else { "FAIL" }
    Write-Host "[$status] $Name ($([math]::Round($sw.Elapsed.TotalSeconds, 1))s)" -ForegroundColor $(if ($ok) { "Green" } else { "Red" })
    $summary.Add([pscustomobject]@{
        step       = $Name
        status     = $status
        elapsed_s  = [math]::Round($sw.Elapsed.TotalSeconds, 2)
        detail     = $detail
    })
}

if ($Build -or -not (Test-Path $ExePath)) {
    Run-Step "cargo build --release" {
        $env:RUSTUP_HOME = "D:\AI\Cache\rustup"
        $env:CARGO_HOME = "D:\AI\Cache\cargo"
        $cargo = "D:\AI\Cache\cargo\bin\cargo.exe"
        if (-not (Test-Path $cargo)) { $cargo = "cargo" }
        $prev = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        try {
            & $cargo build --release 2>&1
            $code = $LASTEXITCODE
        } finally {
            $ErrorActionPreference = $prev
        }
        if ($code -ne 0) { throw "cargo build --release exited with $code" }
        "built $ExePath"
    }
}

$exeFull = (Resolve-Path $ExePath).Path

Run-Step "CLI smoke (--help, devices, dry-run)" {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        & $exeFull --help | Out-Null; if ($LASTEXITCODE -ne 0) { throw "--help failed ($LASTEXITCODE)" }
        & $exeFull devices | Out-Null; if ($LASTEXITCODE -ne 0) { throw "devices failed ($LASTEXITCODE)" }
        & $exeFull -c $ConfigPath dry-run | Out-Null; if ($LASTEXITCODE -ne 0) { throw "dry-run failed ($LASTEXITCODE)" }
    } finally {
        $ErrorActionPreference = $prev
    }
    "help/devices/dry-run ok"
}

$presetsOut = Join-Path $rootOut "presets"
Run-Step "compare-presets.ps1 (HDR + codec matrix)" {
    $argsMap = @{
        ConfigPath = $ConfigPath
        ExePath    = $ExePath
        OutputDir  = $presetsOut
        Seconds    = $Seconds
    }
    if ($OpenReports) { $argsMap["OpenReport"] = $true }
    $global:LASTEXITCODE = 0
    & (Join-Path $PSScriptRoot "compare-presets.ps1") @argsMap
    if ($LASTEXITCODE -ne 0) { throw "one or more preset checks failed; see $presetsOut\report.html" }
    "report: $(Join-Path $presetsOut 'report.html')"
}

$monitorsOut = Join-Path $rootOut "monitors"
Run-Step "test-monitors.ps1 (monitors $($MonitorIndices -join ', '))" {
    $argsMap = @{
        ConfigPath     = $ConfigPath
        ExePath        = $ExePath
        MonitorIndices = $MonitorIndices
        OutputDir      = $monitorsOut
        Seconds        = $Seconds
    }
    if ($OpenReports) { $argsMap["OpenReport"] = $true }
    $global:LASTEXITCODE = 0
    & (Join-Path $PSScriptRoot "test-monitors.ps1") @argsMap
    if ($LASTEXITCODE -ne 0) { throw "one or more monitor checks failed; see $monitorsOut\report.html" }
    "report: $(Join-Path $monitorsOut 'report.html')"
}

$summaryPath = Join-Path $rootOut "summary.json"
ConvertTo-Json -InputObject ($summary.ToArray()) -Depth 4 | Set-Content -Path $summaryPath -Encoding UTF8

Write-Host "`n=== Suite Summary ===" -ForegroundColor Cyan
$summary | Format-Table step, status, elapsed_s -AutoSize
Write-Host "Summary JSON: $summaryPath"
Write-Host "Presets HTML: $(Join-Path $presetsOut 'report.html')"
Write-Host "Monitors HTML: $(Join-Path $monitorsOut 'report.html')"

$failed = @($summary | Where-Object { $_.status -ne "PASS" }).Count
if ($failed -gt 0) { exit 1 }
