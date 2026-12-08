#Requires -Version 7.0
<#
.SYNOPSIS
    Runs the current ComicFlow acceptance suite.

.DESCRIPTION
    Runs the archive-name regression and the M8 stability/soak script. The
    M4-M7 milestone scripts were moved to tools\legacy and are not part of the
    1.0 gate.

.EXAMPLE
    pwsh -NoProfile -File tools\test_all.ps1 -SoakMinutes 10
#>
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\comicflow.exe'),
    [string]$Cli = (Join-Path $PSScriptRoot '..\target\release\comicflow-cli.exe'),
    [int]$Monitor = 1,
    [int]$SoakMinutes = 10,
    [switch]$NoToast,
    # Skip the build when the caller already produced a dev-tools binary.
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'

if (-not $SkipBuild) {
    Push-Location (Join-Path $PSScriptRoot '..')
    try {
        cargo build --release --workspace
        # Screenshots/soak/settings-test are behind the dev-tools feature.
        cargo build --release -p comicflow-app --features dev-tools
    } finally {
        Pop-Location
    }
    if ($LASTEXITCODE -ne 0) { throw "dev-tools 빌드 실패 (exit $LASTEXITCODE)" }
}

Write-Host '== archive name/path regression ==' -ForegroundColor Cyan
& (Join-Path $PSScriptRoot 'test_archives.ps1') -Cli $Cli
if ($LASTEXITCODE -ne 0) {
    Write-Host "archive regression failed (exit $LASTEXITCODE)" -ForegroundColor Red
    exit $LASTEXITCODE
}

Write-Host ''
Write-Host '== M8 stability/soak ==' -ForegroundColor Cyan
& (Join-Path $PSScriptRoot 'test_m8.ps1') -Exe $Exe -Monitor $Monitor `
    -SoakMinutes $SoakMinutes -NoToast:$NoToast
exit $LASTEXITCODE
