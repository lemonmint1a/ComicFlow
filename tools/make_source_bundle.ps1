#Requires -Version 7.0
<#
.SYNOPSIS
    Builds the LGPL source bundle attached to a ComicFlow release.

.DESCRIPTION
    Packages the ComicFlow source tree (without target/dist/docs) together with
    the unmodified rawler source from the Cargo registry, the LGPL-2.1 text,
    SOURCE-OFFER.txt and SOURCE-BUILD.md. The result is a single
    ComicFlow-<version>-source.zip next to the installer and portable archive.

.EXAMPLE
    pwsh -NoProfile -File tools\make_source_bundle.ps1 -Version 1.0.2
#>
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$OutDir = (Join-Path $PSScriptRoot '..\dist'),
    [string]$RawlerVersion = '0.8.0'
)

$ErrorActionPreference = 'Stop'

$root = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$out = [System.IO.Path]::GetFullPath($OutDir)
New-Item -ItemType Directory -Force -Path $out | Out-Null

$stage = Join-Path $env:TEMP "opencode\cf_source_bundle\ComicFlow-$Version-source"
Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $stage | Out-Null

$robocopy = Join-Path $env:SystemRoot 'System32\robocopy.exe'
if (-not (Test-Path -LiteralPath $robocopy)) { throw "robocopy.exe not found: $robocopy" }

# Application source: exclude build output, the private git history, local docs
# and agent data. The vendor fork is required for HDR builds, so it stays in.
$appStage = Join-Path $stage 'comicflow'
$appRobo = & $robocopy $root $appStage /E `
    /XD "$root\target" "$root\dist" "$root\.git" "$root\docs" "$root\.opencode" `
    /XF "*.log" "repomix*.xml" "repomix.ps1" /NFL /NDL /NJH /NJS /NP
if ($LASTEXITCODE -ge 8) {
    throw "copying the ComicFlow source failed (robocopy exit $LASTEXITCODE)"
}

# The exact crates.io source for the LGPL library, unmodified.
$rawler = $null
$cargoHomes = @(
    (Join-Path $env:USERPROFILE '.cargo'),
    (Join-Path $env:USERPROFILE 'scoop\persist\rustup\.cargo')
) | Where-Object { Test-Path -LiteralPath $_ }
foreach ($cargoHome in $cargoHomes) {
    $srcRoot = Join-Path $cargoHome 'registry\src'
    if (-not (Test-Path -LiteralPath $srcRoot)) { continue }
    $rawler = Get-ChildItem -LiteralPath $srcRoot -Directory |
        ForEach-Object { Join-Path $_.FullName "rawler-$RawlerVersion" } |
        Where-Object { Test-Path -LiteralPath $_ } |
        Select-Object -First 1
    if ($rawler) { break }
}
if (-not $rawler) {
    throw "rawler-$RawlerVersion source not found in the Cargo registry"
}

$rawlerStage = Join-Path $stage "rawler-$RawlerVersion"
$rawlerRobo = & $robocopy $rawler $rawlerStage /E /XF ".cargo-ok" `
    /NFL /NDL /NJH /NJS /NP
if ($LASTEXITCODE -ge 8) {
    throw "copying the rawler source failed (robocopy exit $LASTEXITCODE)"
}

# Keep the notices and build instructions at the bundle root as well as inside
# the application tree, so they are easy to find.
Copy-Item -LiteralPath (Join-Path $root 'SOURCE-OFFER.txt') -Destination $stage -Force
Copy-Item -LiteralPath (Join-Path $root 'SOURCE-BUILD.md') -Destination $stage -Force
Copy-Item -LiteralPath (Join-Path $root 'licenses') -Destination $stage -Recurse -Force

$commit = try { (git -C $root rev-parse HEAD 2>$null).Trim() } catch { 'unknown' }
$dirty = try {
    if ((git -C $root status --porcelain 2>$null | Measure-Object -Line).Lines -gt 0) { 'yes' } else { 'no' }
} catch { 'unknown' }
$manifest = @(
    "ComicFlow $Version source bundle",
    "Generated: $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss K')",
    "Commit: $commit",
    "Working tree dirty: $dirty",
    "rawler: $RawlerVersion (LGPL-2.1, unmodified crates.io source)",
    "ComicFlow license: MIT",
    "rawler license: LGPL-2.1 (licenses/LGPL-2.1.txt)"
)
Set-Content -LiteralPath (Join-Path $stage 'SOURCE-MANIFEST.txt') -Value $manifest -Encoding UTF8

$zip = Join-Path $out "ComicFlow-$Version-source.zip"
Remove-Item -LiteralPath $zip -ErrorAction SilentlyContinue
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal

Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue

$size = [math]::Round((Get-Item -LiteralPath $zip).Length / 1MB, 2)
Write-Host "source bundle: $zip ($size MB)" -ForegroundColor Green
