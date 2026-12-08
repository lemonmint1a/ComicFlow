#Requires -Version 7.0
<#
.SYNOPSIS
    Runs the M5 chrome/state checks: settings round-trip, screenshots and
    shortcut-driven state changes.

.EXAMPLE
    ./tools/test_m5.ps1 -Monitor 2
    ./tools/test_m5.ps1 -Build
#>
[CmdletBinding()]
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\..\target\release\comicflow.exe'),
    [int]$Monitor = 2,
    [string]$Corpus = (Join-Path $env:TEMP 'opencode\cf_m4'),
    [string]$OutDir = (Join-Path $env:TEMP 'opencode\cf_m5_results'),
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
$spread = Join-Path $Corpus 'spread'
$settings = Join-Path $OutDir 'settings.json'
$failures = 0

function Fail([string]$Message) {
    Write-Host "FAIL  $Message" -ForegroundColor Red
    $script:failures++
}

function Pass([string]$Message) {
    Write-Host "OK    $Message" -ForegroundColor Green
}

function New-TestSettings([string]$Path, [string]$Accent = 'blue', [int]$Slideshow = 2) {
    $now = [int][DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $body = [ordered]@{
        version    = 2
        accent     = $Accent
        slideshow_sec = $Slideshow
        spread     = $false
        direction  = 'ltr'
        thumbnail_sidebar = $false
        recent     = @(
            [ordered]@{
                path  = $spread
                kind  = 'folder'
                page  = 1
                total = 6
                time  = $now
            }
        )
        last_pages = @{ $spread = 1 }
    }
    $body | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $Path -Encoding UTF8
}

function Invoke-Scenario {
    param([string]$Name, [string[]]$Arguments)
    $shot = Join-Path $OutDir "$Name.png"
    $all = @($Arguments)
    if ($Monitor -gt 0 -and $all -notcontains '--monitor') {
        $all += @('--monitor', "$Monitor")
    }
    $process = Start-Process -FilePath $Exe -ArgumentList $all -PassThru
    $process.WaitForExit()
    if (Test-Path -LiteralPath $shot) {
        $size = [math]::Round((Get-Item -LiteralPath $shot).Length / 1KB, 1)
        Pass ("${Name}  $size KB")
    } else {
        Fail "$Name (screenshot 없음)"
    }
}

Add-Type @"
using System;
using System.Runtime.InteropServices;
public class CfKeySend {
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
    const uint WM_KEYDOWN = 0x100;
    const uint WM_KEYUP = 0x101;
    public static void Tap(IntPtr hWnd, byte vk) {
        PostMessage(hWnd, WM_KEYDOWN, (IntPtr)vk, (IntPtr)0x00000001);
        System.Threading.Thread.Sleep(40);
        PostMessage(hWnd, WM_KEYUP, (IntPtr)vk, unchecked((IntPtr)0xC0000001));
    }
    public static void Chord(IntPtr hWnd, byte modifier, byte vk) {
        PostMessage(hWnd, WM_KEYDOWN, (IntPtr)modifier, (IntPtr)0x00000001);
        System.Threading.Thread.Sleep(40);
        PostMessage(hWnd, WM_KEYDOWN, (IntPtr)vk, (IntPtr)0x00000001);
        System.Threading.Thread.Sleep(40);
        PostMessage(hWnd, WM_KEYUP, (IntPtr)vk, unchecked((IntPtr)0xC0000001));
        System.Threading.Thread.Sleep(40);
        PostMessage(hWnd, WM_KEYUP, (IntPtr)modifier, unchecked((IntPtr)0xC0000001));
    }
}
"@ -ErrorAction SilentlyContinue

function Start-Interactive {
    param([string]$Name, [string[]]$Arguments, [scriptblock]$Keys)
    $shot = Join-Path $OutDir "$Name.png"
    $all = @($Arguments)
    if ($Monitor -gt 0 -and $all -notcontains '--monitor') {
        $all += @('--monitor', "$Monitor")
    }
    $process = Start-Process -FilePath $Exe -ArgumentList $all -PassThru
    Start-Sleep -Milliseconds 2200
    $process.Refresh()
    if ($process.MainWindowHandle -ne [IntPtr]::Zero) {
        & $Keys $process.MainWindowHandle
    } else {
        Fail "$Name (창 핸들을 찾지 못했습니다)"
    }
    $process.WaitForExit()
    if (-not (Test-Path -LiteralPath $shot)) {
        Fail "$Name (screenshot 없음)"
    }
    return (Get-Content -LiteralPath $settings -Raw | ConvertFrom-Json)
}

# 1. Shared settings v4 contract, including unknown-key preservation.
Write-Host ''
Write-Host 'settings-test'
$probe = Join-Path $OutDir 'settings_probe.json'
Remove-Item -LiteralPath $probe -ErrorAction SilentlyContinue
& $Exe --settings-test $probe | ForEach-Object { Write-Host "      $_" }
if ($LASTEXITCODE -ne 0) {
    Fail 'settings read/write round-trip'
} else {
    Pass 'settings.json v4 read/write'
}

# 2. Home / welcome and the three picker dialogs.
Write-Host ''
Write-Host 'screens'
New-TestSettings -Path $settings -Accent 'blue'
Invoke-Scenario 'welcome' @(
    '--settings', $settings, '--home',
    '--screenshot', (Join-Path $OutDir 'welcome.png'),
    '--screenshot-delay', '1400', '--smoke', '3'
)
Invoke-Scenario 'page' @(
    '--settings', $settings, '--open', $spread, '--page', '2',
    '--screenshot', (Join-Path $OutDir 'page.png'),
    '--screenshot-delay', '1800', '--smoke', '3'
)
Invoke-Scenario 'settings_dialog' @(
    '--settings', $settings, '--open', $spread, '--page', '2', '--show-settings',
    '--screenshot', (Join-Path $OutDir 'settings_dialog.png'),
    '--screenshot-delay', '1800', '--smoke', '3'
)
Invoke-Scenario 'shortcuts' @(
    '--settings', $settings, '--open', $spread, '--page', '2', '--show-shortcuts',
    '--screenshot', (Join-Path $OutDir 'shortcuts.png'),
    '--screenshot-delay', '1500', '--smoke', '3'
)
Invoke-Scenario 'bookmarks' @(
    '--settings', $settings, '--open', $spread, '--page', '2', '--show-bookmarks',
    '--screenshot', (Join-Path $OutDir 'bookmarks.png'),
    '--screenshot-delay', '1500', '--smoke', '3'
)
Invoke-Scenario 'jump_dialog' @(
    '--settings', $settings, '--open', $spread, '--page', '2', '--show-jump',
    '--screenshot', (Join-Path $OutDir 'jump_dialog.png'),
    '--screenshot-delay', '1500', '--smoke', '3'
)
Invoke-Scenario 'fullscreen_overlay' @(
    '--settings', $settings, '--open', $spread, '--page', '2', '--fullscreen',
    '--screenshot', (Join-Path $OutDir 'fullscreen_overlay.png'),
    '--screenshot-delay', '900', '--smoke', '3'
)
Invoke-Scenario 'fullscreen_hidden' @(
    '--settings', $settings, '--open', $spread, '--page', '2', '--fullscreen',
    '--screenshot', (Join-Path $OutDir 'fullscreen_hidden.png'),
    '--screenshot-delay', '3800', '--smoke', '5'
)

# 3. Shortcut-driven state changes.
Write-Host ''
Write-Host 'shortcuts'
New-TestSettings -Path $settings -Accent 'blue'
$state = Start-Interactive 'shortcuts_live' @(
    '--settings', $settings, '--open', $spread, '--page', '1',
    '--screenshot', (Join-Path $OutDir 'shortcuts_live.png'),
    '--screenshot-delay', '5200', '--smoke', '7'
) {
    param($h)
    [CfKeySend]::Tap($h, 0x27)   # →
    Start-Sleep -Milliseconds 250
    [CfKeySend]::Tap($h, 0x27)   # →
    Start-Sleep -Milliseconds 250
    [CfKeySend]::Tap($h, 0x44)   # D spread
    Start-Sleep -Milliseconds 250
    [CfKeySend]::Tap($h, 0x4C)   # L direction
    Start-Sleep -Milliseconds 250
    [CfKeySend]::Tap($h, 0x54)   # T thumbnails
    Start-Sleep -Milliseconds 250
    [CfKeySend]::Tap($h, 0x42)   # B bookmark
}
if ($state.spread -eq $true) { Pass 'D spread' } else { Fail 'D spread' }
if ($state.direction -eq 'rtl') { Pass 'L direction' } else { Fail 'L direction' }
if ($state.thumbnail_sidebar -eq $true) { Pass 'T thumbnails' } else { Fail 'T thumbnails' }
if (@($state.bookmarks.PSObject.Properties[$spread].Value).Count -ge 1) {
    Pass 'B bookmark'
} else {
    Fail 'B bookmark'
}

# 4. Slideshow advances pages.
New-TestSettings -Path $settings -Accent 'blue' -Slideshow 2
$state = Start-Interactive 'slideshow_live' @(
    '--settings', $settings, '--open', $spread, '--page', '1',
    '--screenshot', (Join-Path $OutDir 'slideshow_live.png'),
    '--screenshot-delay', '6800', '--smoke', '9'
) {
    param($h)
    [CfKeySend]::Tap($h, 0x53)   # S slideshow
}
$last = [int]($state.last_pages.PSObject.Properties[$spread].Value)
if ($last -ge 2) { Pass "S slideshow (page $($last + 1))" } else { Fail "S slideshow (page $($last + 1))" }

# 5. Ctrl+G jump.
New-TestSettings -Path $settings -Accent 'blue'
$state = Start-Interactive 'jump_live' @(
    '--settings', $settings, '--open', $spread, '--page', '1',
    '--screenshot', (Join-Path $OutDir 'jump_live.png'),
    '--screenshot-delay', '4500', '--smoke', '6'
) {
    param($h)
    [CfKeySend]::Tap($h, 0x47)          # G page jump
    Start-Sleep -Milliseconds 700
    [CfKeySend]::Tap($h, 0x35)          # 5
    Start-Sleep -Milliseconds 250
    [CfKeySend]::Tap($h, 0x0D)          # Enter
}
$last = [int]($state.last_pages.PSObject.Properties[$spread].Value)
if ($last -eq 4) { Pass 'G page jump to 5' } else { Fail "G page jump (page $($last + 1))" }

# 6. Settings cancel keeps the file unchanged (accent rollback).
New-TestSettings -Path $settings -Accent 'green'
$state = Start-Interactive 'settings_cancel' @(
    '--settings', $settings, '--open', $spread, '--page', '2', '--show-settings',
    '--screenshot', (Join-Path $OutDir 'settings_cancel.png'),
    '--screenshot-delay', '3200', '--smoke', '4'
) {
    param($h)
    [CfKeySend]::Tap($h, 0x1B)          # Esc
}
if ($state.accent -eq 'green') { Pass 'Esc cancel keeps accent' } else { Fail 'Esc cancel keeps accent' }

Write-Host ''
if ($failures -gt 0) {
    Write-Host "$failures check(s) failed" -ForegroundColor Red
    exit 1
}
Write-Host 'M5 checks passed' -ForegroundColor Green
Write-Host "results: $OutDir"
