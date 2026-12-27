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

## Source code

The Rust code and the build instructions are in [`rust`](rust/README.md). The other folders are the original Kotlin app.

## License

Apache-2.0, like the original.
