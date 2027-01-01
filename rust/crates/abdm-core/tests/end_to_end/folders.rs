//! Folders for each kind of file, and names that are taken.

use crate::app::{App, wait_until};
use crate::server::{Server, bytes};
use abdm_core::NewDownload;
use serde_json::json;

const FOLDERS: [&str; 6] = ["Compressed", "Documents", "Images", "Music", "Programs", "Video"];

#[tokio::test(flavor = "multi_thread")]
async fn files_are_sorted_by_their_kind() {
    let (app, server) = (App::new(), Server::start(&bytes(10_000)).await);
    let automatic = |link: String| app.add(NewDownload { folder: None, ..app.request(link) }).unwrap();
    let video = app.finished(automatic(server.link("movie.mkv"))).await;
    assert_eq!(video.folder, app.path("Video"));
    assert!(app.path("Video/movie.mkv").exists());
    // The name the server gives it decides, not the one in the link.
    let archive = app.finished(automatic(server.link("get?disposition=attachment%3B%20filename%3Darchive.zip"))).await;
    assert_eq!((archive.folder, archive.name.as_str()), (app.path("Compressed"), "archive.zip"));
    let unknown = app.finished(automatic(server.link("data.xyz"))).await;
    assert_eq!(unknown.folder, app.path(""), "no category knows it");
    // A folder the user chose stays.
    assert_eq!(app.download(server.link("song.mp3")).await.folder, app.path(""));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folders_are_created_once() {
    // As saved by 0.9, which had the folders as an option that was off.
    let app = App::with_settings(&json!({ "category_subfolders": false }));
    app.write("Music/old song.mp3", b"mine");
    assert!(!app.settings().category_subfolders, "opening changes nothing");
    app.upgrade().unwrap();
    assert!(app.settings().category_subfolders);
    assert_eq!(app.names(), FOLDERS);
    assert_eq!(app.read("Music/old song.mp3"), b"mine", "folders that exist are used as they are");

    // Later it is up to the user: folders that were deleted do not come back at every start.
    std::fs::remove_dir(app.path("Images")).unwrap();
    app.set(|settings| settings.category_subfolders = false);
    let app = app.reopen().await;
    app.upgrade().unwrap();
    assert!(!app.settings().category_subfolders && !app.path("Images").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn another_default_folder_gets_the_same_folders() {
    let app = App::new();
    app.upgrade().unwrap();
    std::fs::remove_dir(app.path("Images")).unwrap();
    app.set(|settings| settings.default_folder = settings.default_folder.join("New"));
    wait_until("the folders are there", || FOLDERS.iter().all(|name| app.path("New").join(name).is_dir())).await;
    app.set(|settings| settings.default_connections = 3);
    assert!(!app.path("Images").exists(), "another setting does not touch the folders");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_category_can_have_its_own_folder() {
    let (app, server) = (App::new(), Server::start(&bytes(100)).await);
    app.set_category_folder("Video", &app.path("My films")).unwrap();
    let id = app.add(NewDownload { folder: None, ..app.request(server.link("a.mp4")) }).unwrap();
    assert_eq!(app.finished(id).await.folder, app.path("My films"));
    assert!(app.set_category_folder("Video", "not a full path".as_ref()).is_err());
    // Back in the usual place, it follows the default folder again.
    app.set_category_folder("Video", &app.path("Video")).unwrap();
    app.set(|settings| settings.default_folder = settings.default_folder.join("New"));
    assert_eq!(app.settings().auto_folder_for("b.mp4"), app.path("New").join("Video"));
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_appear_meanwhile_are_not_replaced() {
    let file = bytes(1024 * 1024);
    let (app, server) = (App::new(), Server::start(&file).await);
    let id = app.begin_slowly(server.link("keep.bin"));
    app.receiving(id).await;
    app.write("keep.bin", b"the user's own file");
    assert_eq!(app.finished(id).await.name, "keep (1).bin");
    assert_eq!(app.read("keep.bin"), b"the user's own file");
    assert_eq!(app.read("keep (1).bin"), file);
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_with_the_same_name_do_not_meet() {
    let file = bytes(200_000);
    let (app, server) = (App::new(), Server::start(&file).await);
    // The names are only known once the server has answered, to all of them at the same time.
    let link = |i| server.link(&format!("{i}?disposition=attachment%3B%20filename%3Dsame.bin"));
    let added = app.add_all((0..8).map(|i| app.request(link(i))).collect());
    for id in added {
        app.finished(id.unwrap()).await;
    }
    let mut expected: Vec<_> = (1..8).map(|i| format!("same ({i}).bin")).collect();
    expected.push("same.bin".into());
    assert_eq!(app.names(), expected);
    assert!(expected.iter().all(|name| app.read(name) == file));
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_move_with_their_files() {
    let file = bytes(3 * 1024 * 1024);
    let (app, server) = (App::new(), Server::start(&file).await);
    let other = app.path("Other");
    let finished = app.download(server.link("a.bin")).await.id;
    app.write("Other/a.bin", b"the user's own file");
    app.move_to_folder(finished, &other).await.unwrap();
    let moved = app.get(finished).unwrap();
    assert_eq!((moved.folder, moved.name.as_str()), (other.clone(), "a (1).bin"));
    assert_eq!(app.read("Other/a (1).bin"), file);
    assert_eq!(app.read("Other/a.bin"), b"the user's own file");
    assert!(!app.path("a.bin").exists());
    // There already.
    app.move_to_folder(finished, &other).await.unwrap();
    assert_eq!(app.get(finished).unwrap().name, "a (1).bin");

    // What runs stays. Once it is paused, it moves with what there is of it, and goes on there.
    let half = app.begin_slowly(server.link("b.bin"));
    app.receiving(half).await;
    assert!(app.move_to_folder(half, &other).await.unwrap_err().to_string().contains("while it runs"));
    let before = app.paused(half).await.downloaded;
    assert!(before > 0);
    app.move_to_folder(half, &other).await.unwrap();
    assert!(app.path("Other/b.bin.abdm-part").exists() && !app.path("b.bin.abdm-part").exists());
    assert_eq!(app.get(half).unwrap().downloaded, before, "nothing is lost");
    app.start(half).unwrap();
    app.finished(half).await;
    assert_eq!(app.read("Other/b.bin"), file);

    // One that has not started only gets another folder, and that is saved.
    let new = app.add(NewDownload { start: false, ..app.request(server.link("c.bin")) }).unwrap();
    app.move_to_folder(new, &app.path("Not there yet")).await.unwrap();
    assert!(app.move_to_folder(new, "not a full path".as_ref()).await.is_err());
    let app = app.reopen().await;
    assert_eq!(app.get(new).unwrap().folder, app.path("Not there yet"));
    assert_eq!(app.get(finished).unwrap().folder, other);
}
