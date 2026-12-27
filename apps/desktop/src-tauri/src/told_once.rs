//! What was said in the log already, for something found again every few seconds: one line, not one
//! per look. Tauri-free.

use parking_lot::Mutex;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The files or folders one kind of line was logged for.
pub struct ToldOnce(Mutex<BTreeSet<PathBuf>>);

impl ToldOnce {
    pub const fn new() -> Self {
        Self(Mutex::new(BTreeSet::new()))
    }

    /// Nothing was said about `path` yet, or not since it was [`ToldOnce::over`].
    pub fn first(&self, path: &Path) -> bool {
        self.0.lock().insert(path.to_path_buf())
    }

    /// What was said of `path` does not hold any more.
    pub fn over(&self, path: &Path) {
        self.0.lock().remove(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thing_is_told_once_until_it_is_over() {
        let told = ToldOnce::new();
        let (a, b) = (Path::new("a"), Path::new("b"));
        assert!(told.first(a) && !told.first(a) && told.first(b));
        told.over(a);
        assert!(told.first(a) && !told.first(b));
    }
}
