<#
.SYNOPSIS
  Builds FileSync for Windows and packages the NSIS installer.

.DESCRIPTION
  Same steps as the Windows job in .github/workflows/ci.yml, for a local
  Windows PC. Run from anywhere:

    powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1
    powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1 -Install

  Prerequisites:
    - Rust (https://rustup.rs) with the default MSVC toolchain, plus the
      Visual Studio Build Tools "Desktop development with C++" workload
      (ring and blake3 compile C code with cl.exe).
    - NSIS (makensis), unless -NoInstaller. If it's missing, the script
      offers to install it with winget.

  Output goes to dist\:
    dist\filesync.exe                         the bare executable
    dist\FileSync-Setup-<version>-x64.exe     the installer

.PARAMETER NoInstaller
  Only build filesync.exe; skip NSIS.

.PARAMETER Install
  Run the built installer silently afterwards (per-user, no admin needed).

.PARAMETER SkipTests
  Skip `cargo test` before building.
#>
[CmdletBinding()]
param(
    [switch]$NoInstaller,
    [switch]$Install,
    [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

function Step($msg) { Write-Host "`n==> $msg" -ForegroundColor Cyan }

function Find-MakeNsis {
    $cmd = Get-Command makensis -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    foreach ($dir in @("${env:ProgramFiles(x86)}\NSIS", "$env:ProgramFiles\NSIS")) {
        if (Test-Path "$dir\makensis.exe") { return "$dir\makensis.exe" }
    }
    return $null
}

# ── prerequisites ──────────────────────────────────────────────────────────
Step "Checking prerequisites"
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "cargo not found. Install Rust from https://rustup.rs (MSVC toolchain) and reopen this terminal."
}
$hostTriple = (rustc -vV | Select-String '^host:').ToString().Split(' ')[1]
if ($hostTriple -notlike '*-msvc') {
    Write-Warning "Rust host toolchain is $hostTriple; the MSVC toolchain is expected (rustup default stable-msvc)."
}

$makensis = $null
if (-not $NoInstaller) {
    $makensis = Find-MakeNsis
    if (-not $makensis) {
        $answer = Read-Host "NSIS (makensis) not found. Install it now with winget? [Y/n]"
        if ($answer -eq '' -or $answer -match '^[Yy]') {
            winget install --id NSIS.NSIS -e --accept-source-agreements --accept-package-agreements
            $makensis = Find-MakeNsis
        }
        if (-not $makensis) {
            throw "makensis still not found. Install NSIS from https://nsis.sourceforge.io or rerun with -NoInstaller."
        }
    }
    Write-Host "makensis: $makensis"
}

# Version from Cargo.toml's [package] section.
$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
# NSIS's VIProductVersion needs strictly numeric X.Y.Z (strip "-pre1" etc.).
$versionNumeric = $version -replace '-.*$', ''
Write-Host "version: $version"

# ── build ──────────────────────────────────────────────────────────────────
if (-not $SkipTests) {
    Step "Running tests"
    cargo test
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed" }
}

Step "Building release binary"
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

$releaseDir = Join-Path $repo 'target\release'
$exe = Join-Path $releaseDir 'filesync.exe'
if (-not (Test-Path $exe)) {
    # Freshly built unsigned Rust binaries are a known Defender false-positive
    # magnet; quarantine shows up as the file vanishing right after the build.
    throw "filesync.exe missing from $releaseDir (check Windows Defender's protection history)"
}

$dist = Join-Path $repo 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
Copy-Item $exe $dist -Force
Write-Host "Built $dist\filesync.exe"

if ($NoInstaller) { return }

# ── installer ──────────────────────────────────────────────────────────────
Step "Rendering installer icon"
$ico = Join-Path $releaseDir 'app.ico'
Remove-Item $ico -ErrorAction SilentlyContinue
# Release builds are GUI-subsystem executables: PowerShell wouldn't wait for
# them with `&`, and $LASTEXITCODE is unreliable, so wait explicitly and
# check the output file instead.
Start-Process -FilePath $exe -ArgumentList @('--emit-ico', "`"$ico`"") -Wait -NoNewWindow
if (-not (Test-Path $ico)) { throw "--emit-ico did not produce $ico" }

Step "Building installer"
$setup = Join-Path $dist "FileSync-Setup-$version-x64.exe"
& $makensis `
    "-DEXE_PATH=$exe" `
    "-DICO_PATH=$ico" `
    "-DPRODUCT_VERSION=$version" `
    "-DFILE_VERSION=$versionNumeric" `
    "-DOUT_FILE=$setup" `
    (Join-Path $repo 'packaging\windows\installer.nsi')
if ($LASTEXITCODE -ne 0) { throw "makensis failed with exit code $LASTEXITCODE" }
Write-Host "Built $setup" -ForegroundColor Green

if ($Install) {
    Step "Installing"
    # A running instance would hold filesync.exe open; ask it to quit first.
    Get-Process filesync -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Process -FilePath $setup -ArgumentList '/S' -Wait
    Write-Host "Installed to $env:LOCALAPPDATA\Programs\FileSync" -ForegroundColor Green
}
