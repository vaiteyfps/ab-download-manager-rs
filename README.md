# Vaitex Blood

> **Experimental.** The real app is the Rust version on the branch `rust-rewrite`. This one does the same, and is released only
> as a pre-release, next to it.

The app again, in [Blood](https://github.com/anomalyco/blood) 0.0.30, which is early pre-alpha. It has the windows, the
settings, the files, the browser extension and the updates of the Rust version, module by module and with the same tests.

It can be installed next to the Rust version. Each has its own name, data (`%APPDATA%\dev.abdm-blood.app`) and updates. What
the Rust version has registered with Windows and the browsers stays as it is: `abdm://` links and the start from the browser go
on leading to it. The extension reaches the version that was started first, because both use port 15151. You can give one of them
another port in its settings.

Choose **Settings → General → Theme**. Windows, Light and Dark use the Pulse layout. Blood adds a crimson palette.
Classic shows a menu bar, toolbar, categories and a compact table. Click a column heading to sort and click again to reverse it.
Right-click a row for file actions. The Theme menu switches back without restarting.

If animations are off in Windows, nothing moves in the app either. **Settings → General → Animations → Full** turns them on here.

## Two ways to use it

Both packages require the [Microsoft Visual C++ x64 Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe).
For startup dependencies the packaged programs use System32. They no longer ship their own runtime DLL.
If the port is unavailable, pause the extension until Vaitex is ready. Another app could receive links and cookies.

- **Installer** (`…-setup.exe`): for the current user, without administrator rights. It updates itself. It has the switches of
  the Rust version's installer: `/P`, `/S`, `/R`, `/UPDATE`, `/NS` and `/D=<folder>`.
- **Portable** (`…-portable.zip`): unpack it anywhere and start `vaitex-blood.exe`. The file `portable.txt` next to it makes the app
  keep its data in a folder `data` there. It registers nothing by itself and does not update itself. Give it a folder of its
  own, not the one for downloads: Windows loads libraries from the folder of a program, and in the downloads folder somebody
  else's could lie.

Until version 0.12.1, it was called AB Download Manager Blood. The installer takes the place of the old one and keeps its data.

Neither has a code signature of Windows, so SmartScreen warns when a file from the internet is started for the first time.

## Build it yourself

For Windows 10 or 11 (64 bit), in PowerShell.

**1. Install the tools.** The last one is about 7 GB, and Windows asks for permission.

```powershell
winget install Git.Git
winget install LLVM.LLVM
winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

**2. Get Blood 0.0.30,** exactly this version, as the language still changes with each one. Download
[blood-0.0.30-windows-x86_64.zip](https://github.com/anomalyco/blood/releases/download/v0.0.30/blood-0.0.30-windows-x86_64.zip)
(111 MB) and unpack it, for example to `C:\blood-0.0.30`.

**3. Open a new PowerShell window** and tell it where they are. This counts until you close the window:

```powershell
$env:PATH = "C:\blood-0.0.30\bin;C:\Program Files\LLVM\bin;$env:PATH"
blood --version
```

**4. Get the code:**

```powershell
git clone --single-branch -b blood-experimental https://github.com/vaiteyfps/vaitex.git vaitex-blood
cd vaitex-blood\blood
```

**5. Build it.** This takes a minute or two.

```powershell
powershell -ExecutionPolicy Bypass -File build-installer.ps1 -Out C:\vaitex-blood-build
```

`C:\vaitex-blood-build` then has the portable version: unpack the zip file and start `vaitex-blood.exe`.

**An installer, too?** The script also makes `…-setup.exe` if it finds NSIS in `%LOCALAPPDATA%\tauri`. It gets there when you make
the installer of the Rust version once (its README on the branch `rust-rewrite` says how).

**If it does not work:**

- `blood` was not found, or `llvm-rc` failed: do step 3 again, with the folder where you unpacked Blood.
- `vcruntime140.dll was not found`: install the x64 Redistributable linked above.

## For changes to the code

`blood check` looks for mistakes, and `blood test` runs the tests. The app is `abdm.main`, what browsers start is
`abdm.host.main`, and `abdm.trial.main` is a test copy, which touches nothing of the user: it needs a data folder in
`ABDM_BLOOD_DATA_DIR`.

An update is a release
 with a tag `blood-v<version>`, the installer, and a `latest.json` signed with the publisher's key. Its
payload names the app `ab-download-manager-blood`, so neither version ever installs the other.

HTTP and TLS come from Windows (WinHTTP), as do certificates and the protection of saved passwords (DPAPI).

## License

Apache-2.0 (see [LICENSE](LICENSE)), like the original [AB Download Manager](https://github.com/amir1376/ab-download-manager) by
amir1376. The installer's script is based on Tauri's, whose licences are in `blood/installer/tauri`.
