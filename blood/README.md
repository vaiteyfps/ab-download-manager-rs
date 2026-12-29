# AB Download Manager in Blood (experimental)

> **Experimental.** This only downloads one file from the command line. It has no window, no queues and no
> updates. The real app is the Rust version on the branch `rust-rewrite`.

A rewrite of the app in [Blood](https://github.com/anomalyco/blood) 0.0.26, which is early pre-alpha.
The Rust version in `../rust` is the one to use.

- `winhttp.blood`: HTTP and HTTPS through WinHTTP. The encryption is that of Windows; Blood's own is unaudited.
- `fetch.blood`: one file over one connection. It goes on after a crash where it was.

`blood test`, then `blood build -o abdm.exe` and `abdm <address> <file>`. Needs Clang and the Visual
Studio Build Tools.

Measured on 2026-12-28 (Windows 11, RTX 4090): 25 kills in a 128 MB download, and the file was right; 5 MB
of memory while it loads. A nearly empty window of Blood's `ui` package needs 199 MB, because it draws
with Direct3D 12.
