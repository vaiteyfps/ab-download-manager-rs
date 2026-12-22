//! Dragging a finished file out of the "Download Completed" window into another app, the
//! way Explorer does it.

use std::path::Path;

/// Let the user drop `path` somewhere; returns when the mouse button is up again. Copies
/// the file, or moves it when Shift is down (as AB Download Manager does).
pub fn out(window: &slint::Window, path: &Path) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    let hwnd = window.with_winit_window(|w| match w.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    });
    if let Some(hwnd) = hwnd.filter(|h| *h != 0) {
        if !imp::drag(hwnd, path) {
            tracing::warn!("could not start dragging the file");
        }
    }
    // Windows kept the button's release for the drag: tell the window, or it would think
    // the button is still down.
    let position = slint::LogicalPosition::new(-1.0, -1.0);
    let button = slint::platform::PointerEventButton::Left;
    window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    window.dispatch_event(slint::platform::WindowEvent::PointerExited);
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use windows_sys::core::{GUID, HRESULT};
    use windows_sys::Win32::System::Ole::{OleInitialize, OleUninitialize, DROPEFFECT_COPY, DROPEFFECT_MOVE};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
    use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHBindToParent, SHDoDragDrop};

    const IID_IDATAOBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);
    const IID_ISHELLFOLDER: GUID = GUID::from_u128(0x000214e6_0000_0000_c000_000000000046);

    /// OLE is on for this thread while this lives.
    pub struct Ole(());

    impl Ole {
        pub fn new() -> Option<Self> {
            // SAFETY: balanced by OleUninitialize in Drop when it succeeded.
            (unsafe { OleInitialize(null()) } >= 0).then_some(Self(()))
        }
    }

    impl Drop for Ole {
        fn drop(&mut self) {
            // SAFETY: see `new`.
            unsafe { OleUninitialize() }
        }
    }

    /// The start of every COM object's function table.
    #[repr(C)]
    struct UnknownVtbl {
        query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    /// `IShellFolder::GetUIObjectOf`.
    type GetUiObjectOf = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        u32,
        *const *const ITEMIDLIST,
        *const GUID,
        *mut u32,
        *mut *mut c_void,
    ) -> HRESULT;
    /// Its place in the function table: after IUnknown's three and seven of its own.
    const GET_UI_OBJECT_OF: usize = 10;

    /// A COM object we own one reference of.
    pub struct Com(pub *mut c_void);

    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: a live COM object: its first field points to its function table, which
            // starts with IUnknown's three functions.
            unsafe {
                let vtbl = *(self.0 as *mut *const UnknownVtbl);
                ((*vtbl).release)(self.0);
            }
        }
    }

    /// The `IDataObject` that stands for a file: the one Explorer itself uses, so every app
    /// that takes files from Explorer takes this one.
    pub fn file_data(path: &Path) -> Option<Com> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` ends with 0. `child` points into `item`, which is freed after its
        // last use. The folder's table is that of IShellFolder, which was asked for.
        // Objects are only used when the call that made them reports success.
        unsafe {
            let item = ILCreateFromPathW(wide.as_ptr());
            if item.is_null() {
                return None;
            }
            let (mut folder, mut child) = (null_mut(), null_mut());
            let mut object = null_mut();
            let mut hr = SHBindToParent(item, &IID_ISHELLFOLDER, &mut folder, &mut child);
            if hr >= 0 && !folder.is_null() {
                let folder = Com(folder);
                let vtbl = *(folder.0 as *mut *const *const c_void);
                let get: GetUiObjectOf = std::mem::transmute(*vtbl.add(GET_UI_OBJECT_OF));
                let children = [child.cast_const()];
                hr = get(folder.0, null_mut(), 1, children.as_ptr(), &IID_IDATAOBJECT, null_mut(), &mut object);
            }
            ILFree(item);
            (hr >= 0 && !object.is_null()).then_some(Com(object))
        }
    }

    pub fn drag(hwnd: isize, path: &Path) -> bool {
        let Some(_ole) = Ole::new() else { return false };
        let Some(data) = file_data(path) else { return false };
        // SAFETY: `hwnd` is a live window of this thread and `data` a live object; without a
        // drop source of our own the shell uses its standard one. Blocks until the drop.
        unsafe {
            let shift = GetKeyState(i32::from(VK_SHIFT)) < 0;
            let allowed = if shift { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
            let mut done = 0;
            SHDoDragDrop(hwnd as _, data.0, null_mut(), allowed, &mut done) >= 0
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL};
        use windows_sys::Win32::System::Ole::{ReleaseStgMedium, CF_HDROP};
        use windows_sys::Win32::UI::Shell::DragQueryFileW;

        /// What other apps ask a dropped object for: the list of files.
        #[test]
        fn a_dragged_file_arrives_as_that_file() {
            let _ole = Ole::new().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("Ünïcode name (1).txt");
            std::fs::write(&path, b"x").unwrap();
            let data = file_data(&path).unwrap();
            let format =
                FORMATETC { cfFormat: CF_HDROP, ptd: null_mut(), dwAspect: DVASPECT_CONTENT, lindex: -1, tymed: TYMED_HGLOBAL as u32 };
            type GetData = unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT;
            // SAFETY: GetData is the fourth function of IDataObject; the medium it fills is
            // released below.
            let got = unsafe {
                let vtbl = *(data.0 as *mut *const *const c_void);
                let get_data: GetData = std::mem::transmute(*vtbl.add(3));
                let mut medium: STGMEDIUM = std::mem::zeroed();
                assert!(get_data(data.0, &format, &mut medium) >= 0);
                let drop = medium.u.hGlobal as _;
                assert_eq!(DragQueryFileW(drop, u32::MAX, null_mut(), 0), 1);
                let mut buf = [0u16; 1024];
                let n = DragQueryFileW(drop, 0, buf.as_mut_ptr(), buf.len() as u32) as usize;
                ReleaseStgMedium(&mut medium);
                String::from_utf16(&buf[..n]).unwrap()
            };
            // The temp folder may be given in its short (8.3) form.
            assert_eq!(std::fs::canonicalize(got).unwrap(), std::fs::canonicalize(&path).unwrap());
            assert!(file_data(&dir.path().join("missing.txt")).is_none());
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn drag(_: isize, _: &std::path::Path) -> bool {
        false
    }
}
