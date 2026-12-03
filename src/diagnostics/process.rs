//! OS measurements via a small C adapter using the actual platform SDK types.

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn memory() -> (u64, u64) {
    extern "C" {
        fn prts_process_memory(resident: *mut u64, peak: *mut u64) -> i32;
    }
    let (mut resident, mut peak) = (0, 0);
    // SAFETY: the adapter receives two valid initialized writable integers
    // for this synchronous call and does not retain their pointers. OS-query
    // failure is returned explicitly and leaves the public fallback at zero.
    if unsafe { prts_process_memory(&mut resident, &mut peak) } == 0 {
        (0, 0)
    } else {
        (resident, peak)
    }
}

#[cfg(target_os = "linux")]
pub(super) fn page_size() -> u64 {
    extern "C" {
        fn prts_page_size() -> u64;
    }
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| {
        // SAFETY: no pointers/ownership cross the boundary; sysconf only
        // reads the OS page size. Cache it to avoid repeated native calls.
        unsafe { prts_page_size() }
    })
}

#[cfg(unix)]
pub(crate) fn available_disk_bytes(path: &std::path::Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn prts_available_disk_bytes(path: *const std::os::raw::c_char, available: *mut u64)
            -> i32;
    }
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut available = 0u64;
    // SAFETY: c_path is NUL-terminated and lives for this synchronous call;
    // available points to a valid initialized u64 and is not retained.
    if unsafe { prts_available_disk_bytes(c_path.as_ptr(), &mut available) } == 0 {
        None
    } else {
        Some(available)
    }
}

#[cfg(windows)]
pub(crate) fn available_disk_bytes(path: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    extern "C" {
        fn prts_available_disk_bytes(path: *const u16, available: *mut u64) -> i32;
    }
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return None;
    }
    wide.push(0);
    let mut available = 0u64;
    // SAFETY: wide is NUL-terminated UTF-16 and lives for this synchronous call;
    // available points to a valid initialized u64 and is not retained.
    if unsafe { prts_available_disk_bytes(wide.as_ptr(), &mut available) } == 0 {
        None
    } else {
        Some(available)
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn available_disk_bytes(_path: &std::path::Path) -> Option<u64> {
    None
}
