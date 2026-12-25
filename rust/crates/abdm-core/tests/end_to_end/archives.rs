//! Extracting archives, with the `tar.exe` that comes with Windows.

#![cfg(windows)]

use crate::app::App;
use crate::server::listen;
use abdm_core::DownloadSnapshot;
use abdm_core::extract::ExtractResult;
use axum::Router;
use axum::routing::get;

/// One zip file on a web server.
async fn download_zip(app: &App, name: &str, content: Vec<u8>) -> DownloadSnapshot {
    let base = listen(Router::new().route(&format!("/{name}"), get(async || content))).await;
    app.download(format!("{base}/{name}")).await
}

/// An uncompressed zip file, written by hand so that it can hold names which programs refuse.
fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let u16 = |n: usize| (n as u16).to_le_bytes();
    let u32 = |n: usize| (n as u32).to_le_bytes();
    let (mut files, mut directory) = (Vec::new(), Vec::new());
    for (name, content) in entries {
        let offset = files.len();
        // Flags (the names are UTF-8), method (none), time, date, checksum, both sizes, and the
        // name's length.
        let mut common = [u16(0x0800), u16(0), u16(0), u16(0x21)].concat();
        common.extend(crc32(content).to_le_bytes());
        common.extend([u32(content.len()), u32(content.len())].concat());
        common.extend(u16(name.len()));
        files.extend([b"PK\x03\x04".as_slice(), &u16(20), &common, &u16(0), name.as_bytes(), content].concat());
        directory.extend([b"PK\x01\x02".as_slice(), &u16(20), &u16(20), &common, &[0; 12], &u32(offset), name.as_bytes()].concat());
    }
    let count = u16(entries.len());
    let end = [b"PK\x05\x06\0\0\0\0".as_slice(), &count, &count, &u32(directory.len()), &u32(files.len()), &u16(0)].concat();
    [files, directory, end].concat()
}

fn crc32(data: &[u8]) -> u32 {
    let shift = |crc: u32, _| if crc & 1 == 1 { crc >> 1 ^ 0xEDB8_8320 } else { crc >> 1 };
    !data.iter().fold(u32::MAX, |crc, byte| (0..8).fold(crc ^ u32::from(*byte), shift))
}

#[tokio::test(flavor = "multi_thread")]
async fn archives_get_a_folder_of_their_own() {
    let app = App::new();
    app.write("pack/readme.txt", b"mine");
    let download = download_zip(&app, "pack.zip", zip(&[("readme.txt", b"hello"), ("sub/data.bin", b"12345")])).await;
    assert_eq!(download.extracted, Some(ExtractResult::Extracted(app.path("pack (2)"))));
    assert_eq!(app.read("pack (2)/readme.txt"), b"hello");
    assert_eq!(app.read("pack (2)/sub/data.bin"), b"12345");
    assert_eq!(app.read("pack/readme.txt"), b"mine", "what was there stays");
    assert_eq!(app.names(), ["pack", "pack (2)", "pack.zip"], "the archive stays, no temporary folder does");

    // An archive with one folder in it does not need another one around that.
    app.set(|settings| settings.extract.delete_archive = true);
    let download = download_zip(&app, "single.zip", zip(&[("Tool/", b""), ("Tool/run.txt", b"x")])).await;
    assert_eq!(download.extracted, Some(ExtractResult::Extracted(app.path("Tool"))));
    assert_eq!(app.names(), ["Tool", "pack", "pack (2)", "pack.zip"], "the archive is deleted, as set");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_extracted_is_told_and_the_archive_stays() {
    let app = App::new();
    app.set(|settings| settings.extract.delete_archive = true);
    let files: [(&str, &[u8]); 4] = [("readme.txt", b"hello"), ("Film：1.txt", b"1"), ("notes.", b"2"), ("زیرنویس.srt", b"3")];
    let extracted = download_zip(&app, "film.zip", zip(&files)).await.extracted;
    let Some(ExtractResult::Failed(why)) = extracted else { panic!("{extracted:?}") };
    let rest = format!("Everything else is in {}", app.path("film").display());
    assert!(why.starts_with("notes. (") && why.ends_with(&rest), "{why}");
    assert_eq!((app.read("film/readme.txt"), app.read("film/Film：1.txt")), (b"hello".to_vec(), b"1".to_vec()));
    // `tar.exe` can only read such a name where Windows is set to UTF-8 or to that language.
    assert_ne!(app.path("film/زیرنویس.srt").exists(), why.contains("1 file with letters in its name"), "{why}");
    assert_eq!(app.names(), ["film", "film.zip"], "the archive still has what is missing");
}

#[tokio::test(flavor = "multi_thread")]
async fn archives_cannot_write_outside_their_folder() {
    let app = App::new();
    let evil = [
        ("up.zip", zip(&[("ok.txt", b"fine"), ("../escaped.txt", b"bad")]), "unsafe path"),
        ("drive.zip", zip(&[("C:/Windows/evil.txt", b"bad")]), "unsafe path"),
        ("broken.zip", b"PK\x03\x04 this is not really a zip".to_vec(), ""),
    ];
    for (name, content, reason) in evil {
        // The download itself is fine.
        match download_zip(&app, name, content).await.extracted {
            Some(ExtractResult::Failed(why)) => assert!(why.contains(reason), "{name}: {why}"),
            other => panic!("{name}: {other:?}"),
        }
    }
    assert_eq!(app.names(), ["broken.zip", "drive.zip", "up.zip"], "nothing was extracted");
}
