//! The progress of all downloads, on the button of the main window in the taskbar.

use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::window::Window;
use std::cell::{Cell, OnceCell};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{ITaskbarList3, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TaskbarList};

/// It is shown in steps this small.
const STEPS: u64 = 200;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Progress {
    /// Nothing is going on.
    #[default]
    None,
    /// Something is, but nobody knows how much is left.
    Unknown,
    /// This many of [`STEPS`] are done.
    Steps(u64),
}

impl Progress {
    /// `fraction` goes from 0 to 1.
    pub(super) fn at(fraction: f64) -> Self {
        Self::Steps((fraction.clamp(0.0, 1.0) * STEPS as f64) as u64)
    }
}

#[derive(Default)]
pub(super) struct Taskbar {
    /// Windows' part of it. `None` if there is no taskbar.
    list: OnceCell<Option<ITaskbarList3>>,
    shown: Cell<Progress>,
}

impl Taskbar {
    pub(super) fn show(&self, window: &Window, progress: Progress) {
        if self.shown.get() == progress {
            return;
        }
        let Ok(RawWindowHandle::Win32(handle)) = window.window_handle().map(|handle| handle.as_raw()) else { return };
        let hwnd = HWND(handle.hwnd.get() as *mut _);
        // SAFETY: winit has set up COM for this thread, the one of the windows.
        let list = self.list.get_or_init(|| unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) }.ok());
        let Some(list) = list else { return };
        // SAFETY: the window lives and belongs to this thread.
        let result = unsafe {
            match progress {
                Progress::None => list.SetProgressState(hwnd, TBPF_NOPROGRESS),
                Progress::Unknown => list.SetProgressState(hwnd, TBPF_INDETERMINATE),
                Progress::Steps(steps) => list.SetProgressState(hwnd, TBPF_NORMAL).and_then(|()| list.SetProgressValue(hwnd, steps, STEPS)),
            }
        };
        match result {
            Ok(()) => self.shown.set(progress),
            Err(e) => tracing::debug!("the taskbar shows no progress: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_goes_in_steps() {
        assert_eq!([-1.0, 0.0, 0.5, 0.5001, 1.0, 2.0].map(Progress::at), [0, 0, 100, 100, 200, 200].map(Progress::Steps));
    }
}
