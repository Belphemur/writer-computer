//! What was said in the log already, for something found again every few seconds: one line, not one
//! per look. Tauri-free.

use parking_lot::Mutex;
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// How many paths one kind of line keeps before the oldest is forgotten (so a path evicted can be
/// told again: the set stays bounded across many vaults in one process).
const MAX_TOLD: usize = 256;

struct Seen {
    set: BTreeSet<PathBuf>,
    order: VecDeque<PathBuf>,
}

/// The files or folders one kind of line was logged for.
pub struct ToldOnce(Mutex<Seen>);

impl ToldOnce {
    pub const fn new() -> Self {
        Self(Mutex::new(Seen {
            set: BTreeSet::new(),
            order: VecDeque::new(),
        }))
    }

    /// Nothing was said about `path` yet, or not since it was [`ToldOnce::over`]. The oldest path
    /// is dropped when the set is full.
    pub fn first(&self, path: &Path) -> bool {
        let mut seen = self.0.lock();
        if !seen.set.insert(path.to_path_buf()) {
            return false;
        }
        seen.order.push_back(path.to_path_buf());
        while seen.order.len() > MAX_TOLD {
            if let Some(old) = seen.order.pop_front() {
                seen.set.remove(&old);
            }
        }
        true
    }

    /// What was said of `path` does not hold any more.
    pub fn over(&self, path: &Path) {
        let mut seen = self.0.lock();
        if seen.set.remove(path) {
            seen.order.retain(|p| p != path);
        }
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

    #[cfg(test)]
    pub(crate) fn has(&self, path: &Path) -> bool {
        self.0.lock().set.contains(path)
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

    #[test]
    fn a_set_is_bounded_and_forgets_the_oldest_path() {
        let told = ToldOnce::new();
        let p = |i: usize| PathBuf::from(format!("path-{i}"));
        for i in 0..MAX_TOLD {
            assert!(told.first(&p(i)), "{i}");
        }
        assert!(told.first(&p(MAX_TOLD)), "the set accepts a new path");
        assert!(!told.first(&p(MAX_TOLD)), "the newest is kept");
        // the oldest was evicted: telling it again is a first time, and evicts the next oldest
        assert!(told.first(&p(0)));
        assert!(!told.first(&p(0)));
        assert_eq!(told.0.lock().set.len(), MAX_TOLD);
        assert_eq!(told.0.lock().order.len(), MAX_TOLD);
    }
}
