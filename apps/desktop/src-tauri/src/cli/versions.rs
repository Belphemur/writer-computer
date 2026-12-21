//! Whether Writer's version history (the Git feature) is live in a vault, as the feature answers it.
//!
//! Core commands that would save their work as a version (`timestamps:migrate apply`) never name
//! the feature: it installs this one answer when it starts, and in the `writer` process when it is
//! on in the global settings, and takes it back when it stops. With no answer a command says no
//! version was saved. (The slot is a static, like `note_stamp::provide_conflicts`: the `writer`
//! process has no per-app registry of provider points to ask.)

use super::{CliError, Ctx};
use crate::git::Lfs;
use parking_lot::RwLock;
use std::path::Path;

/// `Some(the large-file settings)` where versions are saved in the vault at `root` (the feature on,
/// the vault set up for it, not paused), `None` where they are not.
pub type Answer = fn(&Ctx, &Path) -> Result<Option<Lfs>, CliError>;

static ANSWER: RwLock<Option<Answer>> = RwLock::new(None);

/// Install the feature's answer, or `None` to take it back.
pub fn provide(answer: Option<Answer>) {
    *ANSWER.write() = answer;
}

#[cfg(test)]
thread_local! {
    /// A test's own answer (tests run in parallel and the slot is the process's).
    static THIS_THREAD: std::cell::Cell<Option<Answer>> = const { std::cell::Cell::new(None) };
}

/// A test gives its thread an answer, instead of the feature's.
#[cfg(test)]
pub fn provide_for_this_thread(answer: Option<Answer>) {
    THIS_THREAD.with(|t| t.set(answer));
}

/// Are versions saved in the vault at `root`, and with which large-file settings.
pub fn live(ctx: &Ctx, root: &Path) -> Result<Option<Lfs>, CliError> {
    #[cfg(test)]
    if let Some(answer) = THIS_THREAD.with(|t| t.get()) {
        return answer(ctx, root);
    }
    let answer = *ANSWER.read();
    answer.map_or(Ok(None), |f| f(ctx, root))
}
