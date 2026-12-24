<#
.SYNOPSIS
    Builds a single synchronized, labeled H.264 MP4 grid (2-up or 2x2) from `.mkv` test clips so you can compare moving video easily.
.DESCRIPTION
    Automatically finds the latest folder in `test-comparisons\` containing `.mkv` files if `-InputDir` is not given,
    scales up to 4 clips evenly, burns in each clip's filename + bitrate/size (from `results.json` if present),
    and writes `comparison-grid.mp4` (playable in any browser or media player).
#>
[CmdletBinding()]
param(
    [string]$InputDir = "",
    [string[]]$Clips = @(),
    [string]$OutputPath = "",
    [ValidateRange(480, 1920)]
    [int]$TileWidth = 960,
    [ValidateRange(1, 30)]
    [int]$Crf = 18,
    [switch]$OpenVideo
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ffmpegCmd = Get-Command ffmpeg -ErrorAction SilentlyContinue
if (-not $ffmpegCmd) {
    throw "ffmpeg not found on PATH."
}

if ($Clips.Count -eq 0) {
    if ([string]::IsNullOrWhiteSpace($InputDir)) {
        if (-not (Test-Path "test-comparisons")) {
            throw "No test-comparisons folder found. Pass -InputDir or -Clips."
        }
        $latest = Get-ChildItem -Path "test-comparisons" -Directory |
            Sort-Object LastWriteTime -Descending |
            Where-Object { @(Get-ChildItem -Path $_.FullName -Filter "*.mkv" -File -ErrorAction SilentlyContinue).Count -ge 2 } |
            Select-Object -First 1
        if (-not $latest) {
            throw "No subfolder under test-comparisons\ contains at least 2 .mkv clips."
        }
        $InputDir = $latest.FullName
    }
    $dirFull = (Resolve-Path $InputDir).Path
    $found = @(Get-ChildItem -Path $dirFull -Filter "*.mkv" -File | Sort-Object Name)
    if ($found.Count -lt 2) {
        throw "Need at least 2 .mkv clips in '$dirFull' (found $($found.Count))."
    }
    if ($found.Count -gt 4) {
        Write-Warning "Found $($found.Count) clips; using the first 4. Pass -Clips to choose specific ones."
        $found = @($found | Select-Object -First 4)
    }
    $clipPaths = @($found | ForEach-Object { $_.FullName })
    $baseDir = $dirFull
} else {
    if ($Clips.Count -lt 2 -or $Clips.Count -gt 4) {
        throw "Pass between 2 and 4 clips to -Clips."
    }
    $clipPaths = @($Clips | ForEach-Object { (Resolve-Path $_).Path })
    $baseDir = Split-Path -Parent $clipPaths[0]
}

if ([string]::IsNullOrWhiteSpace($OutputPath)) {
    $OutputPath = Join-Path $baseDir "comparison-grid.mp4"
}

# Load optional results.json labels/bitrates from the same folder.
$metaByClip = @{}
$resultsJson = Join-Path $baseDir "results.json"
if (Test-Path $resultsJson) {
    try {
        $rows = Get-Content -Path $resultsJson -Raw -Encoding UTF8 | ConvertFrom-Json
        foreach ($r in @($rows)) {
            if ($r.clip) {
                $mbpsText = if ($null -ne $r.avg_mbps) { " ($($r.avg_mbps) Mbps)" } else { "" }
                $mbText = if ($null -ne $r.size_mb) { " - $($r.size_mb) MB" } else { "" }
                $metaByClip[$r.clip] = "$($r.label)$mbpsText$mbText"
            }
        }
    } catch {
        # Ignore malformed results.json and fall back to filenames.
    }
}

function Escape-DrawText {
    param([string]$Text)
    return $Text.Replace('\', '\\').Replace(':', '\:').Replace(',', '\,').Replace(';', '\;').Replace("'", "").Replace('%', '\%')
}

$ffArgs = New-Object System.Collections.Generic.List[string]
$ffArgs.Add("-y")
$ffArgs.Add("-hide_banner")
$ffArgs.Add("-loglevel")
$ffArgs.Add("error")

foreach ($cp in $clipPaths) {
    $ffArgs.Add("-i")
    $ffArgs.Add($cp)
}

$fontOpt = ""
foreach ($candidate in @("C:\Windows\Fonts\segoeui.ttf", "C:\Windows\Fonts\arial.ttf", "C:\Windows\Fonts\consola.ttf")) {
    if (Test-Path $candidate) {
        $escFont = $candidate.Replace('\', '/').Replace(':', '\:')
        $fontOpt = "fontfile='$escFont':"
        break
    }
}

$filterParts = New-Object System.Collections.Generic.List[string]
$labels = New-Object System.Collections.Generic.List[string]
for ($i = 0; $i -lt $clipPaths.Count; $i++) {
    $fileName = Split-Path -Leaf $clipPaths[$i]
    $rawLabel = if ($metaByClip.ContainsKey($fileName)) { $metaByClip[$fileName] } else { [System.IO.Path]::GetFileNameWithoutExtension($fileName) }
    $esc = Escape-DrawText $rawLabel
    $tag = "v$i"
    $labels.Add("[$tag]")
    if ($fontOpt) {
        $filterParts.Add("[$i`:v]scale=${TileWidth}:-2,setsar=1,drawtext=${fontOpt}text='$esc':x=12:y=12:fontsize=22:fontcolor=white:box=1:boxcolor=black@0.65:boxborderw=6[$tag]")
    } else {
        $filterParts.Add("[$i`:v]scale=${TileWidth}:-2,setsar=1[$tag]")
    }
}

if ($clipPaths.Count -eq 2) {
    $filterParts.Add("$($labels[0])$($labels[1])hstack=inputs=2:shortest=1[outv]")
} elseif ($clipPaths.Count -eq 3) {
    # Pad a blank 4th tile with the same size/fps as tile 0 by duplicating tile 2's geometry with black colorbox.
    $filterParts.Add("$($labels[0])$($labels[1])hstack=inputs=2:shortest=1[top]")
    $filterParts.Add("$($labels[2])pad=iw*2:ih:0:0:black[bot]")
    $filterParts.Add("[top][bot]vstack=inputs=2:shortest=1[outv]")
} else {
    $filterParts.Add("$($labels[0])$($labels[1])hstack=inputs=2:shortest=1[top]")
    $filterParts.Add("$($labels[2])$($labels[3])hstack=inputs=2:shortest=1[bot]")
    $filterParts.Add("[top][bot]vstack=inputs=2:shortest=1[outv]")
}

$filterComplex = ($filterParts -join ";")
$ffArgs.Add("-filter_complex")
$ffArgs.Add($filterComplex)
$ffArgs.Add("-map")
$ffArgs.Add("[outv]")
$ffArgs.Add("-c:v")
$ffArgs.Add("libx264")
$ffArgs.Add("-pix_fmt")
$ffArgs.Add("yuv420p")
$ffArgs.Add("-crf")
$ffArgs.Add("$Crf")
$ffArgs.Add("-preset")
$ffArgs.Add("fast")
$ffArgs.Add("-movflags")
$ffArgs.Add("+faststart")
$ffArgs.Add($OutputPath)

Write-Host "Building $($clipPaths.Count)-clip comparison grid -> $OutputPath" -ForegroundColor Cyan
$prevPref = $ErrorActionPreference
$ErrorActionPreference = "Continue"
try {
    $ffOut = & $ffmpegCmd.Source @ffArgs 2>&1
    $code = $LASTEXITCODE
} finally {
    $ErrorActionPreference = $prevPref
}

if ($code -ne 0 -or -not (Test-Path $OutputPath)) {
    throw "ffmpeg comparison grid failed ($code): $($ffOut | Out-String)"
}

$sizeMb = [math]::Round((Get-Item $OutputPath).Length / 1MB, 2)
Write-Host "Done: $OutputPath ($sizeMb MB)" -ForegroundColor Green

if ($OpenVideo) {
    Start-Process $OutputPath
}
