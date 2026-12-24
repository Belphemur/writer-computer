//! The neutral types of "how a file kind's links are rewritten on a rename" (ADR 2026-12-21, spec
//! `SPECs/link-rewrite-by-file-kind-spec.md`): a leaf module, so the file-kind registry
//! (`kinds.rs`), the rewriters (`relocate/linkfix.rs`, a feature's own) and the caller
//! (`relocate/mod.rs`) share one vocabulary and import nothing from each other.

use crate::index::resolve::PathIndex;

/// Where each moved file goes: the one file of a file move, every file of a folder move. A link
/// that resolves (before the move) to a key is retargeted to its value.
pub type Moves = std::collections::HashMap<String, String>;

/// The new text of a file and what was done to its links.
#[derive(Debug, PartialEq, Eq)]
pub struct Rewrite {
    pub text: String,
    pub changed: usize,
    /// Links that point at the file but whose text could not be located.
    pub skipped: usize,
}

/// How the links of the files of one kind are rewritten when a file is renamed or moved, and how
/// the files that may hold them are found: the write side of what `FileKind::extract` reads.
/// `relocate/` asks the registry and names no format.
#[derive(Clone, Copy)]
pub struct LinkRewrite {
    pub rewrite: RewriteLinks,
    pub referrers: Referrers,
    /// Tests only: a file of the kind (its path and text) whose extractor reports links to `Old`,
    /// among `[[Old]]` and `[[Old#H|a]]` (both, or one for a kind that holds a single link), for the
    /// contract test of every kind that reads and rewrites links. A kind with both and no fixture
    /// fails it.
    #[cfg(test)]
    pub fixture: Option<(&'static str, &'static str)>,
}

/// The input of a [`RewriteLinks`]: one file about to be rewritten, and the move.
pub struct LinkSource<'a> {
    /// The file's text, read again for this rewrite.
    pub text: &'a str,
    /// The file's vault-relative path before the move, and after it (they differ when the file
    /// itself moves: its relative links follow it).
    pub src: &'a str,
    pub src_after: &'a str,
    /// Where each moved file goes.
    pub moves: &'a Moves,
    /// The vault's paths before the move and after it: every link is resolved against both.
    pub before: &'a PathIndex,
    pub after: &'a PathIndex,
}

/// The kind cannot read the file (it does not parse): nothing is rewritten, the file is reported
/// as unreadable and left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unparsable;

/// The new text of a file with the links to the moved files retargeted, and the number of links
/// changed and skipped. Pure: it writes nothing (`relocate::apply` is the one write path).
pub type RewriteLinks = fn(&LinkSource<'_>) -> Result<Rewrite, Unparsable>;

/// How the files of a kind that may link to a moved file are found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Referrers {
    /// The index holds the kind's links (`edges`): the backlinks of the moved files.
    Backlinks,
    /// The index does not: every file of the kind whose text holds the name of a moved file.
    NameScan,
}
