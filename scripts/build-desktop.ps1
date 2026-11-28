<#
.SYNOPSIS
    Compila la app de escritorio de MILT AI: backend (PyInstaller) + interfaz + Tauri (NSIS).
.PARAMETER NoVoice
    Excluye el reconocimiento de voz (paquete más pequeño).
.PARAMETER SkipBackend
    Reutiliza backend\dist\milt-backend sin volver a empaquetarlo.
.PARAMETER NoBundle
    Compila el ejecutable sin generar el instalador.
.EXAMPLE
    .\scripts\build-desktop.ps1
#>
param(
    [switch]$NoVoice,
    [switch]$SkipBackend,
    [switch]$NoBundle
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$backend = Join-Path $root 'backend'
$desktop = Join-Path $root 'desktop'
$env:COREPACK_ENABLE_DOWNLOAD_PROMPT = '0'

function Assert-Ok([string]$step) {
    if ($LASTEXITCODE -ne 0) { throw "$step falló (código $LASTEXITCODE)." }
}

function Find-Uv {
    $cmd = Get-Command uv -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $candidate = Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages" -Filter 'astral-sh.uv*' -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { Join-Path $_.FullName 'uv.exe' } | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $candidate) { throw 'No se encontró uv. Instálalo con: winget install astral-sh.uv' }
    return $candidate
}

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    $cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
    if (-not (Test-Path (Join-Path $cargoBin 'cargo.exe'))) {
        throw 'No se encontró Rust. Instálalo con: winget install Rustlang.Rustup'
    }
    $env:PATH = "$cargoBin;$env:PATH"
}

if (-not $SkipBackend) {
    $uv = Find-Uv
    Push-Location $backend
    try {
        if ($NoVoice) {
            $env:MILT_BUILD_VOICE = '0'
            & $uv sync --group build
        } else {
            $env:MILT_BUILD_VOICE = '1'
            & $uv sync --extra voice --group build
        }
        Assert-Ok 'uv sync'
        & (Join-Path $backend '.venv\Scripts\pyinstaller.exe') milt-backend.spec --noconfirm --log-level WARN
        Assert-Ok 'PyInstaller'

        # Prueba de humo: el ejecutable congelado arranca, atiende y se apaga de verdad.
        $env:MILT_TEST_SIDECAR = Join-Path $backend 'dist\milt-backend\milt-backend.exe'
        & (Join-Path $backend '.venv\Scripts\python.exe') -m pytest -q -p no:cacheprovider tests/unit/test_desktop.py
        Assert-Ok 'La prueba del ejecutable'
    } finally {
        Remove-Item Env:MILT_TEST_SIDECAR, Env:MILT_BUILD_VOICE -ErrorAction SilentlyContinue
        Pop-Location
    }
}

Push-Location $desktop
try {
    if (-not (Test-Path 'node_modules')) { corepack pnpm install --frozen-lockfile; Assert-Ok 'pnpm install' }
    if (-not $env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS = '3' }   # poca RAM
    if ($NoBundle) { corepack pnpm tauri build --no-bundle } else { corepack pnpm tauri build }
    Assert-Ok 'tauri build'
} finally { Pop-Location }

if (-not $NoBundle) {
    Get-ChildItem (Join-Path $desktop 'src-tauri\target\release\bundle\nsis') -Filter '*.exe' |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1 |
        ForEach-Object { Write-Host ("Instalador: {0} ({1:N0} MB)" -f $_.FullName, ($_.Length / 1MB)) -ForegroundColor Cyan }
}
