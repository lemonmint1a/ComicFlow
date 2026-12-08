#Requires -Version 7.0
<#
.SYNOPSIS
    Measures working set / private memory for ComicFlow scenarios.

.EXAMPLE
    ./tools/measure_memory.ps1
    ./tools/measure_memory.ps1 -Exe target/release/comicflow.exe -WaitSec 10
#>
[CmdletBinding()]
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\comicflow.exe'),
    [string[]]$Scenarios = @('', '--smoke 30'),
    [int]$WaitSec = 8,
    # All automated runs go to the secondary monitor by default so a test
    # window never covers the primary desktop. Pass -Monitor 1 to override.
    [int]$Monitor = 2,
    [string]$OutFile = (Join-Path $PSScriptRoot '..\memory-m0.json')
)

$ErrorActionPreference = 'Stop'

$Exe = [System.IO.Path]::GetFullPath($Exe)
if (-not (Test-Path -LiteralPath $Exe)) {
    throw "실행 파일을 찾을 수 없습니다: $Exe (먼저 cargo build --release)"
}

$processName = [System.IO.Path]::GetFileNameWithoutExtension($Exe)

function Get-PrivateWorkingSetMB {
    param([string]$Name)
    try {
        $sample = Get-Counter "\Process($Name)\Working Set - Private" -ErrorAction Stop
        $bytes = ($sample.CounterSamples | Measure-Object -Property CookedValue -Sum).Sum
        return [math]::Round($bytes / 1MB, 1)
    }
    catch {
        return $null
    }
}

$results = foreach ($scenario in $Scenarios) {
    $launch = @{ FilePath = $Exe; PassThru = $true }
    $scenarioArgs = $scenario.Trim()
    if ($Monitor -gt 0 -and $scenarioArgs -notmatch '--monitor') {
        $scenarioArgs = "$scenarioArgs --monitor $Monitor".Trim()
    }
    if ($scenarioArgs) {
        $launch.ArgumentList = $scenarioArgs
    }

    $process = Start-Process @launch
    try {
        Start-Sleep -Seconds $WaitSec
        $process.Refresh()

        if ($process.HasExited) {
            [pscustomobject]@{
                Scenario     = if ($scenario.Trim()) { $scenario } else { 'idle' }
                WorkingSetMB = $null
                PrivateWSMB  = $null
                PrivateMB    = $null
                PeakWSMB     = $null
                Note         = "exited early (code $($process.ExitCode))"
            }
            continue
        }

        [pscustomobject]@{
            Scenario     = if ($scenario.Trim()) { $scenario } else { 'idle' }
            WorkingSetMB = [math]::Round($process.WorkingSet64 / 1MB, 1)
            PrivateWSMB  = Get-PrivateWorkingSetMB -Name $processName
            PrivateMB    = [math]::Round($process.PrivateMemorySize64 / 1MB, 1)
            PeakWSMB     = [math]::Round($process.PeakWorkingSet64 / 1MB, 1)
            Note         = ''
        }
    }
    finally {
        if (-not $process.HasExited) {
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
        }
        Start-Sleep -Seconds 2
    }
}

$results | Format-Table -AutoSize

$report = [pscustomobject]@{
    Timestamp = (Get-Date).ToString('o')
    Exe       = $Exe
    WaitSec   = $WaitSec
    Monitor   = $Monitor
    Results   = @($results)
}
$report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $OutFile -Encoding UTF8
Write-Host "saved: $OutFile"
