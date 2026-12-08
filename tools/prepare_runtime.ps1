#Requires -Version 7.0
<#
.SYNOPSIS
    Copies runtime DLLs (pdfium) next to the built executable.

.EXAMPLE
    ./tools/prepare_runtime.ps1
    ./tools/prepare_runtime.ps1 -Dest target/release
#>
[CmdletBinding()]
param(
    [string]$Dest = (Join-Path $PSScriptRoot '..\target\release'),
    # Optional supply-chain pin; pass the hash of the exact pdfium.dll release
    # used by the build (or set COMICFLOW_PDFIUM_SHA256).
    [string]$ExpectedSha256 = $env:COMICFLOW_PDFIUM_SHA256
)

$ErrorActionPreference = 'Stop'
$Dest = [System.IO.Path]::GetFullPath($Dest)
New-Item -ItemType Directory -Force -Path $Dest | Out-Null

$candidates = @(
    $env:COMICFLOW_PDFIUM_DLL,
    (Join-Path $env:USERPROFILE 'scoop\persist\python\Lib\site-packages\pypdfium2_raw\pdfium.dll'),
    (Join-Path $env:USERPROFILE 'scoop\apps\python\current\Lib\site-packages\pypdfium2_raw\pdfium.dll'),
    (Join-Path $PSScriptRoot '..\..\viewer\dist\ComicFlow\_internal\pypdfium2_raw\pdfium.dll'),
    (Join-Path $PSScriptRoot '..\pdfium.dll')
)

$source = $candidates |
    Where-Object { $_ -and (Test-Path -LiteralPath $_) } |
    Select-Object -First 1
if (-not $source) {
    throw "pdfium.dll을 찾지 못했습니다. COMICFLOW_PDFIUM_DLL을 설정하거나 DLL을 $Dest 에 복사하세요."
}

if ($ExpectedSha256) {
    $actual = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash
    if ($actual -ne $ExpectedSha256.Trim().ToUpperInvariant()) {
        throw "pdfium.dll SHA-256 mismatch: expected $ExpectedSha256, got $actual"
    }
    Write-Host "pdfium.dll sha256: $actual"
}

$target = Join-Path $Dest 'pdfium.dll'
Copy-Item -LiteralPath $source -Destination $target -Force
Write-Host "pdfium.dll: $source -> $target"
