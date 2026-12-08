#Requires -Version 7.0
<#
.SYNOPSIS
    Runs the M7 Windows-integration checks: Explorer menu round-trip, dark title
    bar, AppUserModelID/DPI logging, settings tab and a packaged build.

.EXAMPLE
    ./tools/test_m7.ps1 -Monitor 2
    ./tools/test_m7.ps1 -CheckBuild
#>
[CmdletBinding()]
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\..\target\release\comicflow.exe'),
    [int]$Monitor = 2,
    [string]$Corpus = (Join-Path $env:TEMP 'opencode\cf_m6'),
    [string]$OutDir = (Join-Path $env:TEMP 'opencode\cf_m7_results'),
    [switch]$CheckBuild,
    [switch]$Build
)

$ErrorActionPreference = 'Stop'
$Exe = [System.IO.Path]::GetFullPath($Exe)
if ($Build) {
    Push-Location (Join-Path $PSScriptRoot '..\..')
    try {
        cargo build --release --workspace
        cargo build --release -p comicflow-app --features dev-tools
    } finally { Pop-Location }
}
if (-not (Test-Path -LiteralPath $Exe)) {
    throw "release 실행 파일이 없습니다: $Exe (먼저 cargo build --release)"
}
if (-not (Test-Path -LiteralPath $Corpus)) {
    python (Join-Path $PSScriptRoot 'make_m6_corpus.py')
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$settings = Join-Path $OutDir 'settings-m7.json'
$sourceImage = Join-Path $Corpus 'test.exr'
$failures = 0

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
public class CfM7Window {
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
    if ($Condition) { Pass ("{0}  {1}" -f $Name, $Detail) }
    else { Fail ("{0}  {1}" -f $Name, $Detail) }
}

function New-TestSettings([string]$Path) {
    [ordered]@{
        version           = 2
        accent            = 'blue'
        spread            = $false
        direction         = 'ltr'
        thumbnail_sidebar = $false
        recent            = @()
        last_pages        = @{}
    } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $Path -Encoding UTF8
}

function Read-Info([string]$Path) {
    $values = @{}
    if (-not (Test-Path -LiteralPath $Path)) { return $values }
    foreach ($line in Get-Content -LiteralPath $Path -Encoding utf8) {
        $index = $line.IndexOf('=')
        if ($index -gt 0) { $values[$line.Substring(0, $index)] = $line.Substring($index + 1) }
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
        [hashtable]$Expect = @{}
    )
    $shot = Join-Path $OutDir "$Name.png"
    Remove-Item -LiteralPath $shot -ErrorAction SilentlyContinue
    if ($InfoLog) { Remove-Item -LiteralPath $InfoLog -ErrorAction SilentlyContinue }

    $all = @('--settings', $settings) + $Arguments +
        @('--screenshot', $shot, '--monitor', "$Monitor")
    if ($InfoLog) { $all += @('--info-log', $InfoLog) }

    $process = Start-Process -FilePath $Exe -ArgumentList $all -PassThru
    $placed = $false
    $rect = New-Object 'CfM7Window+RECT'
    for ($attempt = 0; $attempt -lt 20 -and -not $placed; $attempt++) {
        Start-Sleep -Milliseconds 200
        $process.Refresh()
        $handle = $process.MainWindowHandle
        if ($handle -eq [IntPtr]::Zero) { continue }
        $candidate = New-Object 'CfM7Window+RECT'
        if ([CfM7Window]::GetWindowRect($handle, [ref]$candidate) -and
            ($candidate.Right - $candidate.Left) -gt 400) {
            $rect = $candidate
            $placed = $true
        }
    }
    if ($placed) {
        if ($Monitor -gt 1 -and $rect.Left -lt $secondaryX) {
            Fail "$Name 창이 기본 모니터에 있습니다 (x=$($rect.Left), secondary=$secondaryX)"
        } else {
            Pass "$Name 모니터 배치 x=$($rect.Left) y=$($rect.Top)"
        }
    } else {
        Fail "$Name (창 위치를 찾지 못했습니다)"
    }

    $process.WaitForExit()
    if ($process.ExitCode -ne 0) { Fail "$Name (exit $($process.ExitCode))" }
    if (Test-Path -LiteralPath $shot) {
        $size = [math]::Round((Get-Item -LiteralPath $shot).Length / 1KB, 1)
        Pass ("{0} screenshot  {1} KB" -f $Name, $size)
    } else {
        Fail "$Name (screenshot 없음)"
        return $null
    }
    if ($InfoLog) {
        $info = Read-Info $InfoLog
        if ($info.Count -eq 0) { Fail "$Name (info log 없음)"; return $null }
        foreach ($key in $Expect.Keys) { Assert-Info $Name $info $key $Expect[$key] }
        return $info
    }
    return $null
}

function Invoke-App([string[]]$Arguments) {
    $output = & $Exe @Arguments 2>&1 | Out-String
    return @{ Output = $output; Code = $LASTEXITCODE }
}

Write-Host ''
Write-Host "M7 검증 — 실행 창은 모니터 $Monitor (보조 모니터 x=$secondaryX)"
Write-Host "results: $OutDir"

# 1. Per-user Explorer context menu round-trip.
Write-Host ''
Write-Host 'explorer'
$null = Invoke-App @('--unregister-shell')
$register = Invoke-App @('--register-shell')
Check 'shell register exit' ($register.Code -eq 0) $register.Output.Trim()
$directoryKey = 'HKCU:\Software\Classes\Directory\shell\ComicFlow'
$backgroundKey = 'HKCU:\Software\Classes\Directory\Background\shell\ComicFlow'
$cbzKey = 'HKCU:\Software\Classes\SystemFileAssociations\.cbz\shell\ComicFlow'
$nefKey = 'HKCU:\Software\Classes\SystemFileAssociations\.nef\shell\ComicFlow'
Check 'shell folder verb' (Test-Path $directoryKey)
Check 'shell background verb' (Test-Path $backgroundKey)
Check 'shell cbz verb' (Test-Path $cbzKey)
Check 'shell nef verb' (Test-Path $nefKey)
if (Test-Path $directoryKey) {
    $label = (Get-ItemProperty -LiteralPath $directoryKey).'(default)'
    $icon = (Get-ItemProperty -LiteralPath $directoryKey).Icon
    $command = (Get-ItemProperty -LiteralPath "$directoryKey\command").'(default)'
    Check 'shell label' (-not [string]::IsNullOrWhiteSpace($label)) $label
    Check 'shell icon' ($icon -like '*comicflow.exe*') $icon
    Check 'shell command %1' ($command -like '*comicflow.exe*%1*') $command
}
if (Test-Path $backgroundKey) {
    $command = (Get-ItemProperty -LiteralPath "$backgroundKey\command").'(default)'
    Check 'shell command %V' ($command -like '*%V*') $command
}
Check 'legacy key removed' (-not (Test-Path 'HKCU:\Software\Classes\.cbz\shell\ComicFlow'))

New-TestSettings -Path $settings
$info = Invoke-Scenario 'shell_registered' @(
    '--open', $sourceImage, '--show-settings', '--settings-tab', 'misc',
    '--screenshot-delay', '2400', '--smoke', '4'
) -InfoLog (Join-Path $OutDir 'shell_info.txt') -Expect @{
    shell_menu = 'true'; dark_title = 'true'
}
if ($info) { Check 'DPI scale auto' ($info['pixels_per_point'] -gt 0) $info['pixels_per_point'] }

$unregister = Invoke-App @('--unregister-shell')
Check 'shell unregister exit' ($unregister.Code -eq 0) $unregister.Output.Trim()
Check 'shell folder removed' (-not (Test-Path $directoryKey))
Check 'shell cbz removed' (-not (Test-Path $cbzKey))

# 2. High-DPI layouts at 100 / 150 / 200% (all on the secondary monitor).
Write-Host ''
Write-Host 'dpi'
$baseline = $null
foreach ($scale in @(100, 150, 200)) {
    New-TestSettings -Path $settings
    $info = Invoke-Scenario "dpi_$scale" @(
        '--open', $sourceImage, '--ui-scale', "$scale",
        '--screenshot-delay', '2200', '--smoke', '4'
    ) -InfoLog (Join-Path $OutDir "dpi_${scale}_info.txt") -Expect @{
        ui_scale = "$scale"; dark_title = 'true'
    }
    if ($info) {
        $ppp = [double]($info['pixels_per_point'] -replace ',', '.')
        if ($scale -eq 100) {
            $baseline = $ppp
            Check 'dpi 100 pixels_per_point' ($ppp -gt 0.5) "$ppp"
        } else {
            $expected = $baseline * ($scale / 100.0)
            Check "dpi $scale zoom" ([math]::Abs($ppp - $expected) -lt 0.12) "actual=$ppp expected=$([math]::Round($expected,3))"
        }
        $viewport = [string]$info['viewport']
        Check "dpi $scale viewport" ($viewport -match '^\d+x\d+$' -and $viewport -notmatch '^0x') $viewport
    }
}

# 3. Settings tab shows the Explorer controls after unregistering.
New-TestSettings -Path $settings
Invoke-Scenario 'settings_shell' @(
    '--open', $sourceImage, '--show-settings', '--settings-tab', 'misc',
    '--screenshot-delay', '2400', '--smoke', '4'
) | Out-Null

# 4. Optional: build the portable package (7z) and verify its contents.
if ($CheckBuild) {
    Write-Host ''
    Write-Host 'package'
    & (Join-Path $PSScriptRoot '..\build.ps1') -SkipInstaller
    if ($LASTEXITCODE -ne 0) {
        Fail 'build.ps1 (portable)'
    } else {
        $archive = Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot '..\..\dist') -Filter 'ComicFlow-*-portable.7z' |
            Sort-Object LastWriteTime -Descending |
            Select-Object -First 1
        Check 'portable archive' ($null -ne $archive) ($(if ($archive) { $archive.Name } else { 'missing' }))
        if ($archive) {
            $sevenZip = Get-Command 7z -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -First 1
            if ($sevenZip) {
                $listing = & $sevenZip l $archive.FullName 2>&1 | Out-String
                Check 'portable contains comicflow.exe' ($listing -match 'comicflow\.exe')
                Check 'portable contains pdfium.dll' ($listing -match 'pdfium\.dll')
            }
        }
    }
}

Write-Host ''
if ($failures -gt 0) {
    Write-Host "$failures check(s) failed" -ForegroundColor Red
    exit 1
}
Write-Host 'M7 checks passed' -ForegroundColor Green
Write-Host "results: $OutDir"
