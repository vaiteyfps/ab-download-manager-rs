# AB Download Manager — Rust edition

A Rust rewrite of [AB Download Manager](https://github.com/amir1376/ab-download-manager)
(Apache-2.0; see `../LICENSE`). Everything is Rust: the windows are native ([Slint](https://slint.dev),
drawn on the CPU, no web view) and Tauri 2 provides the tray, notifications, single instance,
updater and installer.

## Layout

| Path | What it is |
|---|---|
| `crates/abdm-core` | Download engine: segmented multi-connection HTTP(S), dynamic part splitting, crash-safe resume, speed limits, queues, checksum verification |
| `crates/abdm-integration` | Local HTTP API on `127.0.0.1:15151`, wire-compatible with the official browser extension |
| `app/src-tauri` | Desktop app: tray, notifications, browser registration; `src/ui` + `ui/*.slint` are the windows |
| `app/native-host` | Native-messaging host: lets the extension start the app when it is closed |

## Build and run (Windows)

Needs Rust (stable, MSVC) and the Visual Studio C++ Build Tools. No WebView2 is needed.

```powershell
cd rust
cargo test --workspace          # engine + API tests
cargo run -p abdm-app           # run the desktop app (debug)
cargo install tauri-cli --version "^2" --locked
powershell -ExecutionPolicy Bypass -File build-installer.ps1   # per-user setup .exe in target/release/bundle/nsis
```

Only one program can own port 15151: quit the original AB Download Manager before running
this one, or change the port in Settings → Browser integration (and in the extension).

To try the UI next to the installed app, build a sandboxed copy. It has its own data folder,
registers nothing with Windows or the browsers, opens no port and never updates itself; on
first run it lists a few sample downloads (not started).

```powershell
$env:ABDM_PROTOTYPE = "1"
$env:TAURI_CONFIG = '{"identifier":"dev.abdm-rs.prototype","productName":"ABDM Prototype"}'
cargo build --release -p abdm-app --features tauri/custom-protocol
```

(A debug build run with `ABDM_PREVIEW=1` behaves the same way; give it its own identifier too.)

## Browser extension

The official extension ([ab-download-manager-browser-integration](https://github.com/amir1376/ab-download-manager-browser-integration))
works unchanged while the app is running: click-to-download, link grabbing and the context
menu all go through `POST /add`, `/ping` and `/queues`. Paste the app's API key into the
extension's options if you turn on "Require the API key for every request".

When the app is closed, the extension falls back to native messaging: the browser starts
`abdm-native-host.exe` (registered per user for Chrome, Edge, Brave, Chromium and Firefox as
`com.abdownloadmanager`, only for the official extension IDs), which starts the app in the
notification area and hands it the links over the local API with the API key. Registrations
that belong to another installed program are never overwritten; the uninstaller removes ours.
Before sending the API key or any cookies, the host makes the app prove it knows the key
(keyed hash of a random challenge on `/ping`), so a program squatting on the port while the
app is closed receives nothing.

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
* **Secrets are encrypted at rest** with Windows DPAPI (bound to your Windows account and
  this app): the API key, the proxy password, and download passwords / cookie / auth headers.
* Disk-space guard: a download that would leave less than the configured free space (64 MB by
  default) fails before writing; streams of unknown size are checked while they download.
* Proxy settings are validated (http/https/socks5/socks5h only, no credentials in the URL).
* **HLS streams**: playlists are size-limited and must be real HLS; every segment/key/map URL must
  be http(s) (no `file://` or other schemes); segment and variant counts are bounded; AES keys
  must be exactly 16 bytes; cookies and credentials are only sent to the playlist's own host,
  never to CDNs or other hosts named inside it. DRM (SAMPLE-AES, Widevine/FairPlay key
  formats) and live streams are refused with a clear message.
* **Signed updates**: the original installs whatever its GitHub release offers, with no
  checks. Here a release must carry a `latest.json` signed with the publisher's Ed25519 key
  (compiled into the app; the private key never leaves the publisher's PC and is stored
  DPAPI-encrypted there). The app checks the signature, app id, target and that the version is
  newer (no downgrades), downloads only the named installer, verifies its size and SHA-256
  while downloading and again right before running it. A taken-over GitHub account, CDN or
  network cannot push an update. The optional GitHub token is DPAPI-encrypted and never sent to
  GitHub's download servers.
* **`abdm://` links** can come from any web page, so they always open the confirmation
  dialog (requests to add silently are ignored), cookies/credentials in them are dropped, and
  only the first command-line argument is read (a crafted link cannot add options).
* **Virus scan of finished files** with Microsoft Defender (`MpCmdRun.exe`, found only in
  Defender's own protected folders, never via `PATH`; no window, no admin rights). A file with a
  threat is not marked finished; the download fails with the threat's name, and Defender's own
  policy decides about quarantine. If Defender is not available the download still finishes,
  marked "not scanned" with the reason.
* **Crash-safe**: state files are written atomically (temp file + fsync + rename) and the
  previous version is kept as `.bak`; a damaged file is set aside and the backup used, so the app
  always starts. Received bytes are flushed to disk before the progress that describes them is
  saved (about every 2 seconds), so after a crash or power cut a download resumes from where it
  was instead of restarting, and never trusts bytes that did not reach the disk. Video pieces
  are flushed before they count as done.
* **Video sites**: yt-dlp is installed only after the SHA-256 checksum file of its release
  carries a valid OpenPGP signature from the yt-dlp signing key built into the app (fingerprint
  `AC0C BBE6 848D 6A87 3464 AF4E 57CF 6593 3B5A 7581`), checked by a small verifier on the
  `rsa` crate; FFmpeg is installed only if it matches its published SHA-256. Both are hashed
  again before every use, so a changed program is refused. yt-dlp runs with `--ignore-config`,
  no plugins, no cookies from browsers, only the one video asked for, and inside a Windows job
  object so pausing stops it and every program it started.
* **Archives**: extracted with Windows' own `tar.exe` into a new folder next to the archive
  (never over existing files). The listing is checked first and archives with absolute paths,
  `..` or drive letters are refused; links that come out of an archive are deleted, free space
  is watched while extracting, and extracted files get Mark-of-the-Web and the virus scan.
* **Clipboard**: only the text format is read, at most 4,096 characters, and nothing is added
  without a click on the popup; the popup never takes focus from the app you are typing in.
  What password managers mark as private is not looked at.
* Desktop UI: native windows with no web view, so there is no script engine, no HTML and no
  IPC surface to attack (Tauri has no windows and no capabilities; its CSP denies
  everything). Opening files and folders goes by download id and refuses files the virus
  scan flagged. Single-instance lock.

## Features

Engine, queues, persistence, speed limits, checksums, browser-extension HTTP API and native
messaging, desktop UI (list, filters, categories, queues, details, add/batch-add, settings,
context menu, drag-and-drop links), proxy (Windows settings / none / manual HTTP or SOCKS5),
category sub-folders, system tray with close-to-tray, notifications, start with Windows,
per-user installer.

**Video streams (HLS, `.m3u8`)**: master playlists (pick the quality in the New download dialog,
or "Best available"), MPEG-TS and fragmented MP4 (`#EXT-X-MAP`), byte ranges, AES-128
encryption, separate audio renditions (saved as "name (audio).ext"), multi-connection segment
downloads, pause/resume that keeps finished segments, ETA from average segment size. Links
from the browser extension's stream detection are accepted too.

**Queues**: pausing a download in a running queue takes it out of that run, and the queue goes on
with the next one; starting it, or the queue, again brings it back. "Stop all" stops the queues
too.

**Queue scheduler**: each queue can start and/or stop at a set local time on chosen days
(Edit queue). A stop time earlier than the start time is treated as the next morning, so
"23:00 to 06:30 on Friday" stops on Saturday morning. The app must be running (the tray is fine;
"Start with Windows" keeps it running).

**`abdm://` links** (same format as the original): `abdm://add?data=<JSON>` or
`abdm://add?b64=true&data=<base64 JSON>`, where the JSON is the extension's add request
(`{"items":[{"link":"https://..."}]}` or a bare list of items). Registered per user on start
(Settings → General can turn it off); a registration owned by another installed program is
left alone.

**Auto-update**: checks the GitHub releases of the configured repository (default
`vaiteyfps/ab-download-manager-rs`) a minute after start and every 12 hours, shows a banner and
a notification, and on "Install and restart" pauses downloads, runs the verified installer in
passive mode and restarts. While the repository is private, the app needs a read-only
fine-grained GitHub token (Contents: read, this repository only) in Settings → General.

**When all downloads finish**: the status bar can put the PC to sleep, hibernate or shut it
down after the last download finishes (one-shot: it resets afterwards). A 60-second countdown
opens in the window first; Cancel or Esc stops it, and it is also dropped if a new download
starts meanwhile. Shutdown is the normal kind, so programs with unsaved work can still stop it.
Settings → General can also play a sound when everything has finished. While downloads run the
app keeps Windows from going to sleep on its own (Settings → Downloads).

**Video sites (yt-dlp)**: paste a YouTube, Vimeo, X, Reddit or other video page into New
download and pick a quality (best, 2160p … 360p, audio, or MP3). The first time, "Set up" fetches
yt-dlp and FFmpeg (about 115 MB, verified as described under Security); Settings → Video sites
shows their versions, can keep yt-dlp up to date (at most once a day) and can remove them.

**Download windows (like AB Download Manager)**: clicking a download link in the browser opens
a compact "Add download" window in ABDM's own look and size: the link (with a paste button),
the location (with a folder picker and a list of recent folders), the file name, the file type
and size, a tick or cross for resume support, Refresh, and a settings button for this download
(speed limit, connections, quality for video streams, extract when done). A line under the name
warns if you downloaded it before or the link has a problem. Download starts it; Add puts it in
a queue (or none) without starting; Esc cancels. A started download gets ABDM's progress window
(titled "39%-name"): Info and Settings tabs (name, status, size, downloaded, speed, time left,
resume support; speed limit, completion window, what to do when all downloads finish), the
progress bar in ABDM's colours, and Part Info with each piece and the connections at work.
Pause asks first when a download cannot resume; Close only closes the window. For a video page
the settings button offers its qualities; several links at once open a list to pick from.
Settings → General turns each window off. Cookies the browser sent are only used for the
address they came with: edit the address and they are dropped.

When a download finishes, ABDM's **"Download Completed"** window pops up, also when the progress
window was closed: the file with its type and size, Open (hold it down, or right-click, to
choose the program), Open Folder, a grip to drag the file into another app (Shift moves it
instead of copying), and Close. It also says what the virus scan and extracting did. When a
download fails, ABDM's **"Download Error"** window explains what happened and what to do, with
Copy and Try Again or Restart Download (while the progress window is open, its red "?" opens it).
Both stay on top but never take the keyboard, so a key you are pressing cannot open a file.
Downloads a queue started by itself, more than five windows at once, and anything that ends
during a full-screen game or presentation get a Windows notification instead.

**Restart download** (right-click menu) throws away what was downloaded and starts again, for a
file that changed on the server or arrived damaged.

**Connections**: every connection is a real one of its own (HTTP/1.1, as in the original;
HTTP/2 would put them all on one). If a server allows only a few and refuses the rest, the
download goes on with the ones it does allow.

**Memory**: the windows are native (Slint, software-rendered), so the app needs about 20 MB
with the main window open and about 7 MB in the notification area, where WebView2 used about
200 MB. Every window is created when it opens and freed when it closes; the main window comes
back as you left it (view, filters, search, selection and size).

**Look**: bold and dark-first, with a violet-to-cyan accent. The main window has an icon rail
(All, Active, Done, Queues, Schedule, Settings, More), a slim status strip that grows into a
live panel with the total speed and a graph of the last minute while something downloads,
filter chips (file types, or the queues in the Queues view), and
downloads as cards with thick animated progress bars and Pause/Resume and folder buttons.
Selection, progress, the rail and view changes are animated; nothing animates while idle.
Light and dark themes can follow Windows; "Add download" and the progress window use ABDM's
own colours (and title bar) in both. Keyboard: arrows, Home/End, Enter, Space,
Delete, Ctrl+A/C/N. Screen readers can use every control.

**Copied links**: when you copy a download link or a video page while the app is
in the background, a small popup at the bottom right offers to download it (12 seconds, paused
while the mouse is over it). "Don't offer again" or Settings → General turns it off.

**Speed schedule**: Settings → Downloads can set a different total speed limit for chosen days
and hours (for example 1 MB/s on weekdays 09:00–18:00); the first matching rule wins, and the
status bar shows the limit in force.

**Extract when done**: archives (zip, 7z, rar, tar and friends) can be extracted automatically
when they finish (Settings → Downloads, or per download in New download), optionally deleting
the archive afterwards. "Extracted files" in the details opens the folder.

**Duplicate warning**: New download and batch add warn when a link was downloaded before and say
whether the file is still there; in batch add those links start unticked.

**Search**: the search box matches names, links and folders.

### Publishing an update

```powershell
# once: create the signing key (DPAPI-encrypted in %USERPROFILE%.abdm-rs-release)
cargo run -p abdm-release -- keygen   # put the printed public key in app/src-tauri/src/updater.rs
# each release: bump "version" in app/src-tauri/tauri.conf.json and Cargo.toml, commit, push, then
powershell -ExecutionPolicy Bypass -File build-installer.ps1 -Notes "What changed" -Publish
```

The signing key only decrypts for the Windows account that created it, so it cannot be copied
to another PC as it is. If that account is lost, installed copies can only be updated by
installing a new build by hand.

Not yet ported: translations, Android.
