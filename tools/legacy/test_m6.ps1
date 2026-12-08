#Requires -Version 7.0
<#
.SYNOPSIS
    Runs the M6 RAW/HDR/EXIF checks and saves every screenshot on the secondary
    monitor (the main monitor may be busy with a game).

.EXAMPLE
    ./tools/test_m6.ps1 -Monitor 2
    ./tools/test_m6.ps1 -Build
#>
[CmdletBinding()]
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\..\target\release\comicflow.exe'),
    [int]$Monitor = 2,
    [string]$Corpus = (Join-Path $env:TEMP 'opencode\cf_m6'),
    [string]$OutDir = (Join-Path $env:TEMP 'opencode\cf_m6_results'),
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
$Cli = Join-Path (Split-Path $Exe) 'comicflow-cli.exe'
if (-not (Test-Path -LiteralPath $Cli)) {
    throw "comicflow-cli.exe를 찾을 수 없습니다: $Cli"
}
if (-not (Test-Path -LiteralPath $Corpus)) {
    python (Join-Path $PSScriptRoot 'make_m6_corpus.py')
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$settings = Join-Path $OutDir 'settings-m6.json'
$failures = 0

# Pick the first non-primary monitor. With only one screen we fall back to the
# primary and print a warning instead of failing the whole run.
Add-Type -AssemblyName System.Windows.Forms
$secondary = [System.Windows.Forms.Screen]::AllScreens |
    Where-Object { -not $_.Primary } |
    Sort-Object { $_.Bounds.X } |
    Select-Object -First 1
if ($null -eq $secondary -and $Monitor -gt 1) {
    Write-Host 'warning: 보조 모니터가 없어 기본 모니터에서 실행합니다.' -ForegroundColor Yellow
    $Monitor = 1
}
if ($Monitor -eq 0) { $Monitor = 1 }
$secondaryX = if ($null -ne $secondary) { $secondary.Bounds.X } else { 0 }

Add-Type @"
using System;
using System.Runtime.InteropServices;
public class CfM6Window {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
}
"@ -ErrorAction SilentlyContinue

function Fail([string]$Message) {
    Write-Host "FAIL  $Message" -ForegroundColor Red
    $script:failures++
}

function Pass([string]$Message) {
    Write-Host "OK    $Message" -ForegroundColor Green
}

function Check([string]$Name, [bool]$Condition, [string]$Detail = '') {
    if ($Condition) {
        Pass ("{0}  {1}" -f $Name, $Detail)
    } else {
        Fail ("{0}  {1}" -f $Name, $Detail)
    }
}

function New-TestSettings([string]$Path) {
    $body = [ordered]@{
        version           = 2
        accent            = 'blue'
        slideshow_sec     = 2
        spread            = $false
        direction         = 'ltr'
        thumbnail_sidebar = $false
        hdr_operator      = 'aces'
        hdr_exposure      = 0.0
        hdr_gamma         = 1.0
        hdr_saturation    = 1.0
        hdr_contrast      = 1.0
        hdr_auto_exposure = $true
        raw_half_size     = $false
        recent            = @()
        last_pages        = @{}
    }
    $body | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $Path -Encoding UTF8
}

function Read-Info([string]$Path) {
    $values = @{}
    if (-not (Test-Path -LiteralPath $Path)) { return $values }
    foreach ($line in Get-Content -LiteralPath $Path -Encoding utf8) {
        $index = $line.IndexOf('=')
        if ($index -gt 0) {
            $values[$line.Substring(0, $index)] = $line.Substring($index + 1)
        }
    }
    return $values
}

function Assert-Info([string]$Name, [hashtable]$Info, [string]$Key, [string]$Expected) {
    $actual = $Info[$Key]
    Check "$Name $Key" ($actual -eq $Expected) "expected=$Expected actual=$actual"
}

function Invoke-Scenario {
    param(
        [string]$Name,
        [string[]]$Arguments,
        [string]$InfoLog,
        [hashtable]$Expect = @{},
        [string]$ContainsKey = '',
        [string]$ContainsText = ''
    )
    $shot = Join-Path $OutDir "$Name.png"
    Remove-Item -LiteralPath $shot -ErrorAction SilentlyContinue
    if ($InfoLog) { Remove-Item -LiteralPath $InfoLog -ErrorAction SilentlyContinue }

    $all = @('--settings', $settings) + $Arguments +
        @('--screenshot', $shot, '--monitor', "$Monitor")
    if ($InfoLog) {
        $all += @('--info-log', $InfoLog)
    }
    $process = Start-Process -FilePath $Exe -ArgumentList $all -PassThru
    Start-Sleep -Milliseconds 1300
    $process.Refresh()
    if ($process.MainWindowHandle -ne [IntPtr]::Zero) {
        $rect = New-Object CfM6Window+RECT
        if ([CfM6Window]::GetWindowRect($process.MainWindowHandle, [ref]$rect)) {
            if ($Monitor -gt 1 -and $rect.Left -lt $secondaryX) {
                Fail "$Name 창이 기본 모니터에 있습니다 (x=$($rect.Left), secondary=$secondaryX)"
            } else {
                Pass "$Name 모니터 배치 x=$($rect.Left) y=$($rect.Top)"
            }
        }
    } else {
        Fail "$Name (창 핸들을 찾지 못했습니다)"
    }

    $process.WaitForExit()
    if ($process.ExitCode -ne 0) {
        Fail "$Name (exit $($process.ExitCode))"
    }
    if (Test-Path -LiteralPath $shot) {
        $size = [math]::Round((Get-Item -LiteralPath $shot).Length / 1KB, 1)
        Pass ("{0} screenshot  {1} KB" -f $Name, $size)
    } else {
        Fail "$Name (screenshot 없음)"
        return
    }

    if ($InfoLog) {
        $info = Read-Info $InfoLog
        if ($info.Count -eq 0) {
            Fail "$Name (info log 없음)"
            return
        }
        foreach ($key in $Expect.Keys) {
            Assert-Info $Name $info $key $Expect[$key]
        }
        if ($ContainsKey) {
            Check "$Name $ContainsKey" (-not [string]::IsNullOrWhiteSpace($info[$ContainsKey])) "$($info[$ContainsKey])"
        }
        if ($ContainsText) {
            Check "$Name text" (($info['note'] + $info['camera']) -like "*$ContainsText*") $ContainsText
        }
    }
}

Write-Host ''
Write-Host "M6 검증 — 실행 창은 모니터 $Monitor (보조 모니터 x=$secondaryX)"
Write-Host "corpus: $Corpus"
Write-Host "results: $OutDir"

# 1. Shared settings v2 contract, including the new HDR fields.
Write-Host ''
Write-Host 'settings'
$probe = Join-Path $OutDir 'settings_probe.json'
Remove-Item -LiteralPath $probe -ErrorAction SilentlyContinue
$settingsOutput = & $Exe --settings-test $probe 2>&1 | Out-String
Write-Host $settingsOutput.Trim()
if ($LASTEXITCODE -ne 0 -or $settingsOutput -notmatch 'hdr=hable') {
    Fail 'settings.json v2 + HDR round-trip'
} else {
    Pass 'settings.json v2 + HDR round-trip'
}

# 2. Headless decode gate: 12/12 files including 6 RAW + EXR/HDR/PFM/float TIFF.
Write-Host ''
Write-Host 'decode'
$decodeOutput = & $Cli --self-test $Corpus 2>&1 | Out-String
if ($LASTEXITCODE -ne 0) {
    Write-Host $decodeOutput
    Fail 'CLI self-test'
} else {
    $decoded = [regex]::Match($decodeOutput, 'decoded: (\d+)/(\d+)')
    if ($decoded.Success -and $decoded.Groups[1].Value -eq $decoded.Groups[2].Value) {
        Pass "CLI self-test $($decoded.Groups[1].Value)/$($decoded.Groups[2].Value) decoded"
    } else {
        Fail 'CLI self-test decode count'
    }
    if ($decodeOutput -match 'raw\s+6') {
        Pass 'CLI self-test 6 RAW files'
    } else {
        Fail 'CLI self-test RAW count'
    }
    if ($decodeOutput -match 'oriented\.jpg\s+JPEG\s+100x200') {
        Pass 'EXIF orientation 100x200'
    } else {
        Fail 'EXIF orientation 100x200'
    }
}

# 3. HDR formats and the live panel.
Write-Host ''
Write-Host 'hdr'
New-TestSettings -Path $settings
Invoke-Scenario 'exr_page' @(
    '--open', (Join-Path $Corpus 'test.exr'),
    '--screenshot-delay', '1800', '--smoke', '4'
) -InfoLog (Join-Path $OutDir 'exr_info.txt') -Expect @{
    format = 'EXR'; bits = '32'; source = '150x100'; operator = 'aces'
}

New-TestSettings -Path $settings
Invoke-Scenario 'exr_hdr_panel' @(
    '--open', (Join-Path $Corpus 'test.exr'), '--show-hdr',
    '--hdr-operator', 'reinhard', '--hdr-exposure', '1.5',
    '--hdr-saturation', '1.3', '--hdr-gamma', '1.1',
    '--screenshot-delay', '2200', '--smoke', '4'
) -InfoLog (Join-Path $OutDir 'exr_panel_info.txt') -Expect @{
    format = 'EXR'; bits = '32'; operator = 'reinhard'
}
$saved = Get-Content -LiteralPath $settings -Raw -Encoding utf8 | ConvertFrom-Json
Check 'exr_hdr_panel settings saved' ($saved.hdr_operator -eq 'reinhard' -and [math]::Abs([double]$saved.hdr_exposure - 1.5) -lt 0.001) "operator=$($saved.hdr_operator) exposure=$($saved.hdr_exposure)"

New-TestSettings -Path $settings
Invoke-Scenario 'hdr_live_change' @(
    '--open', (Join-Path $Corpus 'test.exr'), '--show-hdr', '--hdr-cycle', '1200',
    '--screenshot-delay', '3400', '--smoke', '5'
)
$saved = Get-Content -LiteralPath $settings -Raw -Encoding utf8 | ConvertFrom-Json
Check 'hdr_live_change debounce + save' ($saved.hdr_operator -eq 'hable' -and [math]::Abs([double]$saved.hdr_exposure - 2.0) -lt 0.001) "operator=$($saved.hdr_operator) exposure=$($saved.hdr_exposure)"

New-TestSettings -Path $settings
Invoke-Scenario 'hable_page' @(
    '--open', (Join-Path $Corpus 'test.hdr'), '--show-hdr', '--hdr-operator', 'hable',
    '--screenshot-delay', '2200', '--smoke', '4'
) -InfoLog (Join-Path $OutDir 'hdr_info.txt') -Expect @{ format = 'HDR'; bits = '32'; operator = 'hable' }

New-TestSettings -Path $settings
Invoke-Scenario 'pfm_page' @(
    '--open', (Join-Path $Corpus 'test.pfm'), '--show-hdr',
    '--screenshot-delay', '2200', '--smoke', '4'
) -InfoLog (Join-Path $OutDir 'pfm_info.txt') -Expect @{ format = 'PFM'; bits = '32' }

New-TestSettings -Path $settings
Invoke-Scenario 'float_tiff' @(
    '--open', (Join-Path $Corpus 'test_float.tif'), '--show-hdr', '--hdr-operator', 'linear',
    '--screenshot-delay', '2400', '--smoke', '4'
) -InfoLog (Join-Path $OutDir 'float_tiff_info.txt') -Expect @{
    format = 'TIFF'; bits = '32'; operator = 'linear'
}

# 4. Camera RAW: Nikon NEF, Kodak KDC, Canon CR2 (LibRaw-equivalent pipeline).
Write-Host ''
Write-Host 'raw'
New-TestSettings -Path $settings
Invoke-Scenario 'nef_raw' @(
    '--open', (Join-Path $Corpus 'sample.nef'), '--show-hdr', '--hdr-operator', 'aces',
    '--screenshot-delay', '5200', '--smoke', '7'
) -InfoLog (Join-Path $OutDir 'nef_info.txt') -Expect @{
    format = 'Nikon RAW'; raw = 'true'; preview = 'false'; bits = '32'; full = '4288x2844'
} -ContainsText 'Nikon'

New-TestSettings -Path $settings
Invoke-Scenario 'kdc_raw' @(
    '--open', (Join-Path $Corpus 'sample.kdc'), '--show-hdr',
    '--screenshot-delay', '4200', '--smoke', '6'
) -InfoLog (Join-Path $OutDir 'kdc_info.txt') -Expect @{
    format = 'Kodak RAW'; raw = 'true'; preview = 'false'; bits = '32'
} -ContainsText 'Kodak'

New-TestSettings -Path $settings
Invoke-Scenario 'cr2_raw' @(
    '--open', (Join-Path $Corpus 'sample.cr2'), '--show-hdr',
    '--screenshot-delay', '4200', '--smoke', '6'
) -InfoLog (Join-Path $OutDir 'cr2_info.txt') -Expect @{
    format = 'Canon RAW'; raw = 'true'; preview = 'true'; bits = '8'
} -ContainsText 'Canon'

# 5. Sony A7 V: rawler does not know the body yet, so the TIFF IFD walker must
#    surface the 7008x4672 embedded JPEG.
New-TestSettings -Path $settings
Invoke-Scenario 'sony_arw' @(
    '--open', (Join-Path $Corpus 'sony_a7v_01.arw'), '--show-hdr',
    '--screenshot-delay', '3600', '--smoke', '6'
) -InfoLog (Join-Path $OutDir 'sony_info.txt') -Expect @{
    format = 'Sony RAW'; raw = 'true'; preview = 'true'; full = '7008x4672'; bits = '8'
} -ContainsText 'SONY'

New-TestSettings -Path $settings
Invoke-Scenario 'sony_arw_portrait' @(
    '--open', (Join-Path $Corpus 'sony_a7v_03.arw'),
    '--screenshot-delay', '3600', '--smoke', '6'
) -InfoLog (Join-Path $OutDir 'sony_portrait_info.txt') -Expect @{
    format = 'Sony RAW'; raw = 'true'; preview = 'true'; full = '4672x7008'
}

# 6. EXIF camera metadata and orientation.
Write-Host ''
Write-Host 'exif'
New-TestSettings -Path $settings
Invoke-Scenario 'exif_canon' @(
    '--open', (Join-Path $Corpus 'exif_canon.jpg'),
    '--screenshot-delay', '2200', '--smoke', '4'
) -InfoLog (Join-Path $OutDir 'exif_info.txt') -Expect @{
    format = 'JPEG'; source = '1600x1200'; camera = 'Canon EOS R5'
}

New-TestSettings -Path $settings
Invoke-Scenario 'exif_oriented' @(
    '--open', (Join-Path $Corpus 'oriented.jpg'),
    '--screenshot-delay', '2200', '--smoke', '4'
) -InfoLog (Join-Path $OutDir 'oriented_info.txt') -Expect @{
    format = 'JPEG'; source = '100x200'; decoded = '100x200'
}

Write-Host ''
if ($failures -gt 0) {
    Write-Host "$failures check(s) failed" -ForegroundColor Red
    exit 1
}
Write-Host 'M6 checks passed' -ForegroundColor Green
Write-Host "results: $OutDir"
