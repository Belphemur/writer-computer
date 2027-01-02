//! Who is told which files of a vault a piece of work changes, before it changes them. Tauri-free.
//!
//! A tool of Writer's that an agent calls changes files in its turn, and only the code that commits
//! the change knows which: a name is numbered, a link leads to another file, a move rewrites every
//! note that links there. So the work runs in [`reported`], and the operations that change a folder
//! of the vault (`open_folder::Folder`) say here what they do, whatever the tool is. Outside a
//! [`reported`] (the editor, the CLI of a person, a sync) that costs nothing.
//!
//! A [`Ledger`] hears of a change twice: before it, while every file is still as it was, and after
//! it, whether it was made. A create that found the name taken changed nothing, and must not be held
//! for a file another program made there.
//!
//! A move is told as one, with both its paths ([`moving`]): what is at the new path is the file that
//! was at the old one, and no comparison of contents can say that later.
//!
//! It holds for the thread: work that hands its writes to another one wraps them there.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// One change of the vault, in vault-relative paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    /// Files written, made or removed.
    pub files: Vec<String>,
    /// Files given another path: from, to.
    pub moves: Vec<(String, String)>,
    /// The moves are those of a whole folder, which holds more than what is told of it here.
    pub folder_moved: bool,
    /// Folders made.
    pub folders: Vec<String>,
}

impl Change {
    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.moves.is_empty() && self.folders.is_empty()
    }
}

/// Hears what a piece of work changes in the vault.
pub trait Ledger {
    /// `change` is about to be made: every file in it is as it was.
    fn about_to(&self, change: &Change);
    /// The change told last was made, or was not (then the vault is as it was).
    fn done(&self, made: bool);
    /// The work is over: nothing more is told.
    fn ended(&self) {}
}

#[derive(Clone)]
struct Scope {
    root: PathBuf,
    ledger: Rc<dyn Ledger>,
}

thread_local! {
    static SCOPE: RefCell<Option<Scope>> = const { RefCell::new(None) };
}

/// Puts the outer scope back, also after a panic that is contained.
struct Restore(Option<Scope>);

impl Drop for Restore {
    fn drop(&mut self) {
        let outer = self.0.take();
        SCOPE.with(|s| *s.borrow_mut() = outer);
    }
}

fn within<T>(scope: Option<Scope>, work: impl FnOnce() -> T) -> T {
    let _restore = Restore(SCOPE.with(|s| std::mem::replace(&mut *s.borrow_mut(), scope)));
    work()
}

/// Tells the ledger that the work is over, also when it panicked.
struct Ended(Rc<dyn Ledger>);

impl Drop for Ended {
    fn drop(&mut self) {
        // a second panic while one unwinds would end the whole process
        let ledger = std::panic::AssertUnwindSafe(&self.0);
        if std::panic::catch_unwind(|| ledger.ended()).is_err() {
            log::error!("vault writes: the end of a tool's work could not be recorded");
        }
    }
}

/// Runs `work`; `ledger` hears every change it makes in the vault at `root` (`None`: nobody does).
pub fn reported<T>(root: &Path, ledger: Option<Box<dyn Ledger>>, work: impl FnOnce() -> T) -> T {
    let Some(ledger) = ledger else {
        return work();
    };
    let ledger: Rc<dyn Ledger> = ledger.into();
    let _ended = Ended(Rc::clone(&ledger));
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    within(Some(Scope { root, ledger }), work)
}

/// `work` changes the file at `path` (its links resolved), or the folder there with the files in
/// it: makes, replaces or removes it.
pub(crate) fn changing<T, E>(path: &Path, work: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    changing_when(path, work, Result::is_ok)
}

/// [`changing`] for work whose result says in another way whether it changed anything.
pub(crate) fn changing_when<T>(
    path: &Path,
    work: impl FnOnce() -> T,
    made: impl FnOnce(&T) -> bool,
) -> T {
    let change = |root: &Path| Change {
        files: files_at(path)
            .iter()
            .filter_map(|p| in_vault(root, p).filter(|rel| !staged(rel) && !kept_apart(rel)))
            .collect(),
        ..Change::default()
    };
    told(change, work, made)
}

/// `work` gives what is at `from` the path `to`, by as many steps as it takes: none of them is told
/// on its own.
pub(crate) fn moving<T, E>(
    from: &Path,
    to: &Path,
    work: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let change = |root: &Path| {
        let mut change = Change {
            folder_moved: std::fs::symlink_metadata(from).is_ok_and(|m| m.is_dir()),
            ..Change::default()
        };
        for p in files_at(from) {
            let there = match p.strip_prefix(from) {
                Ok(rest) if !rest.as_os_str().is_empty() => to.join(rest),
                _ => to.to_path_buf(),
            };
            // what comes out of the trash was a file of the vault: only a temporary name is no source
            let source = in_vault(root, &p).filter(|rel| !temporary(rel));
            let target = in_vault(root, &there).filter(|rel| !staged(rel));
            match (source, target) {
                (Some(a), Some(b)) if !(kept_apart(&a) && kept_apart(&b)) => {
                    change.moves.push((a, b));
                }
                // a staged file is given its name, or a file is set aside on its way out
                (Some(one), None) | (None, Some(one)) if !kept_apart(&one) && !staged(&one) => {
                    change.files.push(one);
                }
                _ => {}
            }
        }
        change
    };
    told(change, work, Result::is_ok)
}

/// `work` makes the folders `paths`, those of them that are missing.
pub(crate) fn making_folders<T, E>(
    paths: impl FnOnce() -> Vec<PathBuf>,
    work: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let change = |root: &Path| Change {
        folders: paths()
            .iter()
            .filter_map(|p| in_vault(root, p).filter(|rel| !staged(rel)))
            .collect(),
        ..Change::default()
    };
    told(change, work, Result::is_ok)
}

/// The one way a change is told. What `work` does below it is part of it, and not told again.
fn told<T>(
    change: impl FnOnce(&Path) -> Change,
    work: impl FnOnce() -> T,
    made: impl FnOnce(&T) -> bool,
) -> T {
    let Some(scope) = SCOPE.with(|s| s.borrow().clone()) else {
        return work();
    };
    let change = change(&scope.root);
    if change.is_empty() {
        return within(None, work);
    }
    scope.ledger.about_to(&change);
    let out = within(None, work);
    scope.ledger.done(made(&out));
    out
}

/// The files at and below `path`, no link followed; `path` itself where nothing is yet, or a link.
fn files_at(path: &Path) -> Vec<PathBuf> {
    // the walk below follows its own first path when that is a link
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        return vec![path.to_path_buf()];
    }
    ignore::WalkBuilder::new(path)
        .standard_filters(false)
        .follow_links(false)
        .build()
        .flatten()
        .filter(|e| !e.file_type().is_some_and(|t| t.is_dir()))
        .map(ignore::DirEntry::into_path)
        .collect()
}

fn in_vault(root: &Path, path: &Path) -> Option<String> {
    crate::index::paths::rel_to_string(path.strip_prefix(root).ok()?).filter(|rel| !rel.is_empty())
}

/// On its way: a temporary file (or what is in a temporary folder) that gets its name later, or the
/// trash a removed file goes to.
fn staged(rel: &str) -> bool {
    temporary(rel) || in_trash(rel)
}

fn temporary(rel: &str) -> bool {
    rel.split('/').any(crate::vault_ops::is_temp_name)
}

/// In the trash a host keeps in the vault.
pub(crate) fn in_trash(rel: &str) -> bool {
    Path::new(rel).starts_with(crate::open_folder::OWN_TRASH)
}

/// A chat note, which the agent's core writes and versions itself.
fn kept_apart(rel: &str) -> bool {
    crate::agent::api::is_chat_note(rel)
}

#[cfg(test)]
pub(crate) mod testkit {
    use super::*;

    /// A ledger that writes down what it hears, each file with whether it was there at that moment.
    pub(crate) struct Heard {
        pub root: PathBuf,
        pub log: Rc<RefCell<Vec<String>>>,
    }

    impl Ledger for Heard {
        fn about_to(&self, change: &Change) {
            let there = |rel: &String| std::fs::symlink_metadata(self.root.join(rel)).is_ok();
            let mut log = self.log.borrow_mut();
            for f in &change.files {
                log.push(format!("{f} {}", if there(f) { "there" } else { "new" }));
            }
            for (a, b) in &change.moves {
                log.push(format!("{a} -> {b}"));
            }
            for d in &change.folders {
                log.push(format!("{d}/"));
            }
        }
        fn done(&self, made: bool) {
            if !made {
                self.log.borrow_mut().push("not made".into());
            }
        }
        fn ended(&self) {
            self.log.borrow_mut().push("ended".into());
        }
    }

    /// What `work` tells of the vault at `root`, in order.
    pub(crate) fn told(root: &Path, work: impl FnOnce()) -> Vec<String> {
        let log: Rc<RefCell<Vec<String>>> = Rc::default();
        let heard = Heard {
            root: root.to_path_buf(),
            log: Rc::clone(&log),
        };
        reported(root, Some(Box::new(heard)), work);
        let mut log = log.take();
        assert_eq!(log.pop().as_deref(), Some("ended"));
        log
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::{told, Heard};
    use super::*;
    use crate::open_folder;
    use crate::vault_ops;

    fn vault(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        vault_ops::keep_off_for_test(&root);
        for (rel, text) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        (dir, root)
    }

    #[test]
    fn a_write_a_create_and_a_removal_are_told_while_the_file_is_as_it_was() {
        let (_d, root) = vault(&[("a.md", "one"), ("gone.md", "x")]);
        let got = told(&root, || {
            vault_ops::write_bytes(&root.join("a.md"), b"two").unwrap();
            assert!(vault_ops::create_bytes(&root.join("New/In/b.md"), b"b").unwrap());
            vault_ops::remove_file(&root.join("gone.md")).unwrap();
        });
        assert_eq!(
            got,
            [
                "a.md there",
                "New/",
                "New/In/",
                "New/In/b.md new",
                "gone.md there"
            ]
        );
    }

    #[test]
    fn a_move_is_told_once_with_both_its_paths_and_a_host_trash_is_a_removal() {
        let (_d, root) = vault(&[("P/a.md", "a"), ("P/in/b.md", "b"), ("P/.hid", "h")]);
        let mut got = told(&root, || {
            open_folder::rename(&root.join("P"), &root.join("Q")).unwrap();
        });
        got.sort();
        assert_eq!(
            got,
            [
                "P/.hid -> Q/.hid",
                "P/a.md -> Q/a.md",
                "P/in/b.md -> Q/in/b.md"
            ]
        );
        let trash = root.join(open_folder::OWN_TRASH).join("1");
        std::fs::create_dir_all(&trash).unwrap();
        let got = told(&root, || {
            open_folder::rename(&root.join("Q/a.md"), &trash.join("a.md")).unwrap();
        });
        assert_eq!(got, ["Q/a.md there"]);
    }

    /// The steps of a move (a rename by case goes through a temporary name) are not moves.
    #[test]
    fn the_steps_below_a_told_change_are_not_told() {
        let (_d, root) = vault(&[("plan.md", "p")]);
        let (from, to) = (root.join("plan.md"), root.join("Plan.md"));
        let got = told(&root, || {
            moving(&from, &to, || {
                let aside = root.join(vault_ops::temp_name());
                open_folder::rename(&from, &aside)?;
                open_folder::rename(&aside, &to)
            })
            .unwrap();
        });
        assert_eq!(got, ["plan.md -> Plan.md"]);
    }

    #[test]
    fn a_staged_file_a_chat_note_and_a_file_outside_the_vault_are_not_told() {
        let (_d, root) = vault(&[("Plan.md", "p")]);
        let out = tempfile::tempdir().unwrap();
        let out = out.path().canonicalize().unwrap();
        let chats = root.join(".writer/chats");
        std::fs::create_dir_all(&chats).unwrap();
        let staged = root.join(vault_ops::temp_name());
        std::fs::write(&staged, "new").unwrap();
        let chat = chats.join("2027-01-01-1000-c-00000000.md");
        let got = told(&root, || {
            open_folder::rename(&staged, &root.join("Plan.md")).unwrap();
            vault_ops::write_bytes_creating(&chat, b"chat").unwrap();
            vault_ops::write_bytes(&out.join("x.md"), b"x").unwrap();
        });
        assert_eq!(got, ["Plan.md there"]);
        // one that becomes a note is a move of its file, never a note that came from nowhere
        let got = told(&root, || {
            open_folder::rename(&chat, &root.join("Kept.md")).unwrap();
        });
        assert_eq!(
            got,
            [".writer/chats/2027-01-01-1000-c-00000000.md -> Kept.md"]
        );
    }

    /// Another program took the name first: the tool made nothing there.
    #[test]
    fn a_create_that_found_the_name_taken_is_told_as_not_made() {
        use crate::cli::testkit::while_another_program_saves;
        let (_d, root) = vault(&[]);
        let raced = root.join("new.md");
        let got = told(&root, || {
            let made = while_another_program_saves(raced.clone(), "theirs", || {
                vault_ops::create_bytes(&raced, b"mine")
            });
            assert!(!made.unwrap());
        });
        assert_eq!(got, ["new.md there", "not made"]);
    }

    /// A file saved by another program while a tool removes it stays, and the tool changed nothing.
    #[test]
    fn a_removal_that_met_a_newer_save_is_told_as_not_made() {
        let (_d, root) = vault(&[("a.md", "one")]);
        let abs = root.join("a.md");
        let seen = vault_ops::Seen::of(&abs).unwrap();
        let got = told(&root, || {
            let removed = crate::cli::testkit::while_another_program_saves(
                abs.clone(),
                "theirs, longer",
                || vault_ops::remove_file_if_unchanged(&abs, &seen),
            );
            assert!(!removed.unwrap());
        });
        assert_eq!(got, ["a.md there", "not made"]);
        assert_eq!(std::fs::read(&abs).unwrap(), b"theirs, longer");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_is_one_entry_and_nothing_behind_it_is_looked_at() {
        let (_d, root) = vault(&[("a.md", "a")]);
        let out = tempfile::tempdir().unwrap();
        for i in 0..3 {
            std::fs::write(out.path().join(format!("{i}.md")), "x").unwrap();
        }
        std::os::unix::fs::symlink(out.path(), root.join("link")).unwrap();
        let got = told(&root, || open_folder::remove(&root.join("link")).unwrap());
        assert_eq!(got, ["link there"]);
    }

    #[test]
    fn nothing_is_told_outside_the_work_or_after_it_panicked() {
        let (_d, root) = vault(&[]);
        let log: Rc<RefCell<Vec<String>>> = Rc::default();
        let heard = Heard {
            root: root.clone(),
            log: Rc::clone(&log),
        };
        let work =
            std::panic::AssertUnwindSafe(|| reported(&root, Some(Box::new(heard)), || panic!("x")));
        assert!(std::panic::catch_unwind(work).is_err());
        vault_ops::write_bytes(&root.join("a.md"), b"one").unwrap();
        assert_eq!(*log.borrow(), ["ended"]);
    }

    /// Every operation of an open folder that changes it, so no caller can forget to say so.
    #[test]
    fn every_change_of_an_open_folder_is_told() {
        let (_d, root) = vault(&[("a", "1"), ("b", "2"), ("t/c", "3"), ("d", "4")]);
        let folder = || open_folder::Folder::open(&root).unwrap();
        let tells = |want: &str, work: &dyn Fn(&open_folder::Folder)| {
            assert_eq!(told(&root, || work(&folder())), [want]);
        };
        tells("new new", &|f| {
            f.create_file("new".as_ref()).unwrap();
        });
        tells("a -> e", &|f| {
            f.rename("a".as_ref(), &folder(), "e".as_ref()).unwrap()
        });
        tells("l new", &|f| {
            f.link("b".as_ref(), &folder(), "l".as_ref()).unwrap()
        });
        tells("d there", &|f| f.remove("d".as_ref()).unwrap());
        tells("t/c there", &|f| f.remove_tree("t".as_ref()).unwrap());
        tells("n/", &|f| f.create_dir("n".as_ref()).unwrap());
        tells("m/", &|_| {
            open_folder::Folder::make(&root.join("m")).unwrap();
        });
        let gone = || {
            open_folder::trash_by(&root.join("b"), |p| {
                std::fs::remove_file(p).map_err(|e| e.to_string())
            })
        };
        assert_eq!(told(&root, || gone().unwrap()), ["b there"]);
    }

    /// The system calls that change a folder, and the system's trash, are used in `open_folder.rs`
    /// alone, below the methods the test above calls.
    #[test]
    fn a_vault_file_is_changed_by_an_open_folder_alone() {
        const CALLS: [&str; 5] = [
            "libc::renameat(",
            "libc::linkat(",
            "libc::mkdirat(",
            "libc::unlinkat(",
            "trash::delete(",
        ];
        let found: Vec<(String, Vec<usize>)> = crate::path_inventory_tests::live_code()
            .into_iter()
            .filter(|(file, _)| !file.starts_with("pysandbox/"))
            .map(|(file, code)| {
                let lines: Vec<&str> = code
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .collect();
                let count = |c: &&str| lines.iter().map(|l| l.matches(c).count()).sum();
                (file, CALLS.iter().map(count).collect::<Vec<usize>>())
            })
            .filter(|(_, n)| n.iter().any(|n| *n > 0))
            .collect();
        assert_eq!(found, [("open_folder.rs".to_string(), vec![1, 1, 2, 3, 1])]);
    }
}
