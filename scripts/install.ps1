param(
    [switch]$Autostart,
    [int]$Port = 4320
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot

function Resolve-ReleaseDir {
    # Prebuilt GitHub Release .zip layout places binaries right beside scripts/ and plugin/.
    if (Test-Path (Join-Path $repoRoot "agy-cockpit-server.exe")) {
        return $repoRoot
    }
    if ($env:CARGO_TARGET_DIR) {
        return (Join-Path $env:CARGO_TARGET_DIR "release")
    }
    $localRel = Join-Path $repoRoot "target\release"
    if (Test-Path (Join-Path $localRel "agy-cockpit-server.exe")) {
        return $localRel
    }
    Push-Location $repoRoot
    try {
        $metaJson = cargo metadata --format-version 1 --no-deps 2>$null
        if ($LASTEXITCODE -eq 0 -and $metaJson) {
            $meta = $metaJson | ConvertFrom-Json
            if ($meta.target_directory) {
                return (Join-Path $meta.target_directory "release")
            }
        }
    } finally {
        Pop-Location
    }
    return $localRel
}

$releaseDir = Resolve-ReleaseDir
$serverExe = Join-Path $releaseDir "agy-cockpit-server.exe"

if (-not (Test-Path $serverExe)) {
    Write-Host "Building AgyCockpit release binaries (Rust only; cockpit.html is pre-bundled)..."
    Push-Location $repoRoot
    try {
        cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
    $releaseDir = Resolve-ReleaseDir
    $serverExe = Join-Path $releaseDir "agy-cockpit-server.exe"
}

& $serverExe --install --port $Port
if ($LASTEXITCODE -ne 0) {
    throw "agy-cockpit-server --install failed with exit code $LASTEXITCODE"
}

if ($Autostart) {
    & (Join-Path $PSScriptRoot "install_autostart.ps1") -Port $Port
}

Write-Host ""
Write-Host "Next step: Open Antigravity -> Plugins Manager -> enable 'Antigravity Cockpit'."
