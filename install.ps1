# Installs or updates t3-thread-keeper on Windows.
# Usage: powershell -ExecutionPolicy Bypass -File install.ps1 [-Tag v0.2.1] [-BinDir <folder>]
param(
    [string]$Tag = "",
    [string]$BinDir = (Join-Path $env:LOCALAPPDATA "t3-thread-keeper"),
    # For testing the script against a local server.
    [string]$DownloadBase = "https://github.com/HoyeongJeon/t3-thread-keeper/releases"
)
$ErrorActionPreference = "Stop"

$asset = "t3-thread-keeper-x86_64-pc-windows-msvc.exe"
$dest = Join-Path $BinDir "t3-thread-keeper.exe"

# Windows PowerShell 5.1 may not offer TLS 1.2 by itself, and its progress bar
# slows downloads down a lot.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$ProgressPreference = "SilentlyContinue"
if ($Tag) { $url = "$DownloadBase/download/$Tag/$asset" }
else { $url = "$DownloadBase/latest/download/$asset" }

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("t3rc-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile (Join-Path $tmp $asset)

    New-Item -ItemType Directory -Force $BinDir | Out-Null
    $old = $null
    if (Test-Path $dest) {
        # A running exe cannot be overwritten, but it can be renamed. Threads
        # already open keep using the renamed file until they end.
        $old = "$dest.old"
        if (Test-Path $old) {
            try { Remove-Item -Force $old }
            catch { $old = "$dest.old." + (Get-Date -Format "yyyyMMddHHmmss") }
        }
        Rename-Item -Path $dest -NewName (Split-Path $old -Leaf)
    }
    try {
        Move-Item -Path (Join-Path $tmp $asset) -Destination $dest
    }
    catch {
        # Put the previous version back, or every new T3 thread would fail.
        if ($old -and (Test-Path $old) -and -not (Test-Path $dest)) {
            Rename-Item -Path $old -NewName (Split-Path $dest -Leaf)
        }
        throw
    }
}
finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

if ($Tag) { $shown = $Tag } else { $shown = "(latest release)" }
Write-Output "t3-thread-keeper $shown installed at $dest"
Write-Output "Next: in T3 on this machine, set Settings > Providers > Claude > Binary path to:"
Write-Output "  $dest"
