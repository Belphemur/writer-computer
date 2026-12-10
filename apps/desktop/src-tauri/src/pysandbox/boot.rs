//! This machine's boot identity: Linux `boot_id`, macOS `kern.boottime`. A run folder is made under
//! a folder named for it, so a restart makes every earlier run folder dead (ADR 2026-12-10, 3).

#[cfg(target_os = "linux")]
pub fn id() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(target_os = "macos")]
pub fn id() -> Option<String> {
    let name = std::ffi::CString::new("kern.boottime").ok()?;
    let mut tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut len = std::mem::size_of::<libc::timeval>();
    // SAFETY: the pointer and length describe the `timeval` we own.
    let ok = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut tv as *mut libc::timeval).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (ok == 0).then(|| format!("{}.{}", tv.tv_sec, tv.tv_usec))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn id() -> Option<String> {
    None
}
