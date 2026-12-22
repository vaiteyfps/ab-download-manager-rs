//! Test copies of the app, which run next to the real one without touching it.

use abdm_core::{DownloadManager, NewDownload, Result, Settings};
use std::sync::Arc;

/// Something to look at in a new test copy. None of these are started.
const SAMPLES: [&str; 6] = [
    "https://www.7-zip.org/a/7z2409-x64.exe",
    "https://www.w3.org/WAI/ER/tests/xhtml/testfiles/resources/pdf/dummy.pdf",
    "https://nbg1-speed.hetzner.com/100MB.bin",
    "https://nbg1-speed.hetzner.com/1GB.bin",
    "https://download.blender.org/release/Blender4.2/blender-4.2.3-windows-x64.msi",
    "https://download.blender.org/demo/movies/ToS/tears_of_steel_720p.mov",
];

/// Whether this is a test copy. It registers nothing with Windows or the browsers, opens no
/// port, never updates itself and does not turn the PC off.
///
/// A copy is one if it was built with `ABDM_PROTOTYPE` set (and with an app identifier of its
/// own, so that it has its own data); official builds never are. A debug build becomes one when
/// `ABDM_PREVIEW` is set at its start.
pub(crate) fn is_test_copy() -> bool {
    option_env!("ABDM_PROTOTYPE").is_some() || (cfg!(debug_assertions) && std::env::var_os("ABDM_PREVIEW").is_some())
}

/// Keep a test copy away from the files of the user, and give it samples at its first start.
pub(crate) fn prepare(manager: &Arc<DownloadManager>) -> Result<()> {
    let mut settings = manager.settings();
    if settings.default_folder == Settings::default().default_folder {
        // Its files do not belong among those of the user.
        settings.default_folder = manager.data_dir().join("Downloads");
        // The real app offers copied links already.
        settings.app.clipboard_watch = false;
        manager.update_settings(settings)?;
    }
    manager.upgrade()?;
    if !manager.list().is_empty() {
        return Ok(());
    }
    let samples = SAMPLES.map(|link| NewDownload { link: link.into(), ..NewDownload::default() });
    manager.add_all(samples.into()).into_iter().try_for_each(|added| added.map(drop))
}
