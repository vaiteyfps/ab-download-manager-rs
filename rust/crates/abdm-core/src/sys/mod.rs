//! What the engine needs from Windows: encrypted secrets, disk space, the local clock,
//! power control and helper programs.
//!
//! Every part also has a stand-in for other systems, so the engine can be built and tested
//! there.

mod clock;
mod disk;
mod memory;
mod power;
mod process;
mod proxy;
mod secrets;

pub use clock::{LocalDateTime, LocalMinute, days_from_civil, local_date_time, local_now, now_millis};
pub(crate) use disk::make_ordinary;
pub(crate) use disk::{allocated_size, rename_new, set_sparse};
pub use disk::{downloads_folder, free_space, hide};
pub use memory::give_back_memory;
pub use power::{keep_awake, notification_sound, shut_down, suspend};
pub use process::{ProcessTree, hidden_command, system_dir};
pub(crate) use proxy::{WindowsProxy, windows_proxy};
pub use secrets::{protect, unprotect};

/// `text` as Windows wants it: UTF-16, ending with a zero.
#[cfg(windows)]
fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.encode_wide().chain(Some(0)).collect()
}
