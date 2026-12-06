# Builds Plex Media Server Service 2.0: the service, the tray app, the .msi and Setup.exe.
#
# Run from a "Developer PowerShell for VS 2026" (or any PowerShell with Rust and WiX v3 installed):
#     powershell -ExecutionPolicy Bypass -File .\build.ps1
#
# Results go in .\dist\

$ErrorActionPreference = 'Stop'
Set-Location -Path $PSScriptRoot

# The version comes from Cargo.toml ([workspace.package] version).
$version = (Select-String -Path (Join-Path $PSScriptRoot 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$root = $PSScriptRoot
$release = Join-Path $root 'target\release'
$dist = Join-Path $root 'dist'

function Step($text) { Write-Host ""; Write-Host "==> $text" -ForegroundColor Yellow }

# ---------------------------------------------------------------- tools
Step 'Checking tools'
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw 'Rust (cargo) was not found. Install it from https://rustup.rs and open a new window.'
}
& rustup target add x86_64-pc-windows-msvc | Out-Null

$wixBin = $null
if ($env:WIX -and (Test-Path (Join-Path $env:WIX 'bin\candle.exe'))) {
    $wixBin = Join-Path $env:WIX 'bin'
} else {
    $found = Get-ChildItem -Path "${env:ProgramFiles(x86)}\WiX Toolset v3*\bin\candle.exe", "$env:ProgramFiles\WiX Toolset v3*\bin\candle.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1
    if ($found) { $wixBin = $found.DirectoryName }
}
if (-not $wixBin) {
    throw 'WiX Toolset v3 was not found (candle.exe). It is the same WiX used to build 1.x.'
}
Write-Host "WiX: $wixBin"

# ---------------------------------------------------------------- service and tray
Step 'Building the service and the tray app'
& cargo build --release -p plex_service -p plex_service_tray
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed (see above).' }

# ---------------------------------------------------------------- msi
Step 'Building the .msi'
$wixObj = Join-Path $root 'target\wix'
New-Item -ItemType Directory -Force -Path $wixObj | Out-Null
$msi = Join-Path $release "PlexMediaServerService-$version.msi"
# Remove the last build's .msi first. If it can't be removed, something has it open
# (a Setup or msiexec still running, or an Explorer preview).
if (Test-Path $msi) {
    try {
        Set-ItemProperty -Path $msi -Name IsReadOnly -Value $false -ErrorAction SilentlyContinue
        Remove-Item $msi -Force -ErrorAction Stop
    } catch {
        throw "The old $msi is in use. Close any Setup or installer that's still open (check Task Manager for Setup.exe and msiexec.exe), then run build.ps1 again."
    }
}
$exts = @('-ext', 'WixUtilExtension', '-ext', 'WixUIExtension', '-ext', (Join-Path $root 'installer\WixCommonUiExtension.dll'))

& (Join-Path $wixBin 'candle.exe') -nologo -arch x64 `
    "-dBinDir=$release\" "-dAssetsDir=$root\assets\" "-dRootDir=$root\" "-dVersion=$version" `
    @exts -out "$wixObj\" (Join-Path $root 'installer\Product.wxs')
if ($LASTEXITCODE -ne 0) { throw 'candle failed (see above).' }

& (Join-Path $wixBin 'light.exe') -nologo -sval -cultures:en-us @exts `
    -out $msi (Join-Path $wixObj 'Product.wixobj')
if ($LASTEXITCODE -ne 0) { throw 'light failed (see above).' }

# ---------------------------------------------------------------- Setup.exe (contains the msi)
Step 'Building Setup.exe'
$env:PMS_MSI_PATH = $msi
& cargo build --release -p plex_service_setup
if ($LASTEXITCODE -ne 0) { throw 'cargo build of Setup failed (see above).' }

# ---------------------------------------------------------------- dist
Step 'Copying to dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
Copy-Item (Join-Path $release 'Setup.exe') (Join-Path $dist "PlexMediaServerService-$version-Setup.exe") -Force
Copy-Item $msi (Join-Path $dist "PlexMediaServerService-$version.msi") -Force

Write-Host ""
Write-Host "Done:" -ForegroundColor Green
Get-ChildItem $dist | ForEach-Object { Write-Host "  $($_.FullName)" }
