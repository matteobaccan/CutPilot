# SPDX-License-Identifier: MIT
# Copyright (c) 2026 Matteo Baccan
# https://github.com/matteobaccan/CutPilot

[CmdletBinding()]
param(
    [string]$Target = "",
    [switch]$SkipTests,
    [switch]$Dist
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    # Rilevamento automatico della toolchain MSVC così che link.exe di Git/coreutils non copra quello di Visual Studio.
    $vsRoots = @(
        "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC",
        "C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Tools\MSVC",
        "C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Tools\MSVC",
        "C:\Program Files\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC",
        "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC"
    )
    $msvcVerDir = $vsRoots |
        Where-Object { Test-Path $_ } |
        ForEach-Object { Get-ChildItem $_ -Directory | Sort-Object Name -Descending } |
        Select-Object -First 1

    if ($msvcVerDir) {
        $archDir = if ($Target -like "aarch64*") { "arm64" } else { "x64" }
        $msvcBin = Join-Path $msvcVerDir.FullName "bin\Hostx64\$archDir"
        $msvcLib = Join-Path $msvcVerDir.FullName "lib\$archDir"
        if (Test-Path (Join-Path $msvcBin "link.exe")) {
            $env:PATH = "$msvcBin;$env:PATH"
            if ($archDir -eq "arm64") {
                $env:CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_LINKER = Join-Path $msvcBin "link.exe"
            } else {
                $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = Join-Path $msvcBin "link.exe"
            }
        }
        $kitsLibRoot = "C:\Program Files (x86)\Windows Kits\10\Lib"
        if (Test-Path $kitsLibRoot) {
            $kitVer = Get-ChildItem $kitsLibRoot -Directory | Sort-Object Name -Descending | Select-Object -First 1
            if ($kitVer) {
                $umLib = Join-Path $kitVer.FullName "um\$archDir"
                $ucrtLib = Join-Path $kitVer.FullName "ucrt\$archDir"
                $env:LIB = "$msvcLib;$umLib;$ucrtLib"
            }
        }
        $msvcInc = Join-Path $msvcVerDir.FullName "include"
        $kitsIncRoot = "C:\Program Files (x86)\Windows Kits\10\Include"
        if (Test-Path $kitsIncRoot) {
            $kitIncVer = Get-ChildItem $kitsIncRoot -Directory | Sort-Object Name -Descending | Select-Object -First 1
            if ($kitIncVer) {
                $ucrtInc = Join-Path $kitIncVer.FullName "ucrt"
                $umInc = Join-Path $kitIncVer.FullName "um"
                $sharedInc = Join-Path $kitIncVer.FullName "shared"
                $env:INCLUDE = "$msvcInc;$ucrtInc;$umInc;$sharedInc"
            }
        }
        $kitsBinRoot = "C:\Program Files (x86)\Windows Kits\10\bin"
        if (Test-Path $kitsBinRoot) {
            $kitBinVer = Get-ChildItem $kitsBinRoot -Directory |
                Where-Object { Test-Path (Join-Path $_.FullName "$archDir\rc.exe") } |
                Sort-Object Name -Descending |
                Select-Object -First 1
            if ($kitBinVer) {
                $rcDir = Join-Path $kitBinVer.FullName $archDir
                $env:PATH = "$rcDir;$env:PATH"
            }
        }
    }

    if (-not $SkipTests) {
        Write-Host "==> Esecuzione cargo test..." -ForegroundColor Cyan
        cargo test
        if ($LASTEXITCODE -ne 0) { throw "cargo test fallito con exit code $LASTEXITCODE" }
    }

    Write-Host "==> Compilazione binario release..." -ForegroundColor Cyan
    if ([string]::IsNullOrWhiteSpace($Target)) {
        cargo build --release
    } else {
        cargo build --release --target $Target
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release fallito con exit code $LASTEXITCODE" }

    $binPath = if ([string]::IsNullOrWhiteSpace($Target)) {
        Join-Path $repoRoot "target\release\cutpilot.exe"
    } else {
        Join-Path $repoRoot "target\$Target\release\cutpilot.exe"
    }
    if (-not (Test-Path $binPath)) {
        throw "Binario compilato non trovato in $binPath"
    }
    Write-Host "Compilato: $binPath" -ForegroundColor Green

    if ($Dist) {
        $archLabel = if ($Target -like "aarch64*") { "arm64" } else { "x86_64" }
        $distDir = Join-Path $repoRoot "dist"
        $stageDir = Join-Path $distDir "cutpilot-windows-$archLabel"
        $zipPath = Join-Path $distDir "cutpilot-windows-$archLabel.zip"

        if (Test-Path $stageDir) { Remove-Item $stageDir -Recurse -Force }
        if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
        New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

        Copy-Item $binPath (Join-Path $stageDir "cutpilot.exe")
        Copy-Item (Join-Path $repoRoot "README.md") $stageDir
        Copy-Item (Join-Path $repoRoot "LICENSE") $stageDir
        Copy-Item (Join-Path $repoRoot ".env.example") $stageDir
        $icoPath = Join-Path $repoRoot "assets\branding\icon.ico"
        if (Test-Path $icoPath) {
            Copy-Item $icoPath (Join-Path $stageDir "icon.ico")
        }

        Compress-Archive -Path "$stageDir\*" -DestinationPath $zipPath -CompressionLevel Optimal
        Remove-Item $stageDir -Recurse -Force
        Write-Host "Pacchetto creato: $zipPath" -ForegroundColor Green
    }
} finally {
    Pop-Location
}
