//! Input that is meant to do harm, secrets, damaged files and viruses.

use crate::app::App;
use crate::server::{Server, bytes};
use abdm_core::{FailureKind, NewDownload};
use serde_json::json;
use sha2::Digest;
use std::collections::BTreeMap;

fn headers(headers: &[(&str, &str)]) -> BTreeMap<String, String> {
    headers.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_cannot_choose_another_folder() {
    let (app, server) = (App::new(), Server::start(&bytes(10_000)).await);
    let link = server.link("x?disposition=attachment%3B%20filename%3D%22..%2F..%2Fevil.exe%22");
    let request = NewDownload { folder: Some(app.path("inbox/new")), ..app.request(link) };
    assert_eq!(app.finished(app.add(request).unwrap()).await.name, "evil.exe");
    assert!(app.path("inbox/new/evil.exe").exists());
    assert!(!app.path("evil.exe").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn dangerous_requests_are_refused() {
    let app = App::new();
    for link in ["file:///C:/Windows/win.ini", "javascript:alert(1)", "ftp://x/y", ""] {
        assert!(app.add(app.request(link)).is_err(), "{link}");
    }
    let request = app.request("https://example.com/a");
    let injected = headers(&[("X-A", "1\r\nX-Injected: 2")]);
    assert!(app.add(NewDownload { headers: injected, ..request.clone() }).is_err());
    assert!(app.add(NewDownload { folder: Some("relative".into()), ..request }).is_err());
    assert!(app.list().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn damaged_files_are_not_kept() {
    let file = bytes(200_000);
    let (app, server) = (App::new(), Server::start(&file).await);
    let request = |name, sum: String| NewDownload { checksum: Some(format!("sha256:{sum}")), ..app.request(server.link(name)) };
    let good = app.add(request("good.bin", hex::encode(sha2::Sha256::digest(&file)))).unwrap();
    app.finished(good).await;
    let bad = app.add(request("bad.bin", "0".repeat(64))).unwrap();
    let failure = app.failed(bad).await;
    assert_eq!(failure.kind, FailureKind::Checksum);
    assert!(failure.message.contains("checksum"));
    assert!(!app.path("bad.bin").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn secrets_are_forgotten_after_the_download() {
    let (app, server) = (App::new(), Server::start(&bytes(50_000)).await);
    let request = NewDownload {
        headers: headers(&[("Cookie", "session=abc"), ("Accept-Language", "en")]),
        username: Some("me".into()),
        password: Some("hunter2".into()),
        download_page: Some("https://example.com/page?ref=SECRET456".into()),
        ..app.request(server.link("c.bin?token=SECRET123"))
    };
    let id = app.add(request).unwrap();
    app.finished(id).await;
    let item = app.item(id).unwrap();
    assert_eq!((item.password, item.headers), (None, headers(&[("Accept-Language", "en")])));
    let saved = app.saved_as_finished(id).await;
    assert!(saved["password"].is_null(), "not even encrypted: {}", saved["password"]);
    assert_eq!(saved["headers"], json!({ "Accept-Language": "en" }));
    if cfg!(windows) {
        let mark = std::fs::read_to_string(app.path("c.bin:Zone.Identifier")).unwrap();
        assert!(mark.contains("ZoneId=3") && mark.contains("HostUrl=http://127.0.0.1"), "{mark}");
        assert!(!mark.contains("SECRET"), "{mark}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn secrets_are_encrypted_on_the_disk() {
    let app = App::new();
    app.set(|settings| {
        settings.integration.api_key = "APIKEY-0123456789".into();
        settings.proxy.password = "PROXYPASS".into();
    });
    let request = NewDownload {
        start: false,
        headers: headers(&[("Cookie", "session=SECRETCOOKIE")]),
        password: Some("SECRETPW".into()),
        ..app.request("https://example.invalid/f.bin")
    };
    let id = app.add(request).unwrap();
    if cfg!(windows) {
        for name in ["downloads.json", "settings.json"] {
            let saved = std::fs::read_to_string(app.data(name)).unwrap();
            for secret in ["SECRETCOOKIE", "SECRETPW", "APIKEY-0123456789", "PROXYPASS"] {
                assert!(!saved.contains(secret), "{secret} is in {name}");
            }
        }
    }
    let app = app.reopen().await;
    let (item, settings) = (app.item(id).unwrap(), app.settings());
    assert_eq!(item.password.as_deref(), Some("SECRETPW"));
    assert_eq!(item.headers["Cookie"], "session=SECRETCOOKIE");
    assert_eq!((settings.integration.api_key.as_str(), settings.proxy.password.as_str()), ("APIKEY-0123456789", "PROXYPASS"));
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn the_disk_is_never_filled() {
    let (app, server) = (App::new(), Server::start(&bytes(100_000)).await);
    app.set(|settings| settings.min_free_space = u64::MAX / 4); // more than any disk has
    // Without a size, the space can only be checked while the file arrives.
    for name in ["big.bin", "stream.bin?no_length=true&no_ranges=true"] {
        let failure = app.failed(app.begin(server.link(name))).await;
        assert_eq!(failure.kind, FailureKind::DiskFull, "{name}");
        assert!(failure.message.contains("disk space"), "{name}: {}", failure.message);
    }
}

/// Stands for Microsoft Defender. The name of the file is appended to `command`.
#[cfg(windows)]
pub(crate) fn fake_scanner(command: &str) -> abdm_core::scan::Scanner {
    let program = abdm_core::sys::system_dir().unwrap().join("cmd.exe");
    let args = ["/d", "/c"].into_iter().chain(command.split(' ')).map(Into::into).chain(["&rem".into()]).collect();
    abdm_core::scan::Scanner { program, args }
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn a_virus_scan_decides() {
    use abdm_core::scan::ScanResult;
    let file = bytes(200_000);
    let (app, server) = (App::new(), Server::start(&file).await);

    app.set_virus_scanner(Some(fake_scanner("exit 0")));
    assert_eq!(app.download(server.link("clean.bin")).await.scan, Some(ScanResult::Clean));
    assert_eq!(app.read("clean.bin"), file);

    app.set_virus_scanner(Some(fake_scanner("echo Threat : Test/Fake&exit 2")));
    let id = app.begin(server.link("bad.bin"));
    let failure = app.failed(id).await;
    assert_eq!(app.get(id).unwrap().scan, Some(ScanResult::Threat("Test/Fake".into())));
    assert_eq!(failure.kind, FailureKind::Threat);
    assert!(failure.message.contains("Test/Fake") && failure.message.contains("still in the folder"), "{}", failure.message);

    // Another antivirus may be active, for example.
    app.set_virus_scanner(Some(fake_scanner("exit 5")));
    assert!(matches!(app.download(server.link("unscanned.bin")).await.scan, Some(ScanResult::NotScanned(_))));

    app.set(|settings| settings.scan_downloads = false);
    assert_eq!(app.download(server.link("off.bin")).await.scan, None);
}

/// 0.6 could download torrents. Of these, only the files stay; everything else is not touched.
#[tokio::test(flavor = "multi_thread")]
async fn data_from_a_version_with_torrents() {
    const TORRENT: &str = "0123456789abcdef0123456789abcdef01234567";
    let (app, server) = (App::new(), Server::start(&bytes(1000)).await);
    let kept = app.download(server.link("file.bin")).await.id;
    app.saved_as_finished(kept).await;
    app.write("debian-live.iso", b"downloaded by the torrent");
    let edit = |name: &str, change: &dyn Fn(&mut serde_json::Value)| {
        let mut saved = serde_json::from_slice(&std::fs::read(app.data(name)).unwrap()).unwrap();
        change(&mut saved);
        std::fs::write(app.data(name), saved.to_string()).unwrap();
    };
    app.shutdown().await;
    edit("downloads.json", &|items| {
        let mut torrent = items[0].clone();
        torrent["id"] = json!(99);
        torrent["kind"] = json!("Torrent");
        torrent["link"] = json!(format!("magnet:?xt=urn:btih:{TORRENT}"));
        torrent["torrent"] = json!({ "info_hash": TORRENT, "uploaded": 5 });
        items.as_array_mut().unwrap().push(torrent);
    });
    edit("queues.json", &|queues| queues[0]["items"].as_array_mut().unwrap().push(json!(99)));
    edit("settings.json", &|settings| settings["torrent"] = json!({ "magnet_links": true, "seed_ratio": 1.0 }));
    for folder in ["torrents", "torrent-tmp"] {
        std::fs::create_dir_all(app.data(folder)).unwrap();
    }
    std::fs::write(app.data(&format!("torrents/{TORRENT}.torrent")), b"d4:infodee").unwrap();
    std::fs::write(app.data("torrent-dht.json"), b"{}").unwrap();

    let list = abdm_core::storage::Storage::open(app.data("")).unwrap().load_downloads().unwrap();
    assert_eq!(list.iter().map(|item| item.id).collect::<Vec<_>>(), [kept]);
    let manager = abdm_core::DownloadManager::open(app.data("")).unwrap();
    assert_eq!(manager.list().iter().map(|download| download.id).collect::<Vec<_>>(), [kept]);
    assert!(manager.queues().iter().all(|queue| !queue.items.contains(&99)));
    let left = crate::app::names_in(&app.data(""));
    assert!(!left.iter().any(|name| name.contains("torrent") || name.contains("corrupt")), "{left:?}");
    assert_eq!(app.names(), ["debian-live.iso", "file.bin"]);
}
