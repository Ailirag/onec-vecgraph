<#
.SYNOPSIS
    Build the Rust parsing/indexing core (PyO3 module `onec_vecgraph_rust` + CLI `onec-indexer.exe`).
.DESCRIPTION
    Supports Windows GNU toolchain (self-contained Rust linker + portable w64devkit/MinGW GCC for sqlite3.c)
    as well as MSVC toolchains. Installs the compiled extension into the active/local `.venv` via maturin.
#>
param(
    [switch]$DebugBuild,
    [switch]$BuildWheel,
    [switch]$SkipCli,
    [string]$MingwBin = $env:MINGW_BIN
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $RepoRoot
try {
    $hostTriple = (rustc -vV | Select-String "^host:").ToString().Split(":")[1].Trim()
    if ($hostTriple -like "*-windows-gnu") {
        $sysroot = (rustc --print sysroot).Trim()
        $selfLib = Join-Path $sysroot "lib\rustlib\$hostTriple\lib\self-contained"
        if ($MingwBin -and (Test-Path $MingwBin)) {
            if ($env:PATH -notlike "*$MingwBin*") {
                $env:PATH = "$MingwBin;$env:PATH"
            }
            $env:CC = Join-Path $MingwBin "gcc.exe"
            $env:AR = Join-Path $MingwBin "ar.exe"
        }
        if (Test-Path $selfLib) {
            $env:RUSTFLAGS = "-C link-self-contained=yes -L native=$selfLib"
        }
    }

    $localBin = Join-Path $env:USERPROFILE ".local\bin"
    if ((Test-Path $localBin) -and ($env:PATH -notlike "*$localBin*")) {
        $env:PATH = "$localBin;$env:PATH"
    }

    $venv = Join-Path $RepoRoot ".venv"
    if (Test-Path $venv) {
        $env:VIRTUAL_ENV = $venv
    }

    if ($BuildWheel) {
        Write-Host "Building wheel for onec-vecgraph-rust..."
        if ($DebugBuild) {
            & maturin build --manifest-path rust/crates/onec-py/Cargo.toml --out dist
        } else {
            & maturin build --manifest-path rust/crates/onec-py/Cargo.toml --release --out dist
        }
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    } else {
        Write-Host "Building & installing onec_vecgraph_rust into .venv..."
        if ($DebugBuild) {
            & maturin develop --manifest-path rust/crates/onec-py/Cargo.toml
        } else {
            & maturin develop --manifest-path rust/crates/onec-py/Cargo.toml --release
        }
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }

    if (-not $SkipCli) {
        Write-Host "Building onec-indexer CLI..."
        if ($DebugBuild) {
            & cargo build --manifest-path rust/Cargo.toml -p onec-indexer
        } else {
            & cargo build --manifest-path rust/Cargo.toml -p onec-indexer --release
        }
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }

    Write-Host "Done."
} finally {
    Pop-Location
}
