# Builds the Windows installer (per-user NSIS setup, no admin rights needed):
#   powershell -ExecutionPolicy Bypass -File build-installer.ps1
# Needs: Rust (MSVC) and the Tauri CLI (`cargo install tauri-cli --version "^2" --locked`).
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root "target" }

# The browser host ships next to the app; Tauri expects it named with the target triple.
cargo build --release -p abdm-native-host
if ($LASTEXITCODE) { throw "native host build failed" }
$triple = ((rustc -vV) | Select-String "^host: (.+)$").Matches[0].Groups[1].Value
$bin = Join-Path $root "app\src-tauri\binaries"
New-Item -ItemType Directory -Force $bin | Out-Null
Copy-Item (Join-Path $target "release\abdm-native-host.exe") (Join-Path $bin "abdm-native-host-$triple.exe") -Force

Push-Location (Join-Path $root "app\src-tauri")
try {
    cargo tauri build --config tauri.bundle.conf.json
    if ($LASTEXITCODE) { throw "installer build failed" }
} finally { Pop-Location }
Get-ChildItem (Join-Path $target "release\bundle\nsis\*.exe") | Select-Object FullName, Length
