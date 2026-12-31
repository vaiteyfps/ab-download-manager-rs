# Builds the Windows installer (for the user, without administrator rights) and the portable version:
#   powershell -ExecutionPolicy Bypass -File build-installer.ps1 -Out <folder>
# Needs: Blood 0.0.26 (`blood` in PATH), LLVM, the Visual Studio Build Tools, and NSIS 3.13 with Tauri's plugin, which
# `cargo tauri build` has put into %LOCALAPPDATA%\tauri. Without NSIS, only the portable version is built.
# -Signer <path of abdm-release.exe> also writes the signed latest.json that a release needs, with the publisher's key. -Notes says
# what is new. The tool is in the Rust version: `cargo build --release --locked -p abdm-release`.
# -Test builds an installer for tests: the test copy of the app, installed under another name, next to the real one. -Version
# gives it another version, to try updates, and -Key another key to sign with.
param([Parameter(Mandatory)][string]$Out, [switch]$Test, [string]$Version = "", [string]$Signer = "", [string]$Notes = "", [string]$Key = "")
$ErrorActionPreference = "Stop"
if (-not (Get-Command blood -ErrorAction SilentlyContinue)) { throw "Blood was not found: put its folder bin into PATH (see the README)" }
$tauri = Join-Path $env:LOCALAPPDATA "tauri"
$makensis = Join-Path $tauri "NSIS-3.13\makensis.exe"
$plugins = Join-Path $tauri "NSIS-plugins\nsis_tauri_utils-0.6.1\Plugins\x86-unicode"
$hasNsis = (Test-Path $makensis) -and (Test-Path $plugins)
if (-not $hasNsis -and ($Test -or $Signer)) { throw "NSIS was not found in $tauri" }
$name = "Vaitex Blood" + $(if ($Test) { " Test" })
$entry = if ($Test) { "abdm.trial.main" } else { "abdm.main" }
if (-not $Version) { $Version = [regex]::Match((Get-Content (Join-Path $PSScriptRoot "identity.blood") -Raw), 'VERSION: str = "([^"]+)"').Groups[1].Value }
if ($Version -notmatch '^\d+\.\d+\.\d+([-+].+)?$') { throw "no version" }
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$work = Join-Path $Out "work"
if (Test-Path $work) { Remove-Item -Recurse -Force $work }
New-Item -ItemType Directory $work | Out-Null

# 1. The programs
$app = Join-Path $work "vaitex-blood.exe"; $hostApp = Join-Path $work "abdm-blood-host.exe"; $runtime = Join-Path $work "vcruntime140.dll"
Push-Location $PSScriptRoot
try {
    blood build $entry -o $app.Replace("\", "/") --release; if ($LASTEXITCODE) { throw "the app was not built" }
    blood build abdm.host.main -o $hostApp.Replace("\", "/") --release; if ($LASTEXITCODE) { throw "the host was not built" }
} finally { Pop-Location }
& (Join-Path $PSScriptRoot "installer\add-resources.ps1") -Program $app -Version $Version -Name $name -Work $work
# The library of Visual C++ that Blood's programs need, which not every PC has. Microsoft lets apps bring it along.
$redist = Get-ChildItem (Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\2022\*\VC\Redist\MSVC\*\x64\Microsoft.VC143.CRT\vcruntime140.dll") | Sort-Object { [version]$_.VersionInfo.ProductVersion } | Select-Object -Last 1
if (-not $redist) { throw "vcruntime140.dll was not found: install the Visual Studio Build Tools" }
$signature = Get-AuthenticodeSignature $redist.FullName
if ($signature.Status -ne "Valid" -or $signature.SignerCertificate.Subject -notmatch "O=Microsoft Corporation") { throw "vcruntime140.dll is not signed by Microsoft" }
Copy-Item $redist.FullName $runtime

# 2. The installer
$file = $name.Replace(" ", "-") + "_${Version}_x64"
$setup = Join-Path $Out "$file-setup.exe"
$size = [int](($app, $hostApp, $runtime | ForEach-Object { (Get-Item $_).Length } | Measure-Object -Sum).Sum / 1024)
$defines = @("VERSION=$Version", "VERSIONWITHBUILD=$($Version -replace '[-+].*$', '').0", "MAINBINARYSRCPATH=$app", "HOSTSRCPATH=$hostApp", "RUNTIMESRCPATH=$runtime", "OUTFILE=$setup", "ESTIMATEDSIZE=$size", "PLUGINS=$plugins")
if ($Test) { $defines += "PRODUCTNAME=$name", "OLDPRODUCTNAME=AB Download Manager Blood Test", "MANUFACTURER=abdm-blood-test", "BUNDLEID=dev.abdm-blood.test" }
if ($hasNsis) {
    & $makensis /V2 /WX /INPUTCHARSET UTF8 ($defines | ForEach-Object { "/D$_" }) (Join-Path $PSScriptRoot "installer\installer.nsi")
    if ($LASTEXITCODE) { throw "the installer was not built" }
} else { "NSIS was not found, so there is only the portable version." }
if ($Signer) {
    if ($Test -and -not $Key) { throw "a test is never signed with the key of the publisher: give -Key" }
    $manifest = Join-Path $Out "latest.json"
    $arguments = @("sign", "--app", "blood", "--installer", $setup, "--version", $Version, "--out", $manifest)
    if ($Notes) { $arguments += "--notes", $Notes }
    if ($Key) { $arguments += "--key", $Key }
    & $Signer @arguments
    if ($LASTEXITCODE) { throw "signing failed" }
}

# 3. The portable version
$portable = Join-Path $work "Vaitex Blood"
New-Item -ItemType Directory $portable | Out-Null
Copy-Item $app, $hostApp, $runtime, (Join-Path $PSScriptRoot "installer\portable.txt") $portable
$zip = Join-Path $Out "$file-portable.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive $portable $zip
Get-Item $(if ($hasNsis) { $setup }; $zip) | Select-Object Name, Length, @{ n = "SHA256"; e = { (Get-FileHash $_.FullName).Hash.ToLower() } } | Format-List
