param(
    [switch]$Uninstall,
    [int]$Port = 0
)

$ErrorActionPreference = "Stop"
$startupDir = [Environment]::GetFolderPath("Startup")
$programsDir = [Environment]::GetFolderPath("Programs")
$lnkPath = Join-Path $startupDir "AgyCockpit.lnk"
$startMenuLnk = Join-Path $programsDir "AgyCockpit.lnk"
$agyDir = Join-Path $env:USERPROFILE ".agy-cockpit"
$binPath = Join-Path $agyDir "bin\agy-cockpit-server.exe"
$stagedIco = Join-Path $agyDir "favicon.ico"
$portCfg = Join-Path $agyDir "port.cfg"

if ($Uninstall) {
    foreach ($p in @($lnkPath, $startMenuLnk)) {
        if (Test-Path $p) { Remove-Item -Force $p }
    }
    Write-Host "Removed AgyCockpit Windows logon auto-start & Start Menu shortcut"
    exit 0
}

if (-not (Test-Path $binPath)) {
    throw "Shadow binary not found at $binPath - run scripts\install.ps1 or agy-cockpit-server.exe --install first."
}

New-Item -ItemType Directory -Force -Path $agyDir | Out-Null

# Resolve configured port: explicit -Port flag, else persisted ~/.agy-cockpit/port.cfg, else default 4320.
$effectivePort = $Port
if ($effectivePort -le 0 -and (Test-Path $portCfg)) {
    $rawP = (Get-Content -Raw -Path $portCfg -ErrorAction SilentlyContinue).Trim()
    if ($rawP -match '^\d+$') { $effectivePort = [int]$rawP }
}
$daemonArgs = if ($effectivePort -gt 0 -and $effectivePort -ne 4320) {
    "--daemon --port $effectivePort"
} else {
    "--daemon"
}

# Stage favicon.ico relative to this script when running from a repo checkout.
$repoIco = Join-Path $PSScriptRoot "..\assets\favicon.ico"
if (Test-Path $repoIco) {
    Copy-Item -Force -Path $repoIco -Destination $stagedIco
}

# Launch agy-cockpit-server.exe directly with --daemon (CREATE_NO_WINDOW + DETACHED_PROCESS),
# avoiding deprecated VBScript/wscript.exe completely.
$wsh = New-Object -ComObject WScript.Shell
foreach ($dst in @($lnkPath, $startMenuLnk)) {
    $sc = $wsh.CreateShortcut($dst)
    $sc.TargetPath = $binPath
    $sc.Arguments = $daemonArgs
    $sc.WorkingDirectory = $agyDir
    $sc.WindowStyle = 7
    $sc.Description = "AgyCockpit Daemon (MCP + Desktop HUD)"
    if (Test-Path $stagedIco) {
        $sc.IconLocation = $stagedIco
    }
    $sc.Save()
}

Write-Host "Installed AgyCockpit logon auto-start & Start Menu tile (VBScript-free):"
Write-Host "  Startup    : $lnkPath"
Write-Host "  Start Menu : $startMenuLnk"
Write-Host "  Binary     : $binPath $daemonArgs"
