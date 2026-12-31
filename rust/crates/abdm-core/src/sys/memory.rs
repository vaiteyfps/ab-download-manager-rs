//! Giving memory back to Windows.

/// Give back what the app does not need while it only waits: everything in the main memory, and
/// `heaps`: their free parts. Windows brings back what is used again, mostly without the disk. It
/// goes on with the heaps later, which needs memory again.
pub fn give_back_memory(heaps: bool) {
    if heaps {
        imp::shrink_heaps();
    }
    imp::leave_main_memory();
}

#[cfg(windows)]
mod imp {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

    pub(super) fn shrink_heaps() {
        // HEAP_OPTIMIZE_RESOURCES_INFORMATION: the version of it, which is 1, and no flags.
        let how = [1u32, 0];
        // SAFETY: `how` is what this needs, with its size. Without a heap, it is for all of them.
        unsafe { HeapSetInformation(null_mut(), HeapOptimizeResources, how.as_ptr().cast(), size_of_val(&how)) };
    }

    pub(super) fn leave_main_memory() {
        // SAFETY: plain values. These two say "as little as possible", and set no limit.
        unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn shrink_heaps() {}
    pub(super) fn leave_main_memory() {}
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    fn in_memory() -> usize {
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        // SAFETY: `counters` is what this fills, with its size.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut counters, size_of_val(&counters) as u32) };
        assert_ne!(ok, 0);
        counters.WorkingSetSize
    }

    #[test]
    fn memory_is_given_back_and_nothing_is_lost() {
        const MANY: usize = 64 * 1024 * 1024;
        let bytes = vec![7u8; MANY];
        let before = in_memory();
        give_back_memory(true);
        // Other tests may need some in the meantime.
        assert!(in_memory() + MANY / 2 < before);
        assert!(bytes.iter().all(|byte| *byte == 7));
    }
}
