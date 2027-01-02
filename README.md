# Vaitex

A fast, secure download manager for Windows, rewritten in Rust. Based on [AB Download Manager](https://github.com/amir1376/ab-download-manager) by amir1376.

![The main window: running downloads on top, finished ones by day](assets/new-list-by-day.png)

Choose **Settings → General → Theme**. Windows, Light and Dark use the Pulse layout. Blood adds a crimson palette.
Classic shows a menu bar, toolbar, categories and a compact table. Click a column heading to sort and click again to reverse it.
Right-click a row for file actions. The Theme menu switches back without restarting.

If animations are off in Windows, nothing moves in the app either. **Settings → General → Animations → Full** turns them on here.

## Features

- **Fast downloads** over several connections, with speed limits
- **Nothing is lost:** downloads continue where they stopped, even after a crash or power cut
- **Browser extension:** works with the official AB Download Manager extension
- **Queues with a schedule**, and folders for each kind of file
- **Video streams (HLS) and video sites**, through yt-dlp
- **Security:** virus scan, checksums, and updates that only install if they're signed
- **Light on memory:** native windows, no web view

## Install

Download the newest `x64-setup.exe` from [Releases](https://github.com/vaiteyfps/vaitex/releases/latest). After that, the app updates itself from Settings → Updates and about.

Until version 0.12.1, this app was called AB Download Manager RS. The new version takes the place of the old one and keeps your settings and downloads.

## Browser extension

The free extension of the original AB Download Manager sends downloads from your browser to this app. You need both.

| Browser | Get it |
|---|---|
| Chrome, Edge, Brave and other Chromium browsers | [Chrome Web Store](https://chromewebstore.google.com/detail/bbobopahenonfdgjgaleledndnnfhooj) |
| Firefox | [Firefox Add-ons](https://addons.mozilla.org/firefox/addon/ab-download-manager/) |

**Set it up:**

1. Install this app and start it once.
2. Open the link for your browser above, and add the extension. Edge asks first whether you allow extensions from other stores.
3. Keep the app running. You can close its window: it stays in the notification area.
4. Click any download. The "Add download" window of the app opens instead of the browser's own download.

**If nothing happens:**

- Look at Settings → Browser in the app. It says there whether it is ready for the extension.
- The port must be the same in the app and in the options of the extension. It is 15151 unless you change it.
- The original AB Download Manager uses the same port, so only one of the two can run.

**To add downloads without a window in Firefox**, copy the API key from Settings → Browser into the options of the extension. In Chrome and Edge, that works without a key.

## Build it yourself

For Windows 10 or 11 (64 bit). Do these steps once, in PowerShell:

**1. Install the tools.** The last one is about 7 GB, and Windows asks for permission.

```powershell
winget install Git.Git
winget install Rustlang.Rustup
winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

Then close PowerShell and open it again, so that it finds them.

**2. Get the code.**

```powershell
git clone https://github.com/vaiteyfps/vaitex.git
cd vaitex\rust
rustup default stable
```

An **experimental** second version of the app, written in Blood, is on the branch [`blood-experimental`](../../tree/blood-experimental). This one is the real app.

**3. Build the app and start it.** The first time takes several minutes, later ones less.

```powershell
cargo run --release --locked -p abdm-app
```

**4. Or make an installer,** as in the releases. It also lets the browser start the app when it is closed.

```powershell
cargo install tauri-cli --version "^2" --locked
powershell -ExecutionPolicy Bypass -File build-installer.ps1
```

The file `…-setup.exe` is then in `target\release\bundle\nsis`. Windows warns when you start it ("More info", "Run anyway"), because it has no paid code signature.

**If it does not work:**

- `link.exe not found`: the Visual Studio Build Tools are missing, or "Desktop development with C++" was not chosen in them.
- `cargo` or `git` is not recognized: open a new PowerShell window.
- `requires rustc 1.100`: run `rustup update`.
- The app says that the port is in use: close the original AB Download Manager, or another copy of this app.

To get a newer version later: `git pull`, then step 3 or 4 again.

More about the code, the tests and the security is in [`rust/README.md`](rust/README.md).

## License

Apache-2.0, like the original.
