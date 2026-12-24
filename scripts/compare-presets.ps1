<#
.SYNOPSIS
    Runs a matrix of `rec` screenshots/previews and short test encodes and writes a side-by-side HTML + JSON comparison report.
.DESCRIPTION
    Does not modify your active rec.toml or profiles. Creates temporary TOML copies with stream.key cleared,
    invokes `rec.exe` subcommands (`dry-run`, `screenshot`, `preview`, `test-encode`), optionally probes each MKV
    with `ffprobe` and extracts a midpoint encoded frame PNG with `ffmpeg`, and writes:
      - results.json  (structured metrics + ffprobe stream/color metadata for AI or scripts)
      - report.html   (metrics table, interactive A/B wipe sliders with Left/Right selectors, cards, expandable commands)
#>
[CmdletBinding()]
param(
    [string]$ConfigPath = "rec.toml",
    [string]$ExePath = "target\release\rec.exe",
    [string]$OutputDir = "",
    [string[]]$Profiles = @(),
    [switch]$AllProfiles,
    [int]$MonitorIndex = -1,
    [ValidateRange(1, 30)]
    [int]$Seconds = 5,
    [ValidateRange(320, 1280)]
    [int]$PreviewWidth = 640,
    [switch]$SkipEncode,
    [switch]$SkipScreenshots,
    [switch]$OpenReport
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if (-not (Test-Path $ExePath)) {
    throw "rec.exe not found at '$ExePath'. Build it first with cargo build --release."
}

$profileList = New-Object System.Collections.Generic.List[string]
if ($AllProfiles) {
    if (Test-Path $ConfigPath) {
        $profileList.Add((Resolve-Path $ConfigPath).Path)
    }
    if (Test-Path "profiles") {
        Get-ChildItem -Path "profiles" -Filter "*.toml" -File | Sort-Object Name | ForEach-Object {
            $profileList.Add($_.FullName)
        }
    }
    if ($profileList.Count -eq 0) {
        throw "No config files found for -AllProfiles (checked '$ConfigPath' and 'profiles\*.toml')."
    }
} elseif ($Profiles.Count -gt 0) {
    foreach ($p in $Profiles) { $profileList.Add($p) }
} elseif (-not (Test-Path $ConfigPath)) {
    throw "Config file not found at '$ConfigPath'."
}

$exeFull = (Resolve-Path $ExePath).Path
$ffprobeCmd = Get-Command ffprobe -ErrorAction SilentlyContinue
$ffmpegCmd = Get-Command ffmpeg -ErrorAction SilentlyContinue

if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $stamp = Get-Date -Format "yyyyMMdd_HHmmss"
    $OutputDir = Join-Path "test-comparisons" $stamp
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

function Apply-MonitorOverride {
    param([string]$Toml)
    if ($MonitorIndex -ge 0) {
        $t = Set-TomlKey -Toml $Toml -Section "capture" -Key "mode" -ValueLiteral "`"desktop`""
        return Set-TomlKey -Toml $t -Section "capture" -Key "monitor_index" -ValueLiteral "$MonitorIndex"
    }
    return $Toml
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

function Export-EncodedFrame {
    param(
        [string]$MkvPath,
        [string]$OutPng,
        [double]$SeekSeconds
    )
    if (-not $ffmpegCmd -or -not (Test-Path $MkvPath)) { return $false }
    $ssStr = [math]::Round([math]::Max(0.0, $SeekSeconds), 2).ToString([System.Globalization.CultureInfo]::InvariantCulture)
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        & $ffmpegCmd.Source -y -hide_banner -loglevel error -ss $ssStr -i $MkvPath -frames:v 1 $OutPng 2>$null | Out-Null
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevPref
    }
    return ($code -eq 0 -and (Test-Path $OutPng))
}

$variants = New-Object System.Collections.Generic.List[object]

if ($profileList.Count -gt 0) {
    $usedNames = @{}
    foreach ($p in $profileList) {
        if (-not (Test-Path $p)) {
            Write-Warning "Skipping missing profile: $p"
            continue
        }
        $stem = [System.IO.Path]::GetFileNameWithoutExtension($p)
        $slug = ($stem -replace '[^a-zA-Z0-9_-]', '-').ToLowerInvariant()
        $baseName = "profile-$slug"
        $name = $baseName
        $suffix = 2
        while ($usedNames.ContainsKey($name)) {
            $name = "$baseName-$suffix"
            $suffix++
        }
        $usedNames[$name] = $true
        $rawText = Apply-MonitorOverride (Strip-StreamKey (Get-Content -Path $p -Raw -Encoding UTF8))
        $variants.Add(@{
            Name       = $name
            Label      = if ($suffix -gt 2) { "Profile: $stem ($($suffix - 1))" } else { "Profile: $stem" }
            Codec      = "(from profile)"
            HdrBackend = "(from profile)"
            TomlText   = $rawText
            DoShot     = (-not $SkipScreenshots)
            DoEncode   = (-not $SkipEncode)
        })
    }
} else {
    $sanitizedBase = Apply-MonitorOverride (Strip-StreamKey (Get-Content -Path $ConfigPath -Raw -Encoding UTF8))
    $specs = @(
        @{ Name = "hdr-zscale";     Label = "HDR: zscale (CPU)";        Codec = "";         HdrBackend = "zscale" },
        @{ Name = "hdr-libplacebo"; Label = "HDR: libplacebo (Vulkan)"; Codec = "";         HdrBackend = "libplacebo" },
        @{ Name = "enc-av1-amf";    Label = "Encoder: av1_amf";         Codec = "av1_amf";  HdrBackend = "" },
        @{ Name = "enc-hevc-amf";   Label = "Encoder: hevc_amf";        Codec = "hevc_amf"; HdrBackend = "" },
        @{ Name = "enc-h264-amf";   Label = "Encoder: h264_amf";        Codec = "h264_amf"; HdrBackend = "" }
    )
    foreach ($s in $specs) {
        $cfgText = $sanitizedBase
        if ($s.HdrBackend) {
            $cfgText = Set-TomlKey -Toml $cfgText -Section "capture" -Key "hdr_backend" -ValueLiteral "`"$($s.HdrBackend)`""
        }
        if ($s.Codec) {
            $cfgText = Set-TomlKey -Toml $cfgText -Section "video" -Key "codec" -ValueLiteral "`"$($s.Codec)`""
        }
        $variants.Add(@{
            Name       = $s.Name
            Label      = $s.Label
            Codec      = if ($s.Codec) { $s.Codec } else { "(from base config)" }
            HdrBackend = if ($s.HdrBackend) { $s.HdrBackend } else { "(from base config)" }
            TomlText   = $cfgText
            DoShot     = (-not $SkipScreenshots -and [bool]$s.HdrBackend)
            DoEncode   = (-not $SkipEncode -and [bool]$s.Codec)
        })
    }
}

$results = New-Object System.Collections.Generic.List[object]

foreach ($v in $variants) {
    $cfgFile = Join-Path $tmpDir "$($v.Name).toml"
    Set-Content -Path $cfgFile -Value $v.TomlText -Encoding UTF8

    Write-Host "=== $($v.Label) ===" -ForegroundColor Cyan

    $dry = Invoke-Rec -RecArgs @("-c", $cfgFile, "dry-run")
    $screenshotFile = ""
    $encodedFrameFile = ""
    $previewInfo = ""
    $encodeClip = ""
    $sizeMb = $null
    $avgMbps = $null
    $elapsedMs = $null
    $probe = $null
    $status = "ok"
    $errMsg = ""

    if ($v.DoShot) {
        $pngPath = Join-Path $outFull "$($v.Name).png"
        $ss = Invoke-Rec -RecArgs @("-c", $cfgFile, "screenshot", "--out", $pngPath)
        if ($ss.ExitCode -eq 0 -and (Test-Path $pngPath)) {
            $screenshotFile = "$($v.Name).png"
        } else {
            $status = "error"
            $errMsg = $ss.Output
        }

        $ppmPath = Join-Path $outFull "$($v.Name).ppm"
        $pv = Invoke-Rec -RecArgs @("-c", $cfgFile, "preview", "--width", "$PreviewWidth", "--out", $ppmPath)
        if ($pv.ExitCode -eq 0) {
            $previewInfo = $pv.Output
        } elseif ([string]::IsNullOrEmpty($errMsg)) {
            $errMsg = $pv.Output
        }
    }

    if ($v.DoEncode) {
        $mkvPath = Join-Path $outFull "$($v.Name).mkv"
        $te = Invoke-Rec -RecArgs @("-c", $cfgFile, "test-encode", "--seconds", "$Seconds", "--out", $mkvPath)
        if ($te.ExitCode -eq 0 -and (Test-Path $mkvPath)) {
            $encodeClip = "$($v.Name).mkv"
            if ($te.Output -match 'size_mb=([0-9.]+)')   { $sizeMb = [double]$Matches[1] }
            if ($te.Output -match 'avg_mbps=([0-9.]+)')  { $avgMbps = [double]$Matches[1] }
            if ($te.Output -match 'elapsed_ms=([0-9]+)') { $elapsedMs = [int]$Matches[1] }
            $probe = Get-MkvProbeSummary -MkvPath $mkvPath
            $seek = if ($probe -and $probe.duration_s) { $probe.duration_s / 2.0 } else { $Seconds / 2.0 }
            $frameName = "$($v.Name)-encoded.png"
            $framePath = Join-Path $outFull $frameName
            if (Export-EncodedFrame -MkvPath $mkvPath -OutPng $framePath -SeekSeconds $seek) {
                $encodedFrameFile = $frameName
            }
        } else {
            $status = "error"
            $errMsg = $te.Output
        }
    }

    $results.Add([pscustomobject]@{
        name          = $v.Name
        label         = $v.Label
        codec         = $v.Codec
        hdr_backend   = $v.HdrBackend
        status        = $status
        size_mb       = $sizeMb
        avg_mbps      = $avgMbps
        elapsed_ms    = $elapsedMs
        screenshot    = $screenshotFile
        encoded_frame = $encodedFrameFile
        clip          = $encodeClip
        preview       = $previewInfo
        ffprobe       = $probe
        error         = $errMsg
        dry_run       = $dry.Output
    })
}

$jsonPath = Join-Path $outFull "results.json"
ConvertTo-Json -InputObject ($results.ToArray()) -Depth 5 | Set-Content -Path $jsonPath -Encoding UTF8

function HtmlEnc([string]$s) {
    if ($null -eq $s) { return "" }
    return [System.Net.WebUtility]::HtmlEncode($s)
}

function Build-AbSliderHtml {
    param(
        [string]$IdPrefix,
        [string]$Heading,
        [object[]]$Items,
        [string]$ImageProp
    )
    if ($Items.Count -lt 2) { return "" }
    $left = $Items[0]
    $right = $Items[1]
    $leftOpts = ($Items | ForEach-Object -Begin { $i = 0 } -Process {
        $sel = if ($i -eq 0) { " selected" } else { "" }
        "<option value=`"$(HtmlEnc $_.$ImageProp)`"$sel>$(HtmlEnc $_.label)</option>"
        $i++
    }) -join ""
    $rightOpts = ($Items | ForEach-Object -Begin { $i = 0 } -Process {
        $sel = if ($i -eq 1) { " selected" } else { "" }
        "<option value=`"$(HtmlEnc $_.$ImageProp)`"$sel>$(HtmlEnc $_.label)</option>"
        $i++
    }) -join ""
    return @"
  <h2>$(HtmlEnc $Heading)</h2>
  <div class="ab-controls">
    <label>Left: <select id="${IdPrefix}LeftSel">$leftOpts</select></label>
    <label>Right: <select id="${IdPrefix}RightSel">$rightOpts</select></label>
  </div>
  <div class="ab-wrap">
    <div class="ab-stage">
      <img id="${IdPrefix}RightImg" src="$(HtmlEnc $right.$ImageProp)" alt="$(HtmlEnc $right.label)">
      <div class="ab-top" id="${IdPrefix}Top"><img id="${IdPrefix}LeftImg" src="$(HtmlEnc $left.$ImageProp)" alt="$(HtmlEnc $left.label)"></div>
    </div>
    <input type="range" min="0" max="100" value="50" class="ab-range" id="${IdPrefix}Range" aria-label="Compare left and right images">
  </div>
  <script>
    (() => {
      const range = document.getElementById('${IdPrefix}Range');
      const topLayer = document.getElementById('${IdPrefix}Top');
      const leftSel = document.getElementById('${IdPrefix}LeftSel');
      const rightSel = document.getElementById('${IdPrefix}RightSel');
      const leftImg = document.getElementById('${IdPrefix}LeftImg');
      const rightImg = document.getElementById('${IdPrefix}RightImg');
      if (range && topLayer) {
        range.addEventListener('input', () => {
          topLayer.style.clipPath = 'inset(0 ' + (100 - Number(range.value)) + '% 0 0)';
        });
      }
      if (leftSel && leftImg) leftSel.addEventListener('change', () => { leftImg.src = leftSel.value; });
      if (rightSel && rightImg) rightSel.addEventListener('change', () => { rightImg.src = rightSel.value; });
    })();
  </script>
"@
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
      <td><code>$(HtmlEnc $_.codec)</code></td>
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

$shots = @($results | Where-Object { $_.screenshot })
$encFrames = @($results | Where-Object { $_.encoded_frame })

$encSliderHtml = Build-AbSliderHtml -IdPrefix "encAb" -Heading "Encoded Frame A/B Slider (codec quality)" -Items $encFrames -ImageProp "encoded_frame"
$shotSliderHtml = Build-AbSliderHtml -IdPrefix "shotAb" -Heading "Raw Screenshot A/B Slider (HDR backend)" -Items $shots -ImageProp "screenshot"

$imgCards = ($shots | ForEach-Object {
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
$sourceDesc = if ($profileList.Count -gt 0) { "Profiles: $($profileList.Count) file(s)" } else { "Base config: $ConfigPath" }
$monDesc = if ($MonitorIndex -ge 0) { " · Monitor: $MonitorIndex" } else { "" }
$html = @"
<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>rec Comparison Report — $nowStr</title>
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
    .ab-controls { display: flex; gap: 16px; flex-wrap: wrap; margin-bottom: 8px; font-size: 13px; color: #b7c0ce; }
    .ab-controls select { background: #1a1d23; color: #e6e8ec; border: 1px solid #2e3440; border-radius: 6px; padding: 4px 8px; }
    .ab-wrap { max-width: 960px; border-radius: 8px; overflow: hidden; border: 1px solid #2e3440; margin-bottom: 18px; background: #1a1d23; }
    .ab-stage { position: relative; }
    .ab-stage img { width: 100%; display: block; user-select: none; }
    .ab-top { position: absolute; inset: 0; clip-path: inset(0 50% 0 0); pointer-events: none; }
    .ab-range { width: 100%; display: block; margin: 0; accent-color: #6ab0ff; background: #1a1d23; }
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
  <h1>rec Comparison Report</h1>
  <div class="sub">Generated $nowStr · <code>$(HtmlEnc $sourceDesc)</code>$monDesc · Encode duration: ${Seconds}s · Preview width: ${PreviewWidth}px</div>
  <table>
    <thead>
      <tr>
        <th>Variant</th><th>Codec</th><th>HDR Backend</th><th>Status</th><th>Size</th><th>Avg Bitrate</th><th>Elapsed</th><th>ffprobe</th><th>Clip</th>
      </tr>
    </thead>
    <tbody>
$rowsHtml
    </tbody>
  </table>
  $encSliderHtml
  $shotSliderHtml
  $(if ($imgCards) { "<h2>Side-by-Side Screenshots</h2><div class=`"grid`">$imgCards</div>" })
  <h2>FFmpeg Commands (dry-run)</h2>
  $cmdBlocks
</body>
</html>
"@

$reportPath = Join-Path $outFull "report.html"
Set-Content -Path $reportPath -Value $html -Encoding UTF8

Write-Host "`nDone:" -ForegroundColor Green
Write-Host "  HTML report:  $reportPath"
Write-Host "  JSON metrics: $jsonPath"

if ($OpenReport) {
    Start-Process $reportPath
}
