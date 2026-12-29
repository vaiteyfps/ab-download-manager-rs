# AB Download Manager RS

A fast, secure download manager for Windows, rewritten in Rust. Based on [AB Download Manager](https://github.com/amir1376/ab-download-manager) by amir1376.

![The main window: running downloads on top, finished ones by day](assets/new-list-by-day.png)

## Features

- **Fast downloads** over several connections, with speed limits
- **Nothing is lost:** downloads continue where they stopped, even after a crash or power cut
- **Browser extension:** works with the official AB Download Manager extension
- **Queues with a schedule**, and folders for each kind of file
- **Video streams (HLS) and video sites**, through yt-dlp
- **Security:** virus scan, checksums, and updates that only install if they're signed
- **Light on memory:** native windows, no web view

## Install

Download the newest `x64-setup.exe` from [Releases](https://github.com/vaiteyfps/ab-download-manager-rs/releases/latest). After that, the app updates itself from Settings → Updates and about.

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

## Source code

The Rust code and the build instructions are in [`rust`](rust/README.md). The other folders are the original Kotlin app.

## License

Apache-2.0, like the original.
