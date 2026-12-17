//! This machine's boot identity: Linux `boot_id`, macOS `kern.bootsessionuuid`. A run folder is made under
//! a folder named for it, so a restart makes every earlier run folder dead (ADR 2026-12-10, 3). The
//! app start's own id ([`app_start`]) names a chat's temp folders the same way (ADR 2026-12-17).

#[cfg(target_os = "linux")]
pub fn id() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `kern.bootsessionuuid`: a string that names the boot and, unlike `kern.bootsessionuuid`, does not move
/// when the clock is stepped (NTP, sleep and wake).
#[cfg(target_os = "macos")]
pub fn id() -> Option<String> {
    let name = std::ffi::CString::new("kern.bootsessionuuid").ok()?;
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    // SAFETY: the pointer and length describe the buffer we own.
    let ok = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok != 0 || len == 0 {
        return None;
    }
    let text = std::str::from_utf8(&buf[..len.min(buf.len())]).ok()?;
    let text = text.trim_end_matches('\0').trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn id() -> Option<String> {
    None
}

/// This app start's id: the process id and the start time, so no two starts share one (and two
/// processes running at once never do). A chat's temp folders are made under a folder named for
/// it, so the next start sweeps every earlier start's (ADR 2026-12-17, 1).
pub fn app_start() -> &'static str {
    static APP_START: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    APP_START.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{:x}{:x}", std::process::id(), nanos & 0xffff_ffff)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn this_machine_has_a_stable_boot_id() {
        // two reads agree, and a boot id is a short plain name
        let (a, b) = (super::id(), super::id());
        assert_eq!(a, b);
        if let Some(id) = a {
            assert!(!id.is_empty() && id.len() < 64, "{id}");
        }
    }
}
