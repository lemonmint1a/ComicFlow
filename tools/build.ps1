#Requires -Version 7.0
<#
.SYNOPSIS
    Builds the release/portable/installer packages for ComicFlow (M7).

.EXAMPLE
    ./tools/build.ps1
    ./tools/build.ps1 -SkipInstaller -NoPortable
#>
[CmdletBinding()]
param(
    [switch]$SkipInstaller,
    [switch]$NoPortable
)

$ErrorActionPreference = 'Stop'
$root = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
Push-Location $root
try {
    $versionLine = Select-String -LiteralPath (Join-Path $root 'Cargo.toml') -Pattern '^version = "([^"]+)"' |
        Select-Object -First 1
    if (-not $versionLine) { throw 'Cargo.toml에서 [workspace.package] version을 찾지 못했습니다.' }
    $version = $versionLine.Matches[0].Groups[1].Value

    Write-Host "ComicFlow $version 빌드" -ForegroundColor Cyan
    if (-not (Get-Command nasm -ErrorAction SilentlyContinue)) {
        throw 'NASM이 필요합니다 (rav1d AV1 디코더 빌드). 설치: scoop install nasm'
    }
    cargo build --release --workspace
    if ($LASTEXITCODE -ne 0) { throw "cargo build 실패 (exit $LASTEXITCODE)" }

    $exe = Join-Path $root 'target\release\comicflow.exe'
    if (-not (Test-Path -LiteralPath $exe)) { throw "실행 파일이 없습니다: $exe" }

    $stage = Join-Path $root 'dist\ComicFlow'
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null

    Copy-Item -LiteralPath $exe -Destination $stage -Force
    Copy-Item -LiteralPath (Join-Path $root 'README.md') -Destination $stage -Force
    foreach ($notice in 'LICENSE', 'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD_PARTY_NOTICES.txt', 'SOURCE-OFFER.txt') {
        Copy-Item -LiteralPath (Join-Path $root $notice) -Destination $stage -Force
    }
    Copy-Item -LiteralPath (Join-Path $root 'licenses') -Destination $stage -Recurse -Force
    & (Join-Path $PSScriptRoot 'prepare_runtime.ps1') -Dest $stage

    $exeSize = [math]::Round((Get-Item -LiteralPath (Join-Path $stage 'comicflow.exe')).Length / 1MB, 2)
    Write-Host "stage: $stage (comicflow.exe $exeSize MB)" -ForegroundColor Green

    $dist = Join-Path $root 'dist'
    New-Item -ItemType Directory -Force -Path $dist | Out-Null

    & (Join-Path $PSScriptRoot 'make_source_bundle.ps1') -Version $version -OutDir $dist

    if (-not $NoPortable) {
        $archiveName = "ComicFlow-$version-portable.7z"
        $archive = Join-Path $dist $archiveName
        Remove-Item -LiteralPath $archive -ErrorAction SilentlyContinue
        $sevenZip = Get-Command 7z -ErrorAction SilentlyContinue |
            Select-Object -ExpandProperty Source -First 1
        if (-not $sevenZip) {
            $candidates = @(
                'C:\Program Files\7-Zip\7z.exe',
                'C:\Program Files (x86)\7-Zip\7z.exe'
            )
            $sevenZip = $candidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
        }
        if ($sevenZip) {
            Push-Location $dist
            try {
                & $sevenZip a -t7z -mx=9 $archiveName (Split-Path $stage -Leaf) | Out-Null
            } finally { Pop-Location }
            if ($LASTEXITCODE -eq 0) {
                $size = [math]::Round((Get-Item -LiteralPath $archive).Length / 1MB, 2)
                Write-Host "portable: $archive ($size MB)" -ForegroundColor Green
            } else {
                Write-Warning "7z 압축 실패 (exit $LASTEXITCODE)"
            }
        } else {
            $zip = [System.IO.Path]::ChangeExtension($archive, '.zip')
            Remove-Item -LiteralPath $zip -ErrorAction SilentlyContinue
            Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal
            Write-Warning "7z가 없어 ZIP으로 대체했습니다: $zip"
        }
    }

    if (-not $SkipInstaller) {
        $iscc = Get-Command iscc -ErrorAction SilentlyContinue |
            Select-Object -ExpandProperty Source -First 1
        if (-not $iscc) {
            $candidates = @(
                'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
                'C:\Program Files\Inno Setup 6\ISCC.exe',
                (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
                'C:\Program Files (x86)\Inno Setup 5\ISCC.exe',
                (Join-Path $env:USERPROFILE 'scoop\shims\iscc.exe')
            )
            $iscc = $candidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
        }
        if ($iscc) {
            & $iscc "/DAppVersion=$version" "/DSourceDir=$stage" "/DOutputDir=$dist" `
                (Join-Path $root 'installer.iss')
            if ($LASTEXITCODE -eq 0) {
                Get-ChildItem -LiteralPath $dist -Filter 'ComicFlow-Setup-*.exe' |
                    Sort-Object LastWriteTime -Descending |
                    Select-Object -First 1 |
                    ForEach-Object {
                        $size = [math]::Round($_.Length / 1MB, 2)
                        Write-Host "installer: $($_.FullName) ($size MB)" -ForegroundColor Green
                    }
            } else {
                Write-Warning "Inno Setup 빌드 실패 (exit $LASTEXITCODE)"
            }
        } else {
            Write-Warning 'Inno Setup(ISCC.exe)을 찾지 못해 설치 프로그램을 건너뜁니다.'
            Write-Host '  winget install --id JRSoftware.InnoSetup -e 로 설치할 수 있습니다.' -ForegroundColor DarkGray
        }
    }
} finally {
    Pop-Location
}
