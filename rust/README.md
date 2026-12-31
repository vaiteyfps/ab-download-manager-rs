# Vaitex, for developers

A Rust rewrite of [AB Download Manager](https://github.com/amir1376/ab-download-manager)
(Apache-2.0; see `../LICENSE`). Everything is Rust: the windows are native ([Slint](https://slint.dev),
drawn on the CPU, no web view) and Tauri 2 provides the tray, notifications, single instance,
updater and installer.

## Layout

| Path | What it is |
|---|---|
| `crates/abdm-core` | Download engine: segmented multi-connection HTTP(S), dynamic part splitting, crash-safe resume, speed limits, queues, checksum verification |
| `crates/abdm-integration` | Local HTTP API on this PC (`127.0.0.1` and `[::1]`, port 15151), wire-compatible with the official browser extension |
| `app/src-tauri` | The desktop app: `src/ui` and `ui/*.slint` are the windows, the rest of `src` is what runs without one (tray, clipboard, browser API, updates, registry) |
| `app/native-host` | Native-messaging host: lets the extension start the app when it is closed |
| `tools/abdm-release` | Signs an installer for the updater |

## Build and run (Windows)

Needs Rust (1.100 or newer, MSVC) and the Visual Studio C++ Build Tools. No WebView2 is needed. The
[README of the project](../README.md#build-it-yourself) says step by step how to get them.

```powershell
cd rust
powershell -ExecutionPolicy Bypass -File check.ps1            # every check: format, lints, tests, docs, known holes
cargo run -p abdm-app                                         # run the desktop app (debug; add --release for the fast one)
cargo install tauri-cli --version "^2" --locked
powershell -ExecutionPolicy Bypass -File build-installer.ps1   # per-user setup .exe in target/release/bundle/nsis
```

Only one program can own port 15151: quit the original AB Download Manager before running
this one, or change the port in Settings → Browser (and in the extension). If another
program has the port when the app starts, the app says so, and takes it once it is free.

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

How to install it and set it up is in the [README of the project](../README.md#browser-extension), and
Settings → Browser has the links.

The official extension ([ab-download-manager-browser-integration](https://github.com/amir1376/ab-download-manager-browser-integration))
works unchanged while the app is running: click-to-download, link grabbing and the context
menu all go through `POST /add`, `/ping` and `/queues`. Paste the app's API key into the
extension's options if you turn on "Ask for the API key every time".

When the app is closed, the extension falls back to native messaging: the browser starts
`abdm-native-host.exe` (registered per user for Chrome, Edge, Brave, Chromium and Firefox as
`com.abdownloadmanager`, only for the official extension IDs), which starts the app in the
notification area and hands it the links over the local API with the API key. Registrations
that belong to another installed program are never overwritten; the uninstaller removes ours.
Before sending the API key or any cookies, the host makes the app prove it knows the key
(keyed hash of a random challenge on `/ping`), so a program squatting on the port while the
app is closed receives nothing from it. The extension itself, however, tries the port first and
sends the click with its cookies to whoever is there. If Vaitex reports that the port is
unavailable, pause the browser extension until Settings → Browser shows it is ready.
Starting Vaitex with Windows reduces the time the port is free. It cannot guarantee
that the extension reaches Vaitex.

## Security

Compared to the original:

* **Web pages cannot use the local API.** Requests whose `Origin` is a web page (or `null`)
  are refused, as are page navigations/form posts; no CORS headers are ever sent. The
  original accepts `/add` from any page when the API key is not enforced (the default).
* Requests browsers mark as coming from a page (`Sec-Fetch-Site`) are refused even without `Origin`.
* **DNS-rebinding protection**: the `Host` header must be loopback.
* **Nothing is added without asking**, unless the request has the API key or comes from the official
  extension in Chrome and its relatives, which has a switch for that. For every other extension or
  program, the "Add download" window opens. (Firefox gives the extension another origin in every
  profile, so adding silently needs the key in its options there.) `/start-headless-download`
  always needs the key.
* API key compared in constant time; 256-bit random key generated on first launch.
* The app takes its port on both addresses of the PC. Browsers look for "localhost" on `[::1]`
  first, and whoever listens there gets the cookies. If another program has the port there,
  Settings → Browser says so.
* 4 MiB and 10 seconds for each request, at most 16 at once, bounded item/link/header counts,
  request-id de-duplication.
* Only `http`/`https` links. Header names/values validated (no CR/LF injection); the engine
  controls `Range`, `Host`, `Accept-Encoding`, etc.
* File names from servers, links and extensions are sanitized to a single safe path
  component (no `..`, separators, drive prefixes, Windows device names, nor bidi, control,
  line-breaking or invisible characters), so a download can never be written outside its folder,
  and such characters cannot make a program look like a document. API folders must be absolute.
* Finished files get the Windows "Mark of the Web" (`Zone.Identifier`, ZoneId=3, URLs without
  credentials/query) so SmartScreen and Office Protected View check them, like browser downloads.
* Every connection sends `If-Range` and checks the total size, so a file that changes on the server
  mid-download is detected instead of stitched together from two versions. When a paused download
  goes on, its size, version mark and date are compared, too.
* Redirects from https to http are refused.
* Cookies, auth headers and passwords are removed from saved state once a download finishes. A user
  name and password in a link (`https://me:secret@host/`) are taken out of it and treated alike.
* Error texts, which are also saved and sent as notifications, do not contain the address.
* `desktop.ini`, `autorun.inf` and similar Explorer-read names are renamed. Files that Explorer looks into as soon
  as it shows their folder (`.lnk`, `.url`, `.scf`, `.library-ms`, …) get `.download` at the end, also those in an
  extracted archive: they could send the user's Windows login hash to a server without being opened.
* Another server only learns which site a link was on, never the full address of the page.
* The Windows libraries that the programs need at their start only come from the folder of Windows, not from a file next
  to the program (`/DEPENDENTLOADFLAG`).
* Downloads go to `name.abdm-part` and are only moved into place after the size (and,
  if given, the SHA-256/SHA-512 checksum) is verified. Existing files are never overwritten (no-clobber move; temp files are created fresh).
* TLS via rustls (TLS 1.2+), at most 10 redirects; credentials, cookies, API keys and tokens are
  dropped on cross-host redirects, and the next host is not told the address that led there.
* **Secrets are encrypted at rest** with Windows DPAPI (bound to your Windows account and
  this app): the API key, the proxy password, and download passwords / cookie / auth headers.
* Disk-space guard: a download that would leave less than the configured free space (64 MB by
  default) fails before writing, and the space is watched while it downloads. Unfinished files are
  sparse, so that Windows does not write large ones twice; the space is only reserved if Settings
  say so.
* Proxy settings are validated (http/https/socks5/socks5h only, no credentials in the URL).
* **HLS streams**: playlists are size-limited and must be real HLS; every segment/key/map URL must
  be http(s) (no `file://` or other schemes); segment and variant counts, the length of all URLs
  together and the size of a segment (64 MiB) are bounded; AES keys must be exactly 16 bytes;
  cookies and credentials are only sent to the playlist's own host, never to CDNs or other hosts
  named inside it. DRM (SAMPLE-AES, Widevine/FairPlay key formats) and live streams are refused
  with a clear message.
* **Signed updates**: the original installs whatever its GitHub release offers, with no
  checks. Here a release must carry a `latest.json` signed with the publisher's Ed25519 key
  (compiled into the app; the private key never leaves the publisher's PC and is stored
  DPAPI-encrypted there). The app checks the signature, app id, target and that the version is
  newer (no downgrades), downloads only the named installer, verifies its size and SHA-256
  while downloading and again right before running it, when no other program can change it any
  more. A taken-over GitHub account, CDN or network cannot push an update. The optional GitHub
  token is DPAPI-encrypted and never sent to GitHub's download servers.
* **`abdm://` links** can come from any web page, so they always open the confirmation
  dialog (requests to add silently are ignored, and so is Enter for the first half second),
  cookies/credentials in them are dropped, and only the first command-line argument is read (a
  crafted link cannot add options).
* **Virus scan of finished files** with Microsoft Defender (`MpCmdRun.exe`, found only in
  Defender's own protected folders, never via `PATH`; no window, no admin rights). A file with a
  threat is not marked finished; the download fails with the threat's name, and Defender's own
  policy decides about quarantine. If Defender is not available the download still finishes,
  marked "not scanned" with the reason; that a scan did not work is never mistaken for a threat, or
  the other way round.
* A link that has expired often leads to a web page. Such a page is not saved under the name of a
  film or an archive; the download fails and says why.
* **Crash-safe**: state files are written atomically (temp file + fsync + rename) and the
  previous version is kept as `.bak`; a damaged file is set aside and the backup used, so the app
  always starts. Received bytes are flushed to disk before the progress that describes them is
  saved (about every 2 seconds), so after a crash or power cut a download resumes from where it
  was instead of restarting, and never trusts bytes that did not reach the disk. Video pieces
  are flushed before they count as done. A finished file is flushed, and that it has arrived is
  saved, before it gets its final name: a crash in the middle of the last steps (name, virus scan,
  extracting) never leads to a second download or a second copy. If the windows
  themselves fail, the app saves everything and starts again.
* **Video sites**: yt-dlp is installed only after the SHA-256 checksum file of its release
  carries a valid OpenPGP signature from the yt-dlp signing key built into the app (fingerprint
  `AC0C BBE6 848D 6A87 3464 AF4E 57CF 6593 3B5A 7581`), checked by a small verifier on the
  `rsa` crate; FFmpeg is installed only if it matches its published SHA-256. Both are hashed
  again before every use, so a changed program is refused. yt-dlp runs in the folder of these
  tools (never in a download folder, where a program could wait for it), with `--ignore-config`,
  no plugins, no cookies from browsers, only the one video asked for, and inside a Windows job
  object so pausing stops it and every program it started. The address of a proxy, which can hold
  a password, is not on its command line, where other programs could read it.
* **Archives**: extracted with Windows' own `tar.exe` into a new folder next to the archive
  (never over existing files). The listing is checked first and archives with absolute paths,
  `..` or drive letters are refused; links, and names that Windows cannot handle, are left out
  (the rest is extracted, and the user is told what is missing), free space is watched while
  extracting, and extracted files get Mark-of-the-Web and the virus scan.
* **Clipboard**: only the text format is read, at most 4,096 characters, and nothing is added
  without a click on the popup; the popup never takes focus from the app you are typing in.
  What password managers mark as private is not looked at.
* Desktop UI: native windows with no web view, so there is no script engine, no HTML and no
  IPC surface to attack (Tauri has no windows and no capabilities; its CSP denies
  everything). Opening files and folders goes by download id, refuses files the virus
  scan flagged, and never lets Windows guess a program. Single-instance lock, and a lock on the
  data for a copy that runs as administrator, which others cannot find.

## Features

**Downloads**: several connections per file, with parts that are split again so that all of them
stay busy; pause and go on, also after a crash or a power cut; speed limits for each download and
for all together; checksums; a virus scan; archives that are extracted when they are finished.
Links come from the browser extension, the clipboard, `abdm://` links or by hand, one or many.

**After a restart**: what was running or waiting in a running queue goes on by itself when the app starts
again, whether it was closed, updated or crashed. What you paused stays paused, and a queue outside of
its hours does not start. Settings → General turns this off.

**Links that expire**: "Get a new address" (in the menu of a download, its details, and the window about
a failure) opens the website. Click the download there again, and the unfinished one goes on with the new
link. A copied link works, too. Before that, the app compares samples of what is there already with the
new address, so two different files are never mixed.

**Folders for each kind of file**: downloads go into folders like `Downloads\Compressed`,
`Documents`, `Music`, `Video`, `Programs` and `Images`, by their file type, as in IDM and the
original app. The folders are created if they are not there yet. Settings → Folders turns this
off, changes the categories and their file types, and lets a category use any other folder. The
"Add download" window can remember the folder you choose for the category of a file.

**The main window** has a rail (All, Active, Done, Queues, Schedule, Settings, More) and a strip
that grows while something downloads: it shows the speed of all downloads together, how long
they still take, and a graph of the last minute. Chips choose a file type or a queue, and the
search looks at names, addresses and folders. The list goes by day: under "Now" is a card for each
download that goes on or was left unfinished today, and finished ones lie together under "Today",
"Yesterday" and so on. A light moves along with each running download, and one that finishes shows it
before it goes to its place. Finished pictures and videos show a preview. Windows makes it, in a
process of its own, so a harmful file does not get into the app. The details of a download (address, folder, parts, connections, speed limit, queue, virus
scan, why it failed and what to do about it) open beside the list. Several downloads can be
selected and started, paused, moved to a queue or deleted together.

Everything moves smoothly, and nothing moves while nothing happens. If "Animation effects" are off
in the settings of Windows, they are off here too. Light and dark can follow Windows. All of it
works with the keyboard (arrows, Home, End, Page up and down, Enter, Alt+Enter for the details,
Space, Delete, Ctrl+A, C, F, N) and with screen readers.

**Settings** count at once; there is nothing to save. What cannot be used, like a port that does
not exist, is said right beside it and changes nothing.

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
Cookies the browser sent are only used for the address they came with: edit the address and they
are dropped.

When a download finishes, ABDM's **"Download Completed"** window pops up, also when the progress
window was closed: the file with its type and size, Open (hold it down, or right-click, to
choose the program), Open Folder, a grip to drag the file into another app (Shift moves it
instead of copying), and Close. It also says what the virus scan and extracting did. When a
download fails, ABDM's **"Download Error"** window explains what happened and what to do, with
Copy and Try Again or Restart Download (while the progress window is open, its red "?" opens it).
Both stay on top but never take the keyboard, so a key you are pressing cannot open a file.
Downloads a queue started by itself, more than five windows at once, and anything that ends
during a full-screen game or presentation get a Windows notification instead. Settings → General
turns each of these windows off.

**Video streams (HLS, `.m3u8`)**: master playlists (pick the quality when you add them), MPEG-TS
and fragmented MP4 (`#EXT-X-MAP`), byte ranges, AES-128 encryption, separate audio (saved as
"name (audio).ext"), several pieces at a time, and pausing without losing finished pieces. Links
from the browser extension's stream detection are accepted too.

**Video sites (yt-dlp)**: paste a YouTube, Vimeo, X, Reddit or other video page into "Add download"
and pick a quality (best, 2160p to 360p, audio, or MP3). The first time, "Set up" fetches yt-dlp
and FFmpeg (about 120 MB, verified as described under Security); Settings → Video sites shows their
versions, can keep yt-dlp up to date (at most once a day) and can remove them.

**Queues and their schedule**: a queue runs a few downloads at a time. Pausing a download in a
running queue takes it out of that run, and the queue goes on with the next one; starting it, or
the queue, again brings it back. Several links that are downloaded from the list to pick from take
turns in the queue that is chosen there, while the others in it go on waiting. "Pause all" stops
the queues too. On the Schedule page, each queue can start and stop at a set time on chosen days.
A stop time earlier than the start is the next morning, so "23:00 to 06:30 on Friday" stops on
Saturday morning. The app has to run for this; the notification area is enough.

**Speed limit**: one for all downloads together, and rules with another limit for chosen days and
hours (for example 1 MB/s on weekdays from 09:00 to 18:00). The first rule that applies counts.

**When all downloads finish** (More menu, or a progress window), the PC can sleep, hibernate or
shut down, once: the choice is gone afterwards. A countdown of a minute shows first and can be
stopped, and it is dropped if a new download starts meanwhile. Shutting down is the normal kind,
so programs with unsaved work can still stop it. While downloads run, the app keeps Windows from
going to sleep on its own.

**Copied links**: when you copy a link to a file or a video page in another program, a small
window at the bottom right offers to download it, for 12 seconds and without taking the keyboard.
"Don't offer again" or Settings → General turns it off.

**`abdm://` links** (same format as the original): `abdm://add?data=<JSON>` or
`abdm://add?b64=true&data=<base64 JSON>`, where the JSON is the extension's add request
(`{"items":[{"link":"https://..."}]}` or a bare list of items). They are registered for the user
when the app starts (Settings → General can turn it off); a registration of another installed
program is left alone.

**Updates**: the app looks at the GitHub releases of the configured repository (default
`vaiteyfps/vaitex`) a minute after its start and every 12 hours, and shows a
banner and a notification. "Install and restart" pauses the downloads, runs the verified
installer and starts the new version. While the repository is private, the app needs a read-only
fine-grained GitHub token (Contents: read, this repository only) in Settings → Updates and about.

**Connections**: every connection is a real one of its own (HTTP/1.1, as in the original;
HTTP/2 would put them all on one). If a server allows only a few and refuses the rest, the
download goes on with the ones it does allow. At the end, a free connection takes over from one that
is too slow. While nothing answers at all, because the internet is gone or the router restarts, it is
tried again every half minute for an hour. Starting a queue, also by its schedule, takes in again
what had failed for such a passing reason.

**Memory**: the windows are native (Slint, drawn on the CPU). Every window is created when it
opens and freed when it closes; the main window comes back as you left it. A release build needs
about 23 MB of private memory with the main window open (Windows 11, a 4K screen at 150 %), and almost no
processor time while nothing happens. In the notification area, with nothing to download, it gives its memory
back to Windows five seconds later, and then less than 1 MB stays in use.

### Publishing an update

```powershell
# once: create the signing key (DPAPI-encrypted in %USERPROFILE%\.abdm-rs-release)
cargo run -p abdm-release -- keygen   # put the printed public key in app/src-tauri/src/updater.rs
# each release: bump "version" in app/src-tauri/tauri.conf.json and Cargo.toml, commit, push, then
powershell -ExecutionPolicy Bypass -File build-installer.ps1 -Notes "What changed" -Publish
```

The signing key only decrypts for the Windows account that created it: a copy of the file is of no use on
another PC, or after Windows was installed anew. So make a backup that opens with a password right after
`keygen`, and keep it somewhere else:

```powershell
cargo run -p abdm-release -- backup --out signing-key-backup.txt     # asks for a password
cargo run -p abdm-release -- restore --from signing-key-backup.txt   # on another PC, or later
```

Without the key, installed copies can only be updated by installing a new build by hand. (That happened
after 0.11.0: versions up to it do not accept the updates that came later.)

Not yet ported: translations, Android.
