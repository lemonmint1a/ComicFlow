#Requires -Version 7.0
<#
.SYNOPSIS
    Runs the M4 visual/performance scenarios on a secondary monitor.

.EXAMPLE
    ./tools/test_m4.ps1
    ./tools/test_m4.ps1 -Monitor 2 -WaitScale 1.5
#>
[CmdletBinding()]
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\..\target\release\comicflow.exe'),
    [int]$Monitor = 2,
    [string]$Corpus = (Join-Path $env:TEMP 'opencode\cf_m4'),
    [string]$OutDir = (Join-Path $env:TEMP 'opencode\cf_m4_results'),
    [switch]$Build
)

$ErrorActionPreference = 'Stop'
$Exe = [System.IO.Path]::GetFullPath($Exe)
if ($Build) {
    Push-Location (Join-Path $PSScriptRoot '..\..')
    try {
        cargo build --release
        cargo build --release -p comicflow-app --features dev-tools
    } finally { Pop-Location }
}
if (-not (Test-Path -LiteralPath $Exe)) {
    throw "release 실행 파일이 없습니다: $Exe (먼저 cargo build --release)"
}
if (-not (Test-Path -LiteralPath $Corpus)) {
    python (Join-Path $PSScriptRoot 'make_m4_corpus.py')
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$testSettings = Join-Path $OutDir 'settings-m4.json'
Remove-Item -LiteralPath $testSettings -ErrorAction SilentlyContinue

function Invoke-Scenario {
    param([string]$Name, [string[]]$Arguments)
    $out = Join-Path $OutDir $Name
    $all = @($Arguments)
    if ($Monitor -gt 0 -and $all -notcontains '--monitor') {
        $all += @('--monitor', "$Monitor")
    }
    if ($all -notcontains '--settings') {
        $all += @('--settings', $testSettings)
    }
    $process = Start-Process -FilePath $Exe -ArgumentList $all -PassThru
    $process.WaitForExit()
    $shot = "$out.png"
    if (Test-Path -LiteralPath $shot) {
        $size = [math]::Round((Get-Item -LiteralPath $shot).Length / 1KB, 1)
        Write-Host ("{0,-22} OK  {1} KB" -f $Name, $size)
    } else {
        Write-Host ("{0,-22} --  (screenshot 없음)" -f $Name)
    }
}

Invoke-Scenario 'spread_rtl' @(
    '--open', (Join-Path $Corpus 'spread'),
    '--spread', '--rtl', '--thumbs', '--page', '4',
    '--smoke', '5', '--screenshot', (Join-Path $OutDir 'spread_rtl.png')
)

Invoke-Scenario 'continuous_8k' @(
    '--open', (Join-Path $Corpus 'webtoon8k'),
    '--continuous', '--thumbs', '--stress-scroll', '150',
    '--smoke', '6', '--screenshot-delay', '3200',
    '--screenshot', (Join-Path $OutDir 'continuous_8k.png')
)

Invoke-Scenario 'tall_60mp' @(
    '--open', (Join-Path $Corpus 'tall_60mp.jpg'),
    '--continuous', '--smoke', '6',
    '--screenshot', (Join-Path $OutDir 'tall_60mp.png')
)

Invoke-Scenario 'anim_gif' @(
    '--open', (Join-Path $Corpus 'anim\d1.gif'),
    '--smoke', '4', '--screenshot', (Join-Path $OutDir 'anim_gif.png')
)

Invoke-Scenario 'anim_apng' @(
    '--open', (Join-Path $Corpus 'anim\test_anim.png'),
    '--smoke', '4', '--screenshot', (Join-Path $OutDir 'anim_apng.png')
)

$perf = Join-Path $OutDir 'perf_8k.txt'
Remove-Item -LiteralPath $perf -ErrorAction SilentlyContinue
Invoke-Scenario 'perf_8k' @(
    '--open', (Join-Path $Corpus 'webtoon8k'),
    '--continuous', '--thumbs', '--stress-scroll', '300',
    '--perf-log', $perf, '--smoke', '8'
)
if (Test-Path -LiteralPath $perf) {
    Write-Host ''
    Write-Host 'perf_8k:'
    Get-Content -LiteralPath $perf
}
Write-Host ''
Write-Host "results: $OutDir"
