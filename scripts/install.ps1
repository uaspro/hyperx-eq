<#
.SYNOPSIS
    Builds and installs HyperX EQ, registers its Start Menu shortcut, and enables Windows startup.
.PARAMETER SkipBuild
    Skip `cargo build --release` and install the already-built release binary.
.PARAMETER NoStartup
    Do not register HyperX EQ to launch automatically on Windows login.
.PARAMETER NoLaunch
    Do not start the tray app after installation.
.PARAMETER PresetName
    Optional NGENUITY preset name to import if config.toml does not exist yet.
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$NoStartup,
    [switch]$NoLaunch,
    [string]$PresetName = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $repoRoot "Cargo.toml"
$releaseExe = Join-Path $repoRoot "target\release\hyperx-eq.exe"

$installDir = Join-Path $env:LOCALAPPDATA "hyperx-eq"
$installedExe = Join-Path $installDir "hyperx-eq.exe"
$configPath = Join-Path $env:APPDATA "hyperx-eq\config.toml"
$startMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$shortcutPath = Join-Path $startMenuDir "HyperX EQ.lnk"

if (-not $SkipBuild) {
    Write-Host "Building hyperx-eq (release)..." -ForegroundColor Cyan
    & cargo build --release --manifest-path $manifest
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }
}

if (-not (Test-Path $releaseExe)) {
    throw "Release binary not found at $releaseExe. Run without -SkipBuild first."
}

$running = Get-Process -Name "hyperx-eq" -ErrorAction SilentlyContinue
if ($running) {
    Write-Host "Stopping running hyperx-eq instance..." -ForegroundColor Yellow
    $running | Stop-Process -Force
    Start-Sleep -Milliseconds 300
}

New-Item -ItemType Directory -Force -Path $installDir | Out-Null
Copy-Item -Path $releaseExe -Destination $installedExe -Force
Write-Host "Installed binary -> $installedExe" -ForegroundColor Green

# Register Start Menu shortcut using the icon embedded inside hyperx-eq.exe
New-Item -ItemType Directory -Force -Path $startMenuDir | Out-Null
$wsh = New-Object -ComObject WScript.Shell
$lnk = $wsh.CreateShortcut($shortcutPath)
$lnk.TargetPath = $installedExe
$lnk.WorkingDirectory = $installDir
$lnk.IconLocation = "$installedExe,0"
$lnk.Description = "HyperX Cloud Alpha 2 Wireless Onboard Hardware DSP Equalizer"
$lnk.Save()
Write-Host "Registered Start Menu shortcut -> $shortcutPath" -ForegroundColor Green

# Optionally import a preset from NGENUITY preferences if requested and config.toml does not exist yet
$ngenuityPrefs = Join-Path $env:APPDATA "NGENUITY\preferences.json"
if ($PresetName -and -not (Test-Path $configPath) -and (Test-Path $ngenuityPrefs)) {
    Write-Host "Importing '$PresetName' from NGENUITY preferences..." -ForegroundColor Cyan
    $importProc = Start-Process -FilePath $installedExe -ArgumentList @("--import-ngenuity", $PresetName) -Wait -PassThru
    if ($importProc.ExitCode -ne 0) {
        throw "Failed to import preset '$PresetName' (exit code $($importProc.ExitCode))."
    }
}

if (-not $NoStartup) {
    $startupProc = Start-Process -FilePath $installedExe -ArgumentList "--install-startup" -Wait -PassThru
    if ($startupProc.ExitCode -ne 0) {
        throw "Failed to register Windows startup entry (exit code $($startupProc.ExitCode))."
    }
    Write-Host "Enabled Windows login auto-start (HKCU Run\HyperXEQ)." -ForegroundColor Green
}

if (-not $NoLaunch) {
    Write-Host "Starting HyperX EQ Studio..." -ForegroundColor Cyan
    Start-Process -FilePath $installedExe
}

Write-Host "Done." -ForegroundColor Green
