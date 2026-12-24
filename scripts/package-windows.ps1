# Builds what a release offers for Windows into dist\: an installer and a zip.
# Needs cargo-about and NSIS (makensis on the PATH).
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
Set-Location "$PSScriptRoot\.."
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"').Matches[0].Groups[1].Value
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
# No Visual C++ runtime to install first.
$env:RUSTFLAGS = "-C target-feature=+crt-static"
Remove-Item -Recurse -Force -ErrorAction SilentlyContinue dist
$folder = "dist\velo-$version-windows-x86_64"
New-Item -ItemType Directory $folder | Out-Null
cargo about generate packaging/third-party.hbs -o THIRD-PARTY.html
cargo build --release --locked -p velo
Copy-Item "$target\release\velo.exe", LICENSE, THIRD-PARTY.html $folder
Compress-Archive $folder "$folder.zip"
makensis /V2 "/DVERSION=$version" "/DFILES=$((Resolve-Path $folder).Path)" "/DOUT=$PWD\dist\velo-$version-windows-x86_64-setup.exe" packaging\windows\velo.nsi
Remove-Item -Recurse -Force $folder
Get-ChildItem dist
