//! The proxy that Windows is set to.

/// The proxy settings of Windows as they are saved, only to notice when they change.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct WindowsProxy([Vec<u8>; 3]);

/// What Windows is set to right now.
pub(crate) fn windows_proxy() -> WindowsProxy {
    WindowsProxy(["ProxyEnable", "ProxyServer", "ProxyOverride"].map(imp::internet_setting))
}

#[cfg(windows)]
mod imp {
    use crate::sys::wide;
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_ANY, RegGetValueW};

    /// The value as it is; empty if there is none.
    pub(super) fn internet_setting(name: &str) -> Vec<u8> {
        let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings".as_ref());
        let name = wide(name.as_ref());
        let mut value = vec![0u8; 4096];
        let mut size = value.len() as u32;
        // SAFETY: both texts end with a zero, and `size` is the length of the buffer.
        let status = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_ANY, null_mut(), value.as_mut_ptr().cast(), &raw mut size)
        };
        value.truncate(if status == 0 { size as usize } else { 0 });
        value
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn internet_setting(_: &str) -> Vec<u8> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_as_long_as_nobody_changes_it() {
        assert!(windows_proxy() == windows_proxy());
        if cfg!(windows) {
            assert_eq!(imp::internet_setting("ProxyEnable").len(), 4, "a number that every PC has");
        }
        assert!(imp::internet_setting("no such value").is_empty());
    }
}
