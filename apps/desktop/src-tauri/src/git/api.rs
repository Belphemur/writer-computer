//! What the Git history offers to other features (ADR 2026-11-20 "let features cooperate through
//! owned points"): one provider point, owned here, answered by whoever links files into the vault
//! that must not sync.
//!
//! - [`IGNORE_LINES`] (provider): "which vault-relative paths are links you made that a device
//!   without links must not sync" (ADR 2026-12-02 Addendum (3): Skills' `.claude/skills` links).
//!   Git writes them as lines of its own managed `.gitignore` block, through its one write path,
//!   only for a vault it has set up and the user has not stopped, and keeps no line when there
//!   is no contributor; a contributor that is not ready answers `NotYet` and the lines stay. The contributor never writes `.gitignore`.

use crate::features::points::Provider;
use std::path::PathBuf;

/// The question of [`IGNORE_LINES`].
#[derive(Debug, Clone)]
pub struct IgnoreLines {
    /// The vault root (canonical).
    pub root: PathBuf,
}

/// What a contributor knows of the links, as three answers with [`Points::ask`]'s `None` ("no
/// contributor"): not refreshed yet (git keeps the lines it has and asks again), or the lines now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IgnoreAnswer {
    /// The contributor has not looked at this vault yet (a refresh is still to run): nothing to
    /// write, nothing to clear.
    NotYet,
    /// The links now, possibly none, and a generation that changes whenever they do: git asks on
    /// its own pass and writes only when the generation is not the one it wrote.
    Lines {
        /// Literal vault-relative lines, forward slashes. Git leaves out any that could not be
        /// one ([`crate::git::ignore::is_literal_line`]).
        lines: Vec<String>,
        generation: u64,
    },
}

/// The first answer wins.
pub static IGNORE_LINES: Provider<IgnoreLines, IgnoreAnswer> =
    Provider::new("git.ignore-lines", "git");
