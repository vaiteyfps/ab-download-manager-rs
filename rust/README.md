# AB Download Manager — Rust edition

A Rust rewrite of [AB Download Manager](https://github.com/amir1376/ab-download-manager)
(Apache-2.0; see `../LICENSE`). Engine and API are pure Rust; the desktop UI uses Tauri 2.

## Layout

| Path | What it is |
|---|---|
| `crates/abdm-core` | Download engine: segmented multi-connection HTTP(S), dynamic part splitting, crash-safe resume, speed limits, queues, checksum verification |
| `crates/abdm-integration` | Local HTTP API on `127.0.0.1:15151`, wire-compatible with the official browser extension |
| `app/src-tauri` | Desktop app (Rust side, Tauri commands) |
| `app/ui` | Desktop UI (plain HTML/CSS/JS, no build step) |

## Build and run (Windows)

Needs Rust (stable, MSVC) and the Visual Studio C++ Build Tools. WebView2 ships with Windows 11.

```powershell
cd rust
cargo test --workspace          # engine + API tests
cargo run -p abdm-app           # run the desktop app (debug)
cargo install tauri-cli --version "^2" --locked
cd app/src-tauri; cargo tauri build   # installers in target/release/bundle (NSIS + MSI)
```

Only one program can own port 15151: quit the original AB Download Manager before running
this one, or change the port in Settings → Browser integration (and in the extension).

## Browser extension

The official extension ([ab-download-manager-browser-integration](https://github.com/amir1376/ab-download-manager-browser-integration))
works unchanged while the app is running: click-to-download, link grabbing and the context
menu all go through `POST /add`, `/ping` and `/queues`. Paste the app's API key into the
extension's options if you turn on "Require the API key for every request".

## Security

Compared to the original:

* **Web pages cannot use the local API.** Requests whose `Origin` is a web page (or `null`)
  are refused, as are page navigations/form posts; no CORS headers are ever sent. The
  original accepts `/add` from any page when the API key is not enforced (the default).
* Requests browsers mark as coming from a page (`Sec-Fetch-Site`) are refused even without `Origin`.
* **DNS-rebinding protection**: the `Host` header must be loopback.
* API key compared in constant time; 256-bit random key generated on first launch;
  always required for `/start-headless-download`.
* 1 MiB request limit, bounded item/link/header counts, request-id de-duplication.
* Only `http`/`https` links. Header names/values validated (no CR/LF injection); the engine
  controls `Range`, `Host`, `Accept-Encoding`, etc.
* File names from servers, links and extensions are sanitized to a single safe path
  component (no `..`, separators, drive prefixes, Windows device names, control or bidi
  characters), so a download can never be written outside its folder. API folders must be absolute.
* Finished files get the Windows "Mark of the Web" (`Zone.Identifier`, ZoneId=3, URLs without
  credentials/query) so SmartScreen and Office Protected View check them, like browser downloads.
* Every connection sends `If-Range` and checks the total size, so a file that changes on the server
  mid-download is detected instead of stitched together from two versions.
* Redirects from https to http are refused.
* Cookies, auth headers and passwords are removed from saved state once a download finishes.
* `desktop.ini`, `autorun.inf` and similar Explorer-read names are renamed.
* Downloads go to `name.abdm-part` and are only moved into place after the size (and,
  if given, the SHA-256/SHA-512 checksum) is verified. Existing files are never overwritten (no-clobber move; temp files are created fresh).
* TLS via rustls (TLS 1.2+), at most 10 redirects; credentials and cookies are dropped on
  cross-host redirects.
* State files are written atomically (temp file + fsync + rename).
* Desktop UI: strict CSP (no inline script/style), no `innerHTML` with data, frozen
  prototypes, minimal Tauri capabilities; opening files/folders goes through commands that
  take a download id, never a path from the web view. Single-instance lock.

## Status (milestone 1)

Done: engine, queues, persistence, speed limits, checksums, browser-extension HTTP API,
desktop UI (list, filters, queues, details, add/batch-add, settings, context menu, drag-and-drop links).

Not yet ported: native-messaging host (lets the extension launch the app when it is closed)
and `abdm://` deep links, HLS/stream downloads, categories, scheduler times, proxy settings,
system tray, auto-update, translations, Android.
