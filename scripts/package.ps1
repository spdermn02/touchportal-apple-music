# Assemble the plugin folder and the .tpp package from a finished release build.
#   dist\AppleMusicTP\      the plugin folder, as installed by Touch Portal
#   dist\AppleMusicTP.tpp   the same folder zipped, for Touch Portal's "Import plug-in"
# Run `cargo build --release --locked` first. Used by the release workflow too.
#
# -MacBinary <path> adds a macOS build (made on a Mac, see README) to the same
# package as AppleMusicTP-mac. Without it the package is Windows-only.
param([string]$MacBinary)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $repo 'target\release\AppleMusicTP.exe'
if (-not (Test-Path $exe)) { throw "Missing $exe. Run: cargo build --release --locked" }

$dist = Join-Path $repo 'dist'
$folder = Join-Path $dist 'AppleMusicTP'
if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
New-Item -ItemType Directory -Force $folder | Out-Null
Copy-Item $exe $folder
Copy-Item (Join-Path $repo 'plugin\*') $folder
if ($MacBinary) {
    if (-not (Test-Path $MacBinary)) { throw "Missing macOS binary $MacBinary" }
    Copy-Item $MacBinary (Join-Path $folder 'AppleMusicTP-mac')
} else {
    Remove-Item (Join-Path $folder 'start-mac.sh')
    Write-Host 'No -MacBinary given: building a Windows-only package.'
}

# Compress-Archive only writes .zip, so build the zip and rename it.
$zip = Join-Path $dist 'AppleMusicTP.zip'
Compress-Archive -Path $folder -DestinationPath $zip
$tpp = Join-Path $dist 'AppleMusicTP.tpp'
Move-Item $zip $tpp

$hash = (Get-FileHash $tpp -Algorithm SHA256).Hash.ToLower()
Set-Content -Path "$tpp.sha256" -Value "$hash  AppleMusicTP.tpp"
Write-Host "Built $tpp"
Write-Host "SHA-256 $hash"
