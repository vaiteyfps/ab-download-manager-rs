# Runs every check of this project. All of them have to pass before something is committed:
#   powershell -ExecutionPolicy Bypass -File check.ps1
# Needs Rust (MSVC), and cargo-audit for the last one (`cargo install cargo-audit --locked`).
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot
# Everything, with the part for video sites. The lints are in Cargo.toml and clippy.toml.
$everything = @("--locked", "--workspace", "--features", "abdm-core/media")

$checks = [ordered]@{
    "Format"               = { cargo fmt --all --check }
    "Lints"                = { cargo clippy @everything --all-targets "--" -D warnings }
    # The small programs are built on their own, without the part for video sites.
    "Lints, small ones"    = { cargo clippy --locked -p abdm-native-host -p abdm-release --all-targets "--" -D warnings }
    "Tests"                = { cargo test @everything --no-fail-fast }
    "Documentation"        = { $env:RUSTDOCFLAGS = "-D warnings"; cargo doc @everything --no-deps --document-private-items }
    "Known security holes" = { cargo audit }
}
$failed = @()
foreach ($check in $checks.GetEnumerator()) {
    Write-Host "== $($check.Key)" -ForegroundColor Cyan
    & $check.Value
    if ($LASTEXITCODE) { $failed += $check.Key }
}
if ($failed) {
    Write-Host "Failed: $($failed -join ', ')" -ForegroundColor Red
    exit 1
}
Write-Host "Everything is fine." -ForegroundColor Green
