//! Dragging a finished file out of its window into another program, as out of Explorer.

use slint::platform::{PointerEventButton, WindowEvent};
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{LogicalPosition, Window};
use std::path::Path;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_MOVE, OleInitialize, OleUninitialize};
use windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName, SHDoDragDrop};
use windows::core::{HSTRING, Result};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};

/// Let the user drop a file somewhere, while the mouse button is down. It is copied, or moved if
/// Shift is held. Returns when the button is up.
pub(super) fn out(window: &Window, file: &Path) {
    if let Err(e) = drag(window, file) {
        tracing::warn!("{} could not be dragged: {e}", file.display());
    }
    // Windows kept the release of the button for itself. Without it, the window would take the
    // button for still pressed.
    let position = LogicalPosition::new(-1.0, -1.0);
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerExited);
}

fn drag(window: &Window, file: &Path) -> Result<()> {
    let handle = window.window_handle();
    let Ok(RawWindowHandle::Win32(handle)) = handle.window_handle().map(|handle| handle.as_raw()) else { return Ok(()) };
    let _ole = Ole::start()?;
    let data = file_data(file)?;
    // SAFETY: only asks for the state of a key.
    let is_shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
    let allowed = if is_shift_down { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
    // SAFETY: the window belongs to this thread and lives. Without a source of our own the shell
    // uses its usual one.
    unsafe { SHDoDragDrop(Some(HWND(handle.hwnd.get() as *mut _)), &data, None, allowed) }?;
    Ok(())
}

/// What a file is for other programs: the same that they get from Explorer.
fn file_data(file: &Path) -> Result<IDataObject> {
    // The shell does not take a path like `D:/Films`, but the user may have typed the folder so.
    let file = std::path::absolute(file)?;
    // SAFETY: the path lives during the call, and COM is ready on this thread.
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(file.as_path()), None)?;
        item.BindToHandler(None, &BHID_DataObject)
    }
}

/// OLE, which dragging needs, is ready on this thread as long as this lives.
struct Ole;

impl Ole {
    fn start() -> Result<Self> {
        // SAFETY: it is ended again in `drop`, but only if it was started here.
        unsafe { OleInitialize(None) }.map(|()| Self)
    }
}

impl Drop for Ole {
    fn drop(&mut self) {
        // SAFETY: this value only exists if OLE was started.
        unsafe { OleUninitialize() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    /// What other programs ask a dropped object for: the list of files.
    fn files_in(data: &IDataObject) -> Vec<String> {
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        // SAFETY: a list of files comes as such a handle. It is given back when the names are read.
        unsafe {
            let mut medium = data.GetData(&raw const format).unwrap();
            let files = HDROP(medium.u.hGlobal.0);
            let names = (0..DragQueryFileW(files, u32::MAX, None))
                .map(|index| {
                    let mut name = [0; 1024];
                    let length = DragQueryFileW(files, index, Some(&mut name)) as usize;
                    String::from_utf16(&name[..length]).unwrap()
                })
                .collect();
            ReleaseStgMedium(&raw mut medium);
            names
        }
    }

    #[test]
    fn a_dragged_file_arrives_as_that_file() {
        let _ole = Ole::start().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("Ünïcode name (1).txt");
        std::fs::write(&file, b"x").unwrap();
        let files = files_in(&file_data(&file).unwrap());
        assert_eq!(files.len(), 1);
        // The folder may be given in its short form.
        assert_eq!(std::fs::canonicalize(&files[0]).unwrap(), std::fs::canonicalize(&file).unwrap());
        assert!(file_data(&folder.path().join("missing.txt")).is_err());
        let typed = file.to_str().unwrap().replace('\\', "/");
        assert!(file_data(Path::new(&typed)).is_ok(), "{typed}");
    }
}
