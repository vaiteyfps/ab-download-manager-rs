//! Opening files that were downloaded. The paths always come from the engine, never from a
//! window.

use crate::app::app;
use crate::incoming::is_web_link;
use abdm_core::extract::ExtractResult;
use abdm_core::scan::ScanResult;
use abdm_core::{DownloadId, DownloadItem, DownloadStatus};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use tauri_plugin_opener::OpenerExt;
use url::Url;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::UI::Shell::{OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO, SHOpenWithDialog};

/// Why a file cannot be opened, for the user.
#[derive(Debug, thiserror::Error)]
pub(crate) enum OpenError {
    #[error("The download is no longer in the list.")]
    Unknown,
    #[error("The download is not finished yet.")]
    Unfinished,
    #[error("Microsoft Defender found a threat in this file.")]
    Threat,
    #[error("The file is no longer in its folder. It was moved, renamed or deleted.")]
    Gone,
    #[error("The extracted files are no longer there.")]
    ExtractedGone,
    #[error("The folder is no longer there. It was moved, renamed or deleted.")]
    FolderGone,
    #[error("Windows could not open it: {0}")]
    Windows(#[from] tauri_plugin_opener::Error),
}

fn item(id: DownloadId) -> Result<DownloadItem, OpenError> {
    app().manager.item(id).ok_or(OpenError::Unknown)
}

/// The path of a finished file that may be opened.
pub(crate) fn finished(id: DownloadId) -> Result<PathBuf, OpenError> {
    let item = item(id)?;
    let path = item.final_path();
    match item.status {
        _ if matches!(item.scan, Some(ScanResult::Threat(_))) => Err(OpenError::Threat),
        DownloadStatus::Completed if path.exists() => Ok(path),
        DownloadStatus::Completed => Err(OpenError::Gone),
        _ => Err(OpenError::Unfinished),
    }
}

/// Open a finished file with its usual program.
pub(crate) fn open(id: DownloadId) -> Result<(), OpenError> {
    let file = finished(id)?;
    if has_usual_program(&file) {
        return open_path(&file);
    }
    choose_program(&file);
    Ok(())
}

/// Whether a program can belong to a file. Without an extension, none does, and Windows makes a
/// guess: asked for `setup`, it could start a `setup.cmd` beside it.
fn has_usual_program(file: &Path) -> bool {
    file.extension().is_some()
}

/// Let the user choose the program for a finished file. Returns when that is done.
pub(crate) fn open_with(id: DownloadId) -> Result<(), OpenError> {
    choose_program(&finished(id)?);
    Ok(())
}

fn choose_program(file: &Path) {
    let file: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let info = OPENASINFO { pcszFile: file.as_ptr(), pcszClass: ptr::null(), oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC };
    // SAFETY: COM is set up for this thread, and ended again if that was done here. `info` and
    // the 0-terminated path live until the call returns.
    unsafe {
        let com = CoInitializeEx(ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        SHOpenWithDialog(ptr::null_mut(), &raw const info);
        if com >= 0 {
            CoUninitialize();
        }
    }
}

/// Show a download in its folder: the file, what there is of it so far, or just the folder.
pub(crate) fn show_in_folder(id: DownloadId) -> Result<(), OpenError> {
    let item = item(id)?;
    match [item.final_path(), item.temp_path()].iter().find(|path| path.exists()) {
        Some(path) => reveal(path),
        None => open_folder(&item.folder),
    }
}

/// Only a folder that is there: asked for a folder `Video` that is gone, Windows starts a
/// `Video.cmd` beside it.
fn open_folder(folder: &Path) -> Result<(), OpenError> {
    if folder.is_dir() { open_path(folder) } else { Err(OpenError::FolderGone) }
}

/// Show what an archive was extracted to.
pub(crate) fn show_extracted(id: DownloadId) -> Result<(), OpenError> {
    match item(id)?.extracted {
        Some(ExtractResult::Extracted(path)) if path.exists() => reveal(&path),
        _ => Err(OpenError::ExtractedGone),
    }
}

/// Open a finished file. If the app itself has deleted an archive after it was extracted, show what
/// came out of it instead.
pub(crate) fn open_or_show(id: DownloadId) -> Result<(), OpenError> {
    match open(id) {
        Err(OpenError::Gone) => show_extracted(id).map_err(|_| OpenError::Gone),
        result => result,
    }
}

fn open_path(path: &Path) -> Result<(), OpenError> {
    Ok(app().handle.opener().open_path(path.to_string_lossy(), None::<&str>)?)
}

/// Open a website in the user's browser. Only a web address: Windows would start programs, too.
pub(crate) fn open_website(link: &str) -> Result<(), OpenError> {
    let address = web_address(link).ok_or(OpenError::Gone)?;
    Ok(app().handle.opener().open_url(address, None::<&str>)?)
}

/// A link as Windows gets it. Quotation marks and spaces are encoded in it, or the browser could take
/// them for more options.
fn web_address(link: &str) -> Option<String> {
    let address = Url::parse(link.trim()).ok().filter(|_| is_web_link(link))?;
    // The standard leaves these in some parts of an address.
    Some(address.as_str().replace('"', "%22").replace(' ', "%20"))
}

fn reveal(path: &Path) -> Result<(), OpenError> {
    Ok(app().handle.opener().reveal_item_in_dir(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_cannot_give_options_to_the_browser() {
        let harmful = web_address(" https://a.b/x\" --evil \"y?q=\" z\"#\" f ");
        assert_eq!(harmful.as_deref(), Some("https://a.b/x%22%20--evil%20%22y?q=%22%20z%22#%22%20f"));
        assert_eq!(web_address("https://a.b/?a=1&b=%20c#d").as_deref(), Some("https://a.b/?a=1&b=%20c#d"));
        assert_eq!(web_address("file:///C:/x"), None);
    }

    #[test]
    fn windows_does_not_have_to_guess_a_program() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Video.cmd"), "exit").unwrap();
        for no_folder in ["Video", "Video.cmd"] {
            assert!(matches!(open_folder(&dir.path().join(no_folder)), Err(OpenError::FolderGone)), "{no_folder}");
        }
        assert!(has_usual_program(Path::new(r"C:\Downloads\report.pdf")));
        assert!(!has_usual_program(Path::new(r"C:\Downloads.old\setup")));
    }
}
