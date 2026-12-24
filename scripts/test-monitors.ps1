<#
.SYNOPSIS
    Tests `rec` capture, preview, HDR backends, and short test encodes across multiple monitors (default: 0 and 1).
.DESCRIPTION
    Never modifies your active rec.toml or profiles. Creates temporary TOML copies with stream.key stripped,
    runs `dry-run`, `screenshot`, `preview`, and `test-encode` (+ `ffprobe` if on PATH) for each monitor index,
    and writes:
      - results.json  (structured per-monitor metrics for AI/Antigravity)
      - report.html   (visual side-by-side monitor comparison)
#>
[CmdletBinding()]
param(
    [string]$ConfigPath = "rec.toml",
    [string]$ExePath = "target\release\rec.exe",
    [int[]]$MonitorIndices = @(0, 1),
    [string]$OutputDir = "",
    [ValidateRange(1, 30)]
    [int]$Seconds = 4,
    [ValidateRange(320, 1280)]
    [int]$PreviewWidth = 640,
    [switch]$SkipHdrCompare,
    [switch]$SkipEncode,
    [switch]$OpenReport
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if (-not (Test-Path $ExePath)) {
    throw "rec.exe not found at '$ExePath'. Build it first with cargo build --release."
}
if (-not (Test-Path $ConfigPath)) {
    throw "Config file not found at '$ConfigPath'."
}

$exeFull = (Resolve-Path $ExePath).Path
$ffprobeCmd = Get-Command ffprobe -ErrorAction SilentlyContinue

if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $stamp = Get-Date -Format "yyyyMMdd_HHmmss"
    $OutputDir = Join-Path "test-comparisons" "monitors-$stamp"
}
New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null
$outFull = (Resolve-Path $OutputDir).Path
$tmpDir = Join-Path $outFull "configs"
New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null

function Strip-StreamKey {
    param([string]$Toml)
    return [regex]::Replace($Toml, '(?m)^(\s*key\s*=\s*)"[^"]*"', '$1""')
}

function Set-TomlKey {
    param(
        [string]$Toml,
        [string]$Section,
        [string]$Key,
        [string]$ValueLiteral
    )
    $secPattern = "(?ms)(^\[$([regex]::Escape($Section))\]\s*\r?\n)(.*?)(?=^\[|\z)"
    $match = [regex]::Match($Toml, $secPattern)
    if ($match.Success) {
        $header = $match.Groups[1].Value
        $body = $match.Groups[2].Value
        $keyPattern = "(?m)^(\s*$([regex]::Escape($Key))\s*=\s*).*$"
        if ([regex]::IsMatch($body, $keyPattern)) {
            $newBody = [regex]::Replace($body, $keyPattern, "`${1}$ValueLiteral")
        } else {
            if ($body.Length -gt 0 -and -not $body.EndsWith("`n")) { $body += "`r`n" }
            $newBody = "$body$Key = $ValueLiteral`r`n"
        }
        return $Toml.Substring(0, $match.Index) + $header + $newBody + $Toml.Substring($match.Index + $match.Length)
    }
    return ($Toml.TrimEnd() + "`r`n`r`n[$Section]`r`n$Key = $ValueLiteral`r`n")
}

function Invoke-Rec {
    param([string[]]$RecArgs)
    $outFile = [System.IO.Path]::GetTempFileName()
    $errFile = [System.IO.Path]::GetTempFileName()
    $quotedArgs = $RecArgs | ForEach-Object {
        if ($_ -eq "" -or $_ -match '[\s"]') {
            $escaped = [regex]::Replace($_, '(\\*)"', '$1$1\"')
            $escaped = [regex]::Replace($escaped, '(\\+)$', '$1$1')
            '"' + $escaped + '"'
        } else {
            $_
        }
    }
    try {
        $proc = Start-Process -FilePath $exeFull -ArgumentList $quotedArgs `
            -Wait -PassThru -NoNewWindow `
            -RedirectStandardOutput $outFile -RedirectStandardError $errFile
        $stdout = if (Test-Path $outFile) { [System.IO.File]::ReadAllText($outFile) } else { "" }
        $stderr = if (Test-Path $errFile) { [System.IO.File]::ReadAllText($errFile) } else { "" }
        $parts = @()
        if ($stdout.Trim() -ne "") { $parts += $stdout.Trim() }
        if ($stderr.Trim() -ne "") { $parts += $stderr.Trim() }
        $combined = $parts -join "`n"
        [pscustomobject]@{
            ExitCode = [int]$proc.ExitCode
            Output   = $combined
        }
    } finally {
        Remove-Item -Path $outFile, $errFile -Force -ErrorAction SilentlyContinue
    }
}

function Get-MkvProbeSummary {
    param([string]$MkvPath)
    if (-not $ffprobeCmd -or -not (Test-Path $MkvPath)) { return $null }
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $raw = & $ffprobeCmd.Source -v error -select_streams v:0 `
            -show_entries stream=codec_name,pix_fmt,width,height,color_space,color_transfer,color_primaries,r_frame_rate `
            -show_entries format=duration `
            -of json $MkvPath 2>$null
        $probeCode = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevPref
    }
    if ($probeCode -ne 0 -or [string]::IsNullOrWhiteSpace(($raw | Out-String))) { return $null }
    try {
        $obj = ($raw | Out-String) | ConvertFrom-Json
        $s = $obj.streams | Select-Object -First 1
        if (-not $s) { return $null }
        return [pscustomobject]@{
            codec           = $s.codec_name
            pix_fmt         = $s.pix_fmt
            resolution      = "$($s.width)x$($s.height)"
            fps             = $s.r_frame_rate
            color_space     = $s.color_space
            color_transfer  = $s.color_transfer
            color_primaries = $s.color_primaries
            duration_s      = if ($obj.format.duration) { [math]::Round([double]$obj.format.duration, 2) } else { $null }
        }
    } catch {
        return $null
    }
}

$baseSanitized = Strip-StreamKey (Get-Content -Path $ConfigPath -Raw -Encoding UTF8)
$backends = if ($SkipHdrCompare) { @("") } else { @("zscale", "libplacebo") }
$results = New-Object System.Collections.Generic.List[object]

foreach ($monIdx in $MonitorIndices) {
    $monCfg = Set-TomlKey -Toml $baseSanitized -Section "capture" -Key "mode" -ValueLiteral "`"desktop`""
    $monCfg = Set-TomlKey -Toml $monCfg -Section "capture" -Key "monitor_index" -ValueLiteral "$monIdx"

    foreach ($backend in $backends) {
        $cfgText = $monCfg
        $tag = if ($backend) { "mon$monIdx-$backend" } else { "mon$monIdx" }
        $label = if ($backend) { "Monitor $monIdx ($backend)" } else { "Monitor $monIdx" }
        if ($backend) {
            $cfgText = Set-TomlKey -Toml $cfgText -Section "capture" -Key "hdr_backend" -ValueLiteral "`"$backend`""
        }

        $cfgFile = Join-Path $tmpDir "$tag.toml"
        Set-Content -Path $cfgFile -Value $cfgText -Encoding UTF8
        Write-Host "=== $label ===" -ForegroundColor Cyan

        $dry = Invoke-Rec -RecArgs @("-c", $cfgFile, "dry-run")
        $status = "ok"
        $errMsg = ""
        $screenshotFile = ""
        $previewInfo = ""
        $encodeClip = ""
        $sizeMb = $null
        $avgMbps = $null
        $elapsedMs = $null
        $probe = $null

        $pngPath = Join-Path $outFull "$tag.png"
        $ss = Invoke-Rec -RecArgs @("-c", $cfgFile, "screenshot", "--out", $pngPath)
        if ($ss.ExitCode -eq 0 -and (Test-Path $pngPath)) {
            $screenshotFile = "$tag.png"
        } else {
            $status = "error"
            $errMsg = $ss.Output
        }

        $ppmPath = Join-Path $outFull "$tag.ppm"
        $pv = Invoke-Rec -RecArgs @("-c", $cfgFile, "preview", "--width", "$PreviewWidth", "--out", $ppmPath)
        if ($pv.ExitCode -eq 0) {
            $previewInfo = $pv.Output
        } else {
            $status = "error"
            if ([string]::IsNullOrEmpty($errMsg)) { $errMsg = $pv.Output } else { $errMsg += "`n$($pv.Output)" }
        }

        # Run one test encode per monitor (for the first backend only to keep runs fast).
        if (-not $SkipEncode -and ($backend -eq "" -or $backend -eq $backends[0])) {
            $mkvPath = Join-Path $outFull "mon$monIdx.mkv"
            $te = Invoke-Rec -RecArgs @("-c", $cfgFile, "test-encode", "--seconds", "$Seconds", "--out", $mkvPath)
            if ($te.ExitCode -eq 0 -and (Test-Path $mkvPath)) {
                $encodeClip = "mon$monIdx.mkv"
                if ($te.Output -match 'size_mb=([0-9.]+)')   { $sizeMb = [double]$Matches[1] }
                if ($te.Output -match 'avg_mbps=([0-9.]+)')  { $avgMbps = [double]$Matches[1] }
                if ($te.Output -match 'elapsed_ms=([0-9]+)') { $elapsedMs = [int]$Matches[1] }
                $probe = Get-MkvProbeSummary -MkvPath $mkvPath
            } else {
                $status = "error"
                if ([string]::IsNullOrEmpty($errMsg)) { $errMsg = $te.Output } else { $errMsg += "`n$($te.Output)" }
            }
        }

        $results.Add([pscustomobject]@{
            tag           = $tag
            label         = $label
            monitor_index = $monIdx
            hdr_backend   = if ($backend) { $backend } else { "(from base config)" }
            status        = $status
            size_mb       = $sizeMb
            avg_mbps      = $avgMbps
            elapsed_ms    = $elapsedMs
            screenshot    = $screenshotFile
            clip          = $encodeClip
            preview       = $previewInfo
            ffprobe       = $probe
            error         = $errMsg
            dry_run       = $dry.Output
        })
    }
}

$jsonPath = Join-Path $outFull "results.json"
ConvertTo-Json -InputObject ($results.ToArray()) -Depth 5 | Set-Content -Path $jsonPath -Encoding UTF8

function HtmlEnc([string]$s) {
    if ($null -eq $s) { return "" }
    return [System.Net.WebUtility]::HtmlEncode($s)
}

$rowsHtml = ($results | ForEach-Object {
    $badgeClass = if ($_.status -eq "ok") { "ok" } else { "err" }
    $sizeCell = if ($null -ne $_.size_mb) { "$($_.size_mb) MB" } else { "—" }
    $mbpsCell = if ($null -ne $_.avg_mbps) { "$($_.avg_mbps) Mbps" } else { "—" }
    $timeCell = if ($null -ne $_.elapsed_ms) { "$([math]::Round($_.elapsed_ms / 1000.0, 2)) s" } else { "—" }
    $clipCell = if ($_.clip) { "<a href=`"$(HtmlEnc $_.clip)`">$(HtmlEnc $_.clip)</a>" } else { "—" }
    $probeCell = if ($_.ffprobe) {
        $p = $_.ffprobe
        "<code>$(HtmlEnc $p.pix_fmt)</code> · $(HtmlEnc $p.resolution) · $(HtmlEnc $p.color_primaries)/$(HtmlEnc $p.color_transfer)"
    } else {
        "—"
    }
    $errBlock = if ($_.error) { "<div class=`"err-msg`">$(HtmlEnc $_.error)</div>" } else { "" }
    @"
    <tr>
      <td><strong>$(HtmlEnc $_.label)</strong>$errBlock</td>
      <td>$($_.monitor_index)</td>
      <td><code>$(HtmlEnc $_.hdr_backend)</code></td>
      <td><span class="badge $badgeClass">$(HtmlEnc $_.status)</span></td>
      <td>$sizeCell</td>
      <td>$mbpsCell</td>
      <td>$timeCell</td>
      <td>$probeCell</td>
      <td>$clipCell</td>
    </tr>
"@
}) -join "`n"

$imgCards = ($results | Where-Object { $_.screenshot } | ForEach-Object {
    @"
    <div class="card">
      <div class="card-title">$(HtmlEnc $_.label)</div>
      <a href="$(HtmlEnc $_.screenshot)" target="_blank"><img src="$(HtmlEnc $_.screenshot)" alt="$(HtmlEnc $_.label)"></a>
      <div class="meta">$(HtmlEnc $_.preview)</div>
    </div>
"@
}) -join "`n"

$cmdBlocks = ($results | ForEach-Object {
    @"
    <details>
      <summary>$(HtmlEnc $_.label) — dry-run command</summary>
      <pre>$(HtmlEnc $_.dry_run)</pre>
    </details>
"@
}) -join "`n"

$nowStr = Get-Date -Format "yyyy-MM-dd HH:mm:ss"
$html = @"
<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>rec Multi-Monitor Report — $nowStr</title>
  <style>
    body { font-family: system-ui, -apple-system, sans-serif; background: #121417; color: #e6e8ec; margin: 24px; line-height: 1.45; }
    h1 { font-size: 20px; margin: 0 0 6px; }
    h2 { font-size: 16px; margin: 22px 0 8px; }
    .sub { color: #9aa3b2; font-size: 13px; margin-bottom: 14px; }
    table { width: 100%; border-collapse: collapse; background: #1a1d23; border-radius: 8px; overflow: hidden; margin-bottom: 20px; }
    th, td { padding: 10px 12px; border-bottom: 1px solid #262b33; text-align: left; font-size: 13px; }
    th { background: #20242c; color: #b7c0ce; font-weight: 600; }
    code { background: #252a34; padding: 2px 5px; border-radius: 4px; font-size: 12px; }
    a { color: #6ab0ff; text-decoration: none; }
    .badge { padding: 2px 8px; border-radius: 999px; font-size: 11px; font-weight: 600; text-transform: uppercase; }
    .badge.ok { background: #183a27; color: #65e09b; }
    .badge.err { background: #3f1d22; color: #ff8a95; }
    .err-msg { color: #ff9ea8; font-size: 11.5px; margin-top: 4px; white-space: pre-wrap; }
    .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(360px, 1fr)); gap: 16px; margin-bottom: 20px; }
    .card { background: #1a1d23; border: 1px solid #262b33; border-radius: 8px; padding: 12px; }
    .card-title { font-weight: 600; margin-bottom: 8px; font-size: 14px; }
    .card img { width: 100%; border-radius: 6px; border: 1px solid #2e3440; display: block; }
    .meta { color: #9aa3b2; font-size: 11.5px; margin-top: 6px; font-family: ui-monospace, monospace; }
    details { background: #1a1d23; border: 1px solid #262b33; border-radius: 6px; margin-bottom: 8px; padding: 8px 12px; }
    summary { cursor: pointer; font-weight: 600; font-size: 13px; }
    pre { margin: 8px 0 0; overflow-x: auto; font-size: 11.5px; color: #c7d0dd; white-space: pre-wrap; word-break: break-all; }
  </style>
</head>
<body>
  <h1>rec Multi-Monitor Report</h1>
  <div class="sub">Generated $nowStr · Monitors: $($MonitorIndices -join ', ') · Encode duration: ${Seconds}s · Preview width: ${PreviewWidth}px</div>
  <table>
    <thead>
      <tr>
        <th>Target</th><th>Monitor</th><th>HDR Backend</th><th>Status</th><th>Size</th><th>Avg Bitrate</th><th>Elapsed</th><th>ffprobe</th><th>Clip</th>
      </tr>
    </thead>
    <tbody>
$rowsHtml
    </tbody>
  </table>
  $(if ($imgCards) { "<h2>Monitor Screenshots</h2><div class=`"grid`">$imgCards</div>" })
  <h2>FFmpeg Commands (dry-run)</h2>
  $cmdBlocks
</body>
</html>
"@

$reportPath = Join-Path $outFull "report.html"
Set-Content -Path $reportPath -Value $html -Encoding UTF8

$errCount = @($results | Where-Object { $_.status -ne "ok" }).Count
Write-Host "`nDone ($($results.Count) runs, $errCount error(s)):" -ForegroundColor $(if ($errCount -eq 0) { "Green" } else { "Yellow" })
Write-Host "  HTML report:  $reportPath"
Write-Host "  JSON metrics: $jsonPath"

if ($OpenReport) {
    Start-Process $reportPath
}
if ($errCount -gt 0) {
    exit 1
} else {
    exit 0
}
