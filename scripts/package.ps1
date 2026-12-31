# Assemble the plugin folder and the .tpp package from a finished release build.
# Each platform gets its own package holding only what that platform needs.
#
# Windows (default), after `cargo build --release --locked`:
#   dist\AppleMusicTP\              the plugin folder, as installed by Touch Portal
#   dist\AppleMusicTP-Windows.tpp   the same folder zipped, for "Import plug-in"
#
# macOS, with -MacBinary <path to the universal AppleMusicTP-mac, see README>:
#   dist/AppleMusicTP/
#   dist/AppleMusicTP-macOS.tpp
#
# Used by the release workflow too.
param([string]$MacBinary)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$plugin = Join-Path $repo 'plugin'

$dist = Join-Path $repo 'dist'
$folder = Join-Path $dist 'AppleMusicTP'
if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
New-Item -ItemType Directory -Force $folder | Out-Null

# Files every platform needs.
foreach ($name in 'entry.tp', 'config.json', 'overlay.html') {
    Copy-Item (Join-Path $plugin $name) $folder
}

if ($MacBinary) {
    if (-not (Test-Path $MacBinary)) { throw "Missing macOS binary $MacBinary" }
    $name = 'AppleMusicTP-macOS'
    Copy-Item $MacBinary (Join-Path $folder 'AppleMusicTP-mac')
    Copy-Item (Join-Path $plugin 'start-mac.sh') $folder
} else {
    $exe = Join-Path $repo 'target/release/AppleMusicTP.exe'
    if (-not (Test-Path $exe)) { throw "Missing $exe. Run: cargo build --release --locked" }
    $name = 'AppleMusicTP-Windows'
    Copy-Item $exe $folder
    Copy-Item (Join-Path $plugin '*.cmd') $folder
}

$tpp = Join-Path $dist "$name.tpp"
if ($MacBinary -and -not $IsWindows) {
    # zip keeps the executable bits, which Compress-Archive does not.
    chmod +x (Join-Path $folder 'AppleMusicTP-mac') (Join-Path $folder 'start-mac.sh')
    Push-Location $dist
    try {
        zip -r -q -X "$name.tpp" AppleMusicTP
        if ($LASTEXITCODE -ne 0) { throw "zip failed with exit code $LASTEXITCODE" }
    } finally { Pop-Location }
} else {
    # Compress-Archive only writes .zip, so build the zip and rename it.
    $zip = Join-Path $dist "$name.zip"
    Compress-Archive -Path $folder -DestinationPath $zip
    Move-Item $zip $tpp
}

$hash = (Get-FileHash $tpp -Algorithm SHA256).Hash.ToLower()
# LF line ending, so `sha256sum -c` accepts the file on any platform.
Set-Content -Path "$tpp.sha256" -Value "$hash  $name.tpp`n" -NoNewline
Write-Host "Built $tpp"
Write-Host "SHA-256 $hash"
