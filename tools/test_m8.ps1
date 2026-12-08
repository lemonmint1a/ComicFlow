#Requires -Version 7.0
<#
.SYNOPSIS
    M8 stabilization checks: corrupt inputs, 100 source open/close cycles,
    page navigation, texture reopen, a mixed soak and crash-log growth.

.EXAMPLE
    ./tools/test_m8.ps1 -Monitor 2
    ./tools/test_m8.ps1 -SoakMinutes 10
#>
[CmdletBinding()]
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\comicflow.exe'),
    [int]$Monitor = 2,
    [string]$Corpus = (Join-Path $env:TEMP 'opencode\cf_m8'),
    [string]$OutDir = (Join-Path $env:TEMP 'opencode\cf_m8_results'),
    [double]$SoakMinutes = 5,
    [string]$NtfyTopic = $env:COMICFLOW_NTFY_TOPIC,
    [string]$NotifyWebhook = $env:COMICFLOW_NOTIFY_WEBHOOK,
    [switch]$NoToast,
    [switch]$Build
)

$ErrorActionPreference = 'Stop'
$Exe = [System.IO.Path]::GetFullPath($Exe)
if ($Build) {
    Push-Location (Join-Path $PSScriptRoot '..')
    try {
        cargo build --release --workspace
        # Diagnostic/automation flags are behind the dev-tools feature.
        cargo build --release -p comicflow-app --features dev-tools
    } finally { Pop-Location }
}
if (-not (Test-Path -LiteralPath $Exe)) {
    throw "release 실행 파일이 없습니다: $Exe (먼저 cargo build --release)"
}
$Cli = Join-Path (Split-Path $Exe) 'comicflow-cli.exe'
if (-not (Test-Path -LiteralPath $Cli)) { throw "comicflow-cli.exe를 찾을 수 없습니다: $Cli" }
if (-not (Test-Path -LiteralPath $Corpus)) {
    python (Join-Path $PSScriptRoot 'make_m8_corpus.py')
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$settings = Join-Path $OutDir 'settings-m8.json'
$pages = Join-Path $Corpus 'pages'
$corruptDir = Join-Path $Corpus 'corrupt'
$mixed = Join-Path $env:TEMP 'opencode\cf_m6\test.exr'
$failures = 0
$testStartedAt = Get-Date
$memoryInconclusive = $false
$sessionEvents = @()
$processName = [System.IO.Path]::GetFileNameWithoutExtension($Exe)

trap {
    $message = "중단됨: $($_.Exception.Message)"
    Write-Warning $message
    Send-CompletionNotification "ComicFlow M8 FAILED" $message
    exit 1
}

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
public class CfM8Window {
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
        cache_mb          = 256
        prefetch          = 2
        recent            = @()
        last_pages        = @{}
    } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $Path -Encoding UTF8
}

function Get-PrivateWorkingSetMB {
    try {
        $sample = Get-Counter "\Process($processName)\Working Set - Private" -ErrorAction Stop
        $bytes = ($sample.CounterSamples | Measure-Object -Property CookedValue -Sum).Sum
        return [math]::Round($bytes / 1MB, 1)
    } catch {
        return $null
    }
}

function Get-Sample($Process) {
    $Process.Refresh()
    [pscustomobject]@{
        Time      = (Get-Date).ToString('HH:mm:ss')
        WorkingSet = [math]::Round($Process.WorkingSet64 / 1MB, 1)
        PrivateWS = Get-PrivateWorkingSetMB
        Private   = [math]::Round($Process.PrivateMemorySize64 / 1MB, 1)
    }
}

function Send-CompletionNotification {
    param(
        [string]$Title,
        [string]$Message
    )
    Write-Host ''
    Write-Host "NOTIFY  $Title" -ForegroundColor Cyan
    Write-Host "        $Message"

    # Best-effort local alert; the RDP session may be disconnected.
    if (-not $NoToast) {
        try { [System.Media.SystemSounds]::Exclamation.Play() } catch {}
        try {
            $toastXml = @"
<toast><visual><binding template="ToastGeneric"><text>$Title</text><text>$Message</text></binding></visual><audio src="ms-winsoundevent:Notification.Default"/></toast>
"@
            [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType=WindowsRuntime] | Out-Null
            [Windows.UI.Notifications.ToastNotification, Windows.UI.Notifications, ContentType=WindowsRuntime] | Out-Null
            $xml = New-Object Windows.Data.Xml.Dom.XmlDocument
            $xml.LoadXml($toastXml)
            $toast = [Windows.UI.Notifications.ToastNotification]::new($xml)
            $appId = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
            [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($appId).Show($toast)
        } catch {
            Write-Warning "toast 알림 실패: $($_.Exception.Message)"
        }
    }

    if ($NtfyTopic) {
        try {
            $headers = @{ Title = $Title; Priority = 'high'; Tags = 'computer' }
            $uri = "https://ntfy.sh/$($NtfyTopic.TrimStart('/'))"
            Invoke-RestMethod -Method Post -Uri $uri -Headers $headers -Body $Message -TimeoutSec 20 | Out-Null
            Write-Host '        ntfy 전송 완료' -ForegroundColor Green
        } catch {
            Write-Warning "ntfy 전송 실패: $($_.Exception.Message)"
        }
    }

    if ($NotifyWebhook) {
        try {
            if ($NotifyWebhook -match 'discord(app)?\.com/api/webhooks') {
                $payload = @{ content = "**$Title**`n$Message" } | ConvertTo-Json -Depth 3
            } elseif ($NotifyWebhook -match 'hooks\.slack\.com') {
                $payload = @{ text = "*$Title*`n$Message" } | ConvertTo-Json -Depth 3
            } else {
                $payload = @{ title = $Title; text = $Message; content = "**$Title**`n$Message" } | ConvertTo-Json -Depth 3
            }
            Invoke-RestMethod -Method Post -Uri $NotifyWebhook -ContentType 'application/json' -Body $payload -TimeoutSec 20 | Out-Null
            Write-Host '        webhook 전송 완료' -ForegroundColor Green
        } catch {
            Write-Warning "webhook 전송 실패: $($_.Exception.Message)"
        }
    }

    if (-not $NtfyTopic -and -not $NotifyWebhook) {
        Write-Host '        (원격 알림 없음: -NtfyTopic 또는 -NotifyWebhook / 환경변수 설정)' -ForegroundColor DarkGray
    }
}

function Get-SessionChangeEvents {
    param([datetime]$Start, [datetime]$End)
    @(
        Get-WinEvent -FilterHashtable @{
            LogName   = 'Microsoft-Windows-TerminalServices-LocalSessionManager/Operational'
            StartTime = $Start
            EndTime   = $End
        } -ErrorAction SilentlyContinue |
            Where-Object { $_.Id -in 24, 40 }
    )
}


Add-Type @"
using System;
using System.Runtime.InteropServices;
public class CfM8Key {
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
    const uint WM_KEYDOWN = 0x100;
    const uint WM_KEYUP = 0x101;
    public static void Tap(IntPtr hWnd, byte vk) {
        PostMessage(hWnd, WM_KEYDOWN, (IntPtr)vk, (IntPtr)0x00000001);
        System.Threading.Thread.Sleep(40);
        PostMessage(hWnd, WM_KEYUP, (IntPtr)vk, unchecked((IntPtr)0xC0000001));
    }
}
"@ -ErrorAction SilentlyContinue

function Assert-Placement($Process, [string]$Name) {
    $placed = $false
    $rect = New-Object 'CfM8Window+RECT'
    for ($attempt = 0; $attempt -lt 20 -and -not $placed; $attempt++) {
        Start-Sleep -Milliseconds 200
        $Process.Refresh()
        $handle = $Process.MainWindowHandle
        if ($handle -eq [IntPtr]::Zero) { continue }
        $candidate = New-Object 'CfM8Window+RECT'
        if ([CfM8Window]::GetWindowRect($handle, [ref]$candidate) -and
            ($candidate.Right - $candidate.Left) -gt 400) {
            $rect = $candidate
            $placed = $true
        }
    }
    if (-not $placed) {
        Fail "$Name (창 위치를 찾지 못했습니다)"
        return
    }
    if ($Monitor -gt 1 -and $rect.Left -lt $secondaryX) {
        Fail "$Name 창이 기본 모니터에 있습니다 (x=$($rect.Left), secondary=$secondaryX)"
    } else {
        Pass "$Name 모니터 배치 x=$($rect.Left) y=$($rect.Top)"
    }
}

function Start-TestApp {
    param([string[]]$Arguments)
    $all = @('--settings', $settings) + $Arguments + @('--monitor', "$Monitor")
    return Start-Process -FilePath $Exe -ArgumentList $all -PassThru
}

$crashLog = Join-Path $env:APPDATA 'ComicFlow\crash.log'
$crashBefore = if (Test-Path -LiteralPath $crashLog) { (Get-Item -LiteralPath $crashLog).Length } else { 0 }
New-TestSettings -Path $settings

# Absolute Working Set depends on the GPU/driver and on RDP's virtual display
# (this session baselines around 430 MB even on the home screen). Use the
# home-screen process as the baseline so the ceilings still catch leaks without
# failing solely because the environment is heavier than a local console.
$baselineProcess = Start-TestApp @('--home', '--smoke', '4')
Start-Sleep -Seconds 2
$baseline = Get-Sample $baselineProcess
$baselineProcess.WaitForExit()
# RDP's virtual display and the integrated GPU add a large, variable baseline
# (often 450-600 MB) that is unrelated to the page caches. Keep the growth
# check strict, but give RDP runs a wider absolute ceiling so short samples do
# not fail just because of the remote-desktop compositor.
$isRdp = $env:SESSIONNAME -like 'RDP*'
if ($isRdp) {
    $wsCeiling = [math]::Max(1000.0, [double]$baseline.WorkingSet + 600.0)
    $privateCeiling = [math]::Max(900.0, [double]$baseline.PrivateWS + 600.0)
} else {
    $wsCeiling = [math]::Max(400.0, [double]$baseline.WorkingSet + 150.0)
    $privateCeiling = [math]::Max(350.0, [double]$baseline.PrivateWS + 150.0)
}
Write-Host ("baseline WS={0:N1} MB private={1:N1} MB -> ceilings WS={2:N0} private={3:N0} (RDP={4})" -f `
    $baseline.WorkingSet, $baseline.PrivateWS, $wsCeiling, $privateCeiling, $isRdp)

function Assert-NoCrash([string]$Name) {
    $after = if (Test-Path -LiteralPath $crashLog) { (Get-Item -LiteralPath $crashLog).Length } else { 0 }
    Check "$Name crash log" ($after -le $crashBefore) "before=$crashBefore after=$after"
}

Write-Host ''
Write-Host "M8 안정화 — 실행 창은 모니터 $Monitor (보조 모니터 x=$secondaryX)"
Write-Host "corpus: $Corpus"
Write-Host "results: $OutDir"
Write-Host "soak: $SoakMinutes 분"

# 1. Corrupt/truncated inputs must fail gracefully, not crash.
Write-Host ''
Write-Host 'corrupt'
$corruptFiles = Get-ChildItem -LiteralPath $corruptDir -File | Sort-Object Name
foreach ($file in $corruptFiles) {
    $name = "{0}_{1}" -f $file.BaseName, $file.Extension.TrimStart('.')
    $shot = Join-Path $OutDir "corrupt_$name.png"
    Remove-Item -LiteralPath $shot -ErrorAction SilentlyContinue
    $process = Start-TestApp @(
        '--open', $file.FullName,
        '--screenshot', $shot, '--screenshot-delay', '1600', '--smoke', '3'
    )
    $process.WaitForExit()
    Check "corrupt $($file.Name) exit" ($process.ExitCode -eq 0) "exit=$($process.ExitCode)"
    Check "corrupt $($file.Name) screenshot" (Test-Path -LiteralPath $shot)

    $output = & $Cli --self-test $file.FullName 2>&1 | Out-String
    Check "corrupt $($file.Name) CLI rejects" ($LASTEXITCODE -ne 0) "exit=$LASTEXITCODE"
}
$process = Start-TestApp @(
    '--open', (Join-Path $Corpus 'does_not_exist.jpg'),
    '--screenshot', (Join-Path $OutDir 'missing_path.png'),
    '--screenshot-delay', '1400', '--smoke', '3'
)
Assert-Placement $process 'missing_path'
$process.WaitForExit()
Check 'missing path exit' ($process.ExitCode -eq 0) "exit=$($process.ExitCode)"
Check 'missing path screenshot' (Test-Path -LiteralPath (Join-Path $OutDir 'missing_path.png'))
Assert-NoCrash 'corrupt suite'

# 1b. Valid HEIC/AVIF pages must decode and paint, not just the corrupt ones.
$codecPages = @(
    Get-ChildItem -LiteralPath $pages -File |
        Where-Object { $_.Extension -in '.heic', '.heif', '.avif' }
)
Check 'HEIC/AVIF pages present' ($codecPages.Count -ge 2) "count=$($codecPages.Count)"
foreach ($file in $codecPages) {
    $shot = Join-Path $OutDir ("codec_{0}.png" -f $file.BaseName)
    Remove-Item -LiteralPath $shot -ErrorAction SilentlyContinue
    $process = Start-TestApp @(
        '--open', $file.FullName,
        '--screenshot', $shot, '--screenshot-delay', '1800', '--smoke', '3'
    )
    $process.WaitForExit()
    Check "codec $($file.Name) exit" ($process.ExitCode -eq 0) "exit=$($process.ExitCode)"
    Check "codec $($file.Name) screenshot" (Test-Path -LiteralPath $shot)
}
Assert-NoCrash 'codec pages'

# 2. 100 source open/close cycles.
Write-Host ''
Write-Host 'open/close x100'
$openShot = $null
$process = Start-TestApp @(
    '--open', $pages, '--stress-open', '100',
    '--smoke', '65'
)
Assert-Placement $process 'open_close'
$samples = New-Object System.Collections.Generic.List[object]
$deadline = (Get-Date).AddSeconds(60)
while (-not $process.HasExited -and (Get-Date) -lt $deadline) {
    $samples.Add((Get-Sample $process))
    Start-Sleep -Seconds 5
}
$process.WaitForExit()
Check 'open/close exit' ($process.ExitCode -eq 0) "exit=$($process.ExitCode)"
if ($samples.Count -ge 3) {
    $first = ($samples | Select-Object -First 2 | Measure-Object -Property WorkingSet -Average).Average
    $last = ($samples | Select-Object -Last 2 | Measure-Object -Property WorkingSet -Average).Average
    $delta = $last - $first
    Check 'open/close WS stable' ($delta -lt 80) "first=$([math]::Round($first,1)) last=$([math]::Round($last,1)) delta=$([math]::Round($delta,1))"
    Check 'open/close WS ceiling' ($last -lt $wsCeiling) "last=$([math]::Round($last,1)) MB ceiling=$([math]::Round($wsCeiling,1))"
} else {
    Fail 'open/close samples'
}
$samples | Export-Csv -LiteralPath (Join-Path $OutDir 'open_close_samples.csv')
Assert-NoCrash 'open/close'

# 3. 100 page navigations and 100 texture reopens.
Write-Host ''
Write-Host 'navigation/reopen'
$process = Start-TestApp @(
    '--open', $pages, '--stress-nav', '100',
    '--screenshot', (Join-Path $OutDir 'nav100.png'), '--screenshot-delay', '16000', '--smoke', '20'
)
$process.WaitForExit()
Check 'stress-nav 100 exit' ($process.ExitCode -eq 0) "exit=$($process.ExitCode)"
Check 'stress-nav 100 screenshot' (Test-Path -LiteralPath (Join-Path $OutDir 'nav100.png'))

if (Test-Path -LiteralPath $mixed) {
    $process = Start-TestApp @(
        '--open', $mixed, '--stress-reopen', '100',
        '--screenshot', (Join-Path $OutDir 'reopen100.png'), '--screenshot-delay', '16000', '--smoke', '20'
    )
    $process.WaitForExit()
    Check 'stress-reopen 100 exit' ($process.ExitCode -eq 0) "exit=$($process.ExitCode)"
    Check 'stress-reopen 100 screenshot' (Test-Path -LiteralPath (Join-Path $OutDir 'reopen100.png'))
}
Assert-NoCrash 'navigation/reopen'

# 4. UI regression: welcome/toolbar screenshots and `[` / `]` folder navigation.
Write-Host ''
Write-Host 'ui'
New-TestSettings -Path $settings
$welcomeShot = Join-Path $OutDir 'welcome_design.png'
$process = Start-TestApp @(
    '--home', '--screenshot', $welcomeShot,
    '--screenshot-delay', '1800', '--smoke', '3'
)
Assert-Placement $process 'welcome_design'
$process.WaitForExit()
Check 'welcome screenshot' (Test-Path -LiteralPath $welcomeShot)

$toolbarShot = Join-Path $OutDir 'toolbar_design.png'
$process = Start-TestApp @(
    '--open', $pages, '--screenshot', $toolbarShot,
    '--screenshot-delay', '2200', '--smoke', '4'
)
Assert-Placement $process 'toolbar_design'
$process.WaitForExit()
Check 'toolbar screenshot' (Test-Path -LiteralPath $toolbarShot)

$navRoot = Join-Path $Corpus 'nav'
$navProcess = Start-TestApp @('--open', (Join-Path $navRoot 'vol1'), '--smoke', '18')
$handle = [IntPtr]::Zero
for ($attempt = 0; $attempt -lt 30 -and $handle -eq [IntPtr]::Zero; $attempt++) {
    Start-Sleep -Milliseconds 200
    $navProcess.Refresh()
    $candidate = $navProcess.MainWindowHandle
    if ($candidate -eq [IntPtr]::Zero) { continue }
    $rect = New-Object 'CfM8Window+RECT'
    if ([CfM8Window]::GetWindowRect($candidate, [ref]$rect) -and
        ($rect.Right - $rect.Left) -gt 400 -and
        $navProcess.MainWindowTitle -like '*vol1*') {
        $handle = $candidate
    }
}
if ($handle -eq [IntPtr]::Zero) {
    Fail 'folder nav (창 핸들을 찾지 못했습니다)'
} else {
    [CfM8Key]::Tap($handle, 0xDD) # ]
    Start-Sleep -Milliseconds 2200
    $navProcess.Refresh()
    Check 'folder nav ] -> vol2' ($navProcess.MainWindowTitle -like '*vol2*') $navProcess.MainWindowTitle
    [CfM8Key]::Tap($handle, 0xDD) # ]
    Start-Sleep -Milliseconds 2200
    $navProcess.Refresh()
    Check 'folder nav ] -> vol3' ($navProcess.MainWindowTitle -like '*vol3*') $navProcess.MainWindowTitle
    [CfM8Key]::Tap($handle, 0xDB) # [
    Start-Sleep -Milliseconds 2200
    $navProcess.Refresh()
    Check 'folder nav [ -> vol2' ($navProcess.MainWindowTitle -like '*vol2*') $navProcess.MainWindowTitle
}
$navProcess.WaitForExit()
Check 'folder nav exit' ($navProcess.ExitCode -eq 0) "exit=$($navProcess.ExitCode)"
Assert-NoCrash 'ui/folder-nav'

# 5. Mixed long-run soak. Memory is sampled externally and compared
#    first-stable vs last-stable to keep the 10% growth target.
Write-Host ''
Write-Host 'soak'
$soakShot = Join-Path $OutDir 'soak.png'
$soakStats = Join-Path $OutDir 'soak_stats.csv'
Remove-Item -LiteralPath $soakStats -ErrorAction SilentlyContinue
$smokeSeconds = [int]($SoakMinutes * 60 + 25)
$soakStartedAt = Get-Date
$process = Start-TestApp @(
    '--open', $pages, '--soak-minutes', "$SoakMinutes",
    '--soak-stats', $soakStats,
    '--smoke', "$smokeSeconds"
)
Assert-Placement $process 'soak'
$soak = New-Object System.Collections.Generic.List[object]
$soakDeadline = (Get-Date).AddSeconds($smokeSeconds + 5)
while (-not $process.HasExited -and (Get-Date) -lt $soakDeadline) {
    $soak.Add((Get-Sample $process))
    Start-Sleep -Seconds 10
}
$process.WaitForExit()
$soakEndedAt = Get-Date
Check 'soak exit' ($process.ExitCode -eq 0) "exit=$($process.ExitCode)"
$soak | Export-Csv -LiteralPath (Join-Path $OutDir 'soak_samples.csv')
$sessionEvents = @(Get-SessionChangeEvents $testStartedAt $soakEndedAt)
if ($sessionEvents.Count -gt 0) {
    $memoryInconclusive = $true
    Write-Warning "테스트 중 RDP 세션 변경 이벤트 $($sessionEvents.Count)건 감지 — 메모리 판정을 건너뜁니다."
    $sessionEvents | Select-Object TimeCreated, Id | Format-Table -AutoSize
}

# App-level leak checks are independent of the RDP/GPU working-set noise.
$maxTextures = 0
$maxRendererTextures = 0
$maxCachePages = 0
$maxContinuousPages = 0
if (Test-Path -LiteralPath $soakStats) {
    $stats = @(Import-Csv -LiteralPath $soakStats)
    if ($stats.Count -gt 0) {
        $maxTextures = ($stats | ForEach-Object { [double]$_.textures } | Measure-Object -Maximum).Maximum
        $maxRendererTextures = ($stats | ForEach-Object { [double]$_.renderer_textures } | Measure-Object -Maximum).Maximum
        $maxCachePages = ($stats | ForEach-Object { [double]$_.cache_pages } | Measure-Object -Maximum).Maximum
        $maxContinuousPages = ($stats | ForEach-Object { [double]$_.continuous_pages } | Measure-Object -Maximum).Maximum
        Check 'soak app textures bounded' ($maxTextures -le 128) "max=$maxTextures"
        Check 'soak renderer textures bounded' ($maxRendererTextures -le 256) "max=$maxRendererTextures"
        Check 'soak cache pages bounded' ($maxCachePages -le 64) "max=$maxCachePages"
        Check 'soak continuous pages bounded' ($maxContinuousPages -le 32) "max=$maxContinuousPages"
    } else {
        Fail 'soak stats samples'
    }
} else {
    Fail 'soak stats file'
}

if ($sessionEvents.Count -gt 0) {
    Pass "soak memory checks skipped (RDP session changed: $($sessionEvents.Count) events)"
} elseif ($soak.Count -ge 6) {
    $warm = $soak | Select-Object -Skip 2
    $firstWindow = $warm | Select-Object -First 3 | Measure-Object -Property WorkingSet -Average
    $lastWindow = $warm | Select-Object -Last 3 | Measure-Object -Property WorkingSet -Average
    $growth = if ($firstWindow.Average -gt 0) {
        ($lastWindow.Average - $firstWindow.Average) / $firstWindow.Average * 100.0
    } else { 0 }
    Check 'soak WS growth < 10%' ($growth -lt 10.0) ("first={0:N1} last={1:N1} growth={2:N1}%" -f $firstWindow.Average, $lastWindow.Average, $growth)
    $maxWs = ($soak | Measure-Object -Property WorkingSet -Maximum).Maximum
    Check 'soak WS ceiling' ($maxWs -lt $wsCeiling) "max=$([math]::Round($maxWs,1)) MB ceiling=$([math]::Round($wsCeiling,1))"
    $privateFirst = ($warm | Select-Object -First 3 | Measure-Object -Property PrivateWS -Average).Average
    $privateLast = ($warm | Select-Object -Last 3 | Measure-Object -Property PrivateWS -Average).Average
    Check 'soak private WS ceiling' ($privateLast -lt $privateCeiling) "first=$([math]::Round($privateFirst,1)) last=$([math]::Round($privateLast,1)) ceiling=$([math]::Round($privateCeiling,1))"
} else {
    Fail 'soak samples'
}
Assert-NoCrash 'soak'

# 5. Settings v2 round-trip remains intact after all stress.
$probe = Join-Path $OutDir 'settings_probe.json'
Remove-Item -LiteralPath $probe -ErrorAction SilentlyContinue
& $Exe --settings-test $probe | Out-Null
Check 'settings round-trip' ($LASTEXITCODE -eq 0)

Write-Host ''
$wsFirst = if ($soak.Count -gt 0) { $soak[0].WorkingSet } else { 0 }
$wsLast = if ($soak.Count -gt 0) { $soak[$soak.Count - 1].WorkingSet } else { 0 }
$wsMax = if ($soak.Count -gt 0) { ($soak | Measure-Object -Property WorkingSet -Maximum).Maximum } else { 0 }
$status = if ($failures -gt 0) {
    "FAIL ($failures checks)"
} elseif ($memoryInconclusive) {
    'PASS (memory inconclusive: RDP session changed)'
} else {
    'PASS'
}
$summary = @"
ComicFlow M8 soak result
Status: $status
Soak: $SoakMinutes min
Samples: $($soak.Count)
WS first/max/last: $wsFirst / $wsMax / $wsLast MB
App textures max: $maxTextures (renderer $maxRendererTextures)
Cache pages max: $maxCachePages / continuous pages max: $maxContinuousPages
RDP session events during test: $($sessionEvents.Count)
Results folder: $([System.IO.Path]::GetFileName($OutDir))
"@
$summary | Set-Content -LiteralPath (Join-Path $OutDir 'result.txt') -Encoding UTF8
Send-CompletionNotification "ComicFlow M8 $status" $summary

if ($failures -gt 0) {
    Write-Host "$failures check(s) failed" -ForegroundColor Red
    exit 1
}
Write-Host 'M8 checks passed' -ForegroundColor Green
Write-Host "results: $OutDir"
