//! The desktop family the app runs on, as a value the pure parts of the shell (the menu
//! definition, the close policy) take as an argument so a test can pick either side. Only
//! `current` reads the build target.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    MacOs,
    /// Linux, and every other non-macOS desktop: no menu bar, no Dock.
    Linux,
}

/// What `Os::close_action` decides for a close request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Prevent the close and hide the window.
    Hide,
    /// Prevent the close; the web half saves and destroys the window, Rust does it after a
    /// deadline.
    AskWeb,
    /// Let the close go: the window is destroyed.
    Close,
}

impl Os {
    pub const fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Linux
        }
    }

    /// What a close request does. macOS: the main window is hidden (a Dock click brings it
    /// back, state kept) and any other window just closes, as it always did. Elsewhere there is
    /// no Dock: every window asks its web half to save and destroy it (`close::ask_web_to_close`),
    /// and closing the last one ends the app through the same `RunEvent::Exit` path as a macOS
    /// quit (agent chats saved, git commits on close). Decided in auto mode: macOS is unchanged.
    pub fn close_action(self, label: &str) -> CloseAction {
        match self {
            Os::MacOs if label == crate::MAIN_WINDOW_LABEL => CloseAction::Hide,
            Os::MacOs => CloseAction::Close,
            Os::Linux => CloseAction::AskWeb,
        }
    }
}

/// The oldest Linux kernel a Writer server supports, `(major, minor)`: the newest long-term one when it
/// was decided (the maintainer, 2027-01-01). Nothing is refused on an older one; what it lacks
/// degrades as it always did, and the server says so.
pub const KERNEL_FLOOR: (u32, u32) = (6, 18);

/// Said of a server whose kernel is older than [`KERNEL_FLOOR`]. `None` off Linux, and where the kernel
/// does not say its version.
pub fn kernel_warning() -> Option<String> {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
    warning_of(release.trim())
}

fn warning_of(release: &str) -> Option<String> {
    let mut numbers = release.split(|c: char| !c.is_ascii_digit());
    let mut number = || numbers.next()?.parse::<u32>().ok();
    let found = (number()?, number()?);
    let (major, minor) = KERNEL_FLOOR;
    (found < KERNEL_FLOOR).then(|| {
        format!(
            "Linux {}.{} is older than the supported {major}.{minor}.",
            found.0, found.1
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_close_hides_the_main_window_on_macos_closes_its_others_and_asks_the_web_elsewhere() {
        use CloseAction::*;
        assert_eq!(Os::MacOs.close_action("main"), Hide);
        assert_eq!(Os::MacOs.close_action("w-1"), Close);
        assert_eq!(Os::MacOs.close_action("compact"), Close);
        for label in ["main", "w-1", "compact"] {
            assert_eq!(Os::Linux.close_action(label), AskWeb, "{label}");
        }
    }

    #[test]
    fn a_kernel_older_than_the_supported_one_is_said() {
        for old in ["5.15.0-91-generic", "6.2.0", "6.12.63+deb13-amd64", "6.17"] {
            let said = warning_of(old).unwrap();
            assert!(
                said.ends_with("is older than the supported 6.18."),
                "{said}"
            );
        }
        assert!(warning_of("6.12.63").unwrap().starts_with("Linux 6.12 is"));
        for fine in [
            "6.18.0",
            "6.18",
            "6.20.1-linuxkit",
            "7.0.0-rc1",
            "",
            "unknown",
        ] {
            assert_eq!(warning_of(fine), None, "{fine}");
        }
    }

    /// The documents say the same number.
    #[test]
    fn the_documents_name_the_supported_kernel() {
        let (major, minor) = KERNEL_FLOOR;
        let said = format!("Linux {major}.{minor}");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        for doc in [
            "SPECs/server-mode-spec.md",
            "apps/website/src/docs/server-with-docker-compose.md",
        ] {
            let text = std::fs::read_to_string(root.join(doc)).unwrap();
            assert!(text.contains(&said), "{doc}");
        }
    }
}
