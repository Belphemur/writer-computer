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

    /// What reading `path` gave. A file that stays unreadable is told by its first reader only,
    /// until it reads again: some files are read every few seconds.
    pub fn read<T, E>(
        &self,
        path: &Path,
        read: Result<T, E>,
        tell: impl FnOnce(&E),
    ) -> Result<T, E> {
        match &read {
            Ok(_) => self.over(path),
            Err(e) if self.first(path) => tell(e),
            Err(_) => {}
        }
        read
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

    #[test]
    fn a_file_that_stays_unreadable_is_one_line_until_it_reads() {
        let told = ToldOnce::new();
        let lines = std::cell::Cell::new(0);
        let read = |result: Result<u8, &'static str>| {
            told.read(Path::new("a"), result, |_| lines.set(lines.get() + 1))
        };
        for _ in 0..2 {
            assert_eq!(read(Err("damaged")), Err("damaged"));
        }
        assert_eq!(lines.get(), 1);
        assert_eq!(read(Ok(7)), Ok(7));
        read(Err("damaged")).unwrap_err();
        assert_eq!(lines.get(), 2);
    }
}
