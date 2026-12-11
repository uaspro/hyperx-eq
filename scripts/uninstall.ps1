<#
.SYNOPSIS
    Uninstalls HyperX EQ, removes its Start Menu shortcut and Windows startup entry.
.PARAMETER RemoveConfig
    Also delete `%APPDATA%\hyperx-eq\config.toml`.
#>
[CmdletBinding()]
param(
    [switch]$RemoveConfig
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$installDir = Join-Path $env:LOCALAPPDATA "hyperx-eq"
$installedExe = Join-Path $installDir "hyperx-eq.exe"
$configDir = Join-Path $env:APPDATA "hyperx-eq"
$shortcutPath = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\HyperX EQ.lnk"

$running = Get-Process -Name "hyperx-eq" -ErrorAction SilentlyContinue
if ($running) {
    Write-Host "Stopping hyperx-eq..." -ForegroundColor Yellow
    $running | Stop-Process -Force
    Start-Sleep -Milliseconds 300
}

# Installed with HyperX-EQ-Setup.exe: let its uninstaller also remove the entry in Settings > Apps
$setupUninstaller = Join-Path $installDir "unins000.exe"
if (Test-Path $setupUninstaller) {
    Start-Process -FilePath $setupUninstaller -ArgumentList "/VERYSILENT", "/NORESTART" -Wait
}

if (Test-Path $installedExe) {
    Start-Process -FilePath $installedExe -ArgumentList "--uninstall-startup" -Wait | Out-Null
} else {
    Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "HyperXEQ" -ErrorAction SilentlyContinue
}

if (Test-Path $shortcutPath) {
    Remove-Item -Path $shortcutPath -Force
    Write-Host "Removed Start Menu shortcut." -ForegroundColor Green
}

if (Test-Path $installDir) {
    Remove-Item -Path $installDir -Recurse -Force
    Write-Host "Removed $installDir." -ForegroundColor Green
}

if ($RemoveConfig -and (Test-Path $configDir)) {
    Remove-Item -Path $configDir -Recurse -Force
    Write-Host "Removed config directory $configDir." -ForegroundColor Green
}

Write-Host "HyperX EQ uninstalled." -ForegroundColor Green
