//! What the CLI's tests share, the features' command tests included.

use crate::commands::fs::before_rename_hook;
use std::path::PathBuf;

/// Runs `f` while another program saves `text` at `path`, right before `f`'s own write of that file
/// commits: the race every create-only and write-if-unchanged test plays.
pub(crate) fn while_another_program_saves<T>(
    path: PathBuf,
    text: &'static str,
    f: impl FnOnce() -> T,
) -> T {
    before_rename_hook(Some(Box::new(move |target| {
        if target == path {
            std::fs::write(target, text).unwrap();
        }
    })));
    let out = f();
    before_rename_hook(None);
    out
}
