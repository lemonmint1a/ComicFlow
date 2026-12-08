#Requires -Version 7.0
<#
.SYNOPSIS
    Regression test for archive member names that used to break external tools.

.DESCRIPTION
    Creates archives whose entries contain `[brackets]` and a leading `-`, then
    decodes every page through comicflow-cli. bsdtar treats member names as
    patterns and 7-Zip treats `-name` as a switch, so these names exercise the
    escaping and `--` separator in external_archive.rs.

.EXAMPLE
    pwsh -NoProfile -File tools\test_archives.ps1
#>
param(
    [string]$Cli = (Join-Path $PSScriptRoot '..\target\release\comicflow-cli.exe'),
    [string]$OutDir = (Join-Path $env:TEMP 'opencode\cf_archive_test')
)

$ErrorActionPreference = 'Stop'

function Fail([string]$Message) {
    Write-Host "FAIL  $Message" -ForegroundColor Red
    exit 1
}

if (-not (Test-Path -LiteralPath $Cli)) {
    Fail "comicflow-cli.exe not found: $Cli (build release first)"
}

$cli = (Resolve-Path -LiteralPath $Cli).Path
$root = $OutDir
Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $root | Out-Null

$src = Join-Path $root 'src'
New-Item -ItemType Directory -Path $src | Out-Null
$tiny = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\crates\comicflow-core\tests\assets\tiny.png')).Path
Copy-Item -LiteralPath $tiny -Destination (Join-Path $src '[G] 01.png')
Copy-Item -LiteralPath $tiny -Destination (Join-Path $src '-dash 02.png')

function Test-Archive([string]$Label, [string]$Path, [int]$Pages) {
    $output = & $cli --self-test $Path 2>&1 | Out-String
    $exit = $LASTEXITCODE
    if ($exit -ne 0) {
        Fail "$Label (exit $exit)`n$output"
    }
    if ($output -notmatch "pages:\s+$Pages ok") {
        Fail "$Label (expected $Pages pages)`n$output"
    }
    Write-Host "OK    $Label"
}

$seven = Get-Command 7z -ErrorAction SilentlyContinue
if ($seven) {
    $sevenArchive = Join-Path $root 'names.cb7'
    Push-Location $src
    try {
        & 7z a -t7z $sevenArchive -- '[G] 01.png' '-dash 02.png' | Out-Null
        $sevenExit = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    if ($sevenExit -ne 0) { Fail '7z archive creation failed' }
    Test-Archive '7z [brackets] and -dash names' $sevenArchive 2
} else {
    Write-Host 'SKIP  7z (not installed)'
}

$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
if (-not (Test-Path -LiteralPath $tar)) { Fail 'System32\tar.exe not found' }
$tarArchive = Join-Path $root 'names.tar'
& $tar -cf $tarArchive -C $src -- '[G] 01.png' '-dash 02.png'
if ($LASTEXITCODE -ne 0) { Fail 'tar archive creation failed' }

# A tar stream renamed to .cbr goes through the external-archive source and
# its tar path, which is the code that escapes member names.
$cbr = Join-Path $root 'names.cbr'
Copy-Item -LiteralPath $tarArchive -Destination $cbr
Test-Archive 'tar [brackets] and -dash names (as .cbr)' $cbr 2

Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
Write-Host 'archive name regression passed'
