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
}
