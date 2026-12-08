#Requires -Version 7.0
<#
.SYNOPSIS
    Launch/close stress test for the M0 app.

.DESCRIPTION
    Runs the app N times with --smoke 1 and checks the exit code, then starts
    the app and kills it mid-startup to check stability. Reports any growth in
    %APPDATA%\ComicFlow\crash.log and any leftover processes.

.EXAMPLE
    ./tools/stress_launch.ps1 -Image "C:\temp\photo_48mp.jpg"
#>
[CmdletBinding()]
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\comicflow.exe'),
    [string]$Image = '',
    [int]$NormalRuns = 20,
    [int]$QuickKillRuns = 10,
    [int]$WaitSec = 5
)

$ErrorActionPreference = 'Stop'
$Exe = [System.IO.Path]::GetFullPath($Exe)
if (-not (Test-Path -LiteralPath $Exe)) {
    throw "실행 파일을 찾을 수 없습니다: $Exe"
}

$crashPath = Join-Path $env:APPDATA 'ComicFlow\crash.log'
$crashBefore = if (Test-Path -LiteralPath $crashPath) {
    (Get-Item -LiteralPath $crashPath).Length
} else { 0 }

$failures = 0

Write-Host "normal launch/close: $NormalRuns"
for ($i = 1; $i -le $NormalRuns; $i++) {
    $appArgs = @('--smoke', '1')
    if ($Image) { $appArgs += @('--open', $Image) }
    $p = Start-Process -FilePath $Exe -ArgumentList $appArgs -PassThru
    if (-not $p.WaitForExit($WaitSec * 1000)) {
        Write-Warning "run $i did not exit within ${WaitSec}s"
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        $failures++
        continue
    }
    if ($p.ExitCode -ne 0) {
        Write-Warning "run $i exit code $($p.ExitCode)"
        $failures++
    }
}

Write-Host "quick kill during startup: $QuickKillRuns"
for ($i = 1; $i -le $QuickKillRuns; $i++) {
    $appArgs = @()
    if ($Image) { $appArgs += @('--open', $Image) }
    $p = Start-Process -FilePath $Exe -ArgumentList $appArgs -PassThru
    Start-Sleep -Milliseconds 60
    if (-not $p.HasExited) {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    }
}

Start-Sleep -Seconds 1
$leftover = @(Get-Process -Name 'comicflow' -ErrorAction SilentlyContinue)
$crashAfter = if (Test-Path -LiteralPath $crashPath) {
    (Get-Item -LiteralPath $crashPath).Length
} else { 0 }
$crashGrowth = $crashAfter - $crashBefore

$result = [pscustomobject]@{
    NormalRuns      = $NormalRuns
    QuickKillRuns   = $QuickKillRuns
    Failures        = $failures
    LeftoverProcs   = $leftover.Count
    CrashLogBefore  = $crashBefore
    CrashLogAfter   = $crashAfter
    CrashLogGrowth  = $crashGrowth
}

$result | Format-List

if ($failures -gt 0 -or $leftover.Count -gt 0 -or $crashGrowth -gt 0) {
    exit 1
}
Write-Host 'OK'
