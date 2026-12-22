# Builds the Windows installer (per-user NSIS setup, no admin rights needed):
#   powershell -ExecutionPolicy Bypass -File build-installer.ps1 [-Notes "what changed"] [-Publish]
# Needs: Rust (MSVC) and the Tauri CLI (`cargo install tauri-cli --version "^2" --locked`).
#
# If the update signing key exists (create it once with `cargo run -p abdm-release -- keygen`),
# the installer is also signed into latest.json for the auto-updater. -Publish then creates
# the GitHub release v<version> with both files (needs the GitHub CLI, `gh`).
param([string]$Notes = "", [switch]$Publish)
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root "target" }
$version = ((Get-Content (Join-Path $root "app\src-tauri\tauri.conf.json") -Raw | ConvertFrom-Json).version)

# The browser host ships next to the app; Tauri expects it named with the target triple.
# --locked: exactly the library versions in Cargo.lock.
cargo build --release --locked -p abdm-native-host -p abdm-release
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

$installer = Get-ChildItem (Join-Path $target "release\bundle\nsis\*_${version}_*-setup.exe") | Where-Object { $_.Name -like "* *" } | Select-Object -First 1
if (-not $installer) { throw "installer for $version not found" }
$installer | Select-Object FullName, Length

$key = Join-Path $env:USERPROFILE ".abdm-rs-release\update-signing.key"
if (Test-Path $key) {
    $manifest = Join-Path $installer.DirectoryName "latest.json"
    # GitHub turns spaces in asset names into dots; sign and publish a name without spaces.
    $release = Join-Path $installer.DirectoryName ($installer.Name -replace " ", "-")
    Copy-Item $installer.FullName $release -Force
    $signArgs = @("sign", "--installer", $release, "--version", $version, "--out", $manifest)
    if ($Notes) { $signArgs += @("--notes", $Notes) }
    & (Join-Path $target "release\abdm-release.exe") @signArgs
    if ($LASTEXITCODE) { throw "signing failed" }
    if ($Publish) {
        $notesText = if ($Notes) { $Notes } else { "AB Download Manager RS $version" }
        # Tag the commit that was built (push it first), not the default branch.
        $commit = (git -C $root rev-parse HEAD).Trim()
        gh release create "v$version" $release $manifest --target $commit --title "AB Download Manager RS $version" --notes $notesText
        if ($LASTEXITCODE) { throw "publishing the release failed" }
    }
} elseif ($Publish) {
    throw "no signing key at ${key}: create it with 'cargo run -p abdm-release -- keygen'"
}
