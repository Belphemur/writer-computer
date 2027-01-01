//! Who is told which files of a vault a piece of work changes, before it changes them. Tauri-free.
//!
//! A tool of Writer's that an agent calls changes files in its turn, and only the code that commits
//! the change knows which: a name is numbered, a link leads to another file, a move rewrites every
//! note that links there. So the work runs in [`reported`], and each place that commits a change of a
//! vault file says so here ([`about_to_change`], [`about_to_move`]), whatever the tool is. Outside a
//! [`reported`] (the editor, the CLI of a person, a sync) those do nothing.
//!
//! It holds for the thread: work that hands its writes to another one wraps them there.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

type Tell = Rc<dyn Fn(&[String])>;

#[derive(Clone)]
struct Scope {
    root: PathBuf,
    tell: Tell,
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

/// Runs `work`; `tell` gets the vault-relative paths of the files of the vault at `root` it is about
/// to write, make, move or remove, while each is still as it was.
pub fn reported<T>(root: &Path, tell: impl Fn(&[String]) + 'static, work: impl FnOnce() -> T) -> T {
    let scope = Scope {
        root: root.canonicalize().unwrap_or_else(|_| root.to_path_buf()),
        tell: Rc::new(tell),
    };
    let _restore = Restore(SCOPE.with(|s| s.borrow_mut().replace(scope)));
    work()
}

/// The file at `path` (its links resolved) is about to be made, replaced or removed, or the folder
/// there with the files in it.
pub(crate) fn about_to_change(path: &Path) {
    tell(|root| files_at(path).iter().filter_map(|p| rel(root, p)).collect());
}

/// What is at `from` is about to get the path `to`.
pub(crate) fn about_to_move(from: &Path, to: &Path) {
    tell(|root| {
        let places = files_at(from).into_iter().flat_map(|p| {
            let there = p.strip_prefix(from).map_or_else(
                |_| to.to_path_buf(),
                // `join("")` would end the path with a slash
                |rest| match rest.as_os_str().is_empty() {
                    true => to.to_path_buf(),
                    false => to.join(rest),
                },
            );
            [p, there]
        });
        places.filter_map(|p| rel(root, &p)).collect()
    });
}

fn tell(rels: impl FnOnce(&Path) -> Vec<String>) {
    let Some(scope) = SCOPE.with(|s| s.borrow().clone()) else {
        return;
    };
    let rels = rels(&scope.root);
    if !rels.is_empty() {
        (scope.tell)(&rels);
    }
}

/// The files at and below `path`, no link followed; `path` itself where nothing is yet.
fn files_at(path: &Path) -> Vec<PathBuf> {
    let found: Vec<ignore::DirEntry> = ignore::WalkBuilder::new(path)
        .standard_filters(false)
        .follow_links(false)
        .build()
        .flatten()
        .collect();
    if found.is_empty() {
        return vec![path.to_path_buf()];
    }
    found
        .into_iter()
        .filter(|e| !e.file_type().is_some_and(|t| t.is_dir()))
        .map(ignore::DirEntry::into_path)
        .collect()
}

/// `path` in the vault, unless it is none of the work's own changes: a temporary file on its way to
/// its name, the trash a removed file goes to, or a chat note, which the agent's core keeps.
fn rel(root: &Path, path: &Path) -> Option<String> {
    let rel = crate::index::paths::rel_to_string(path.strip_prefix(root).ok()?)?;
    let name = rel.rsplit('/').next().unwrap_or_default();
    let own = crate::vault_ops::is_temp_name(name)
        || Path::new(&rel).starts_with(crate::open_folder::OWN_TRASH)
        || crate::agent::api::is_chat_note(&rel);
    (!own && !rel.is_empty()).then_some(rel)
}

#[cfg(test)]
mod tests {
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

    /// What `work` says it changes, each with whether the file was there at that moment.
    fn told(root: &Path, work: impl FnOnce()) -> Vec<(String, bool)> {
        let log: Rc<RefCell<Vec<(String, bool)>>> = Rc::default();
        let (heard, at) = (Rc::clone(&log), root.to_path_buf());
        let tell = move |rels: &[String]| {
            let seen = rels.iter().map(|r| (r.clone(), at.join(r).exists()));
            heard.borrow_mut().extend(seen);
        };
        reported(root, tell, work);
        let mut log = log.take();
        log.sort();
        log
    }

    fn of(told: &[(&str, bool)]) -> Vec<(String, bool)> {
        told.iter().map(|(r, b)| (r.to_string(), *b)).collect()
    }

    #[test]
    fn a_write_a_create_and_a_removal_are_told_while_the_file_is_as_it_was() {
        let (_d, root) = vault(&[("a.md", "one"), ("gone.md", "x")]);
        let got = told(&root, || {
            vault_ops::write_bytes(&root.join("a.md"), b"two").unwrap();
            assert!(vault_ops::create_bytes(&root.join("New/b.md"), b"b").unwrap());
            vault_ops::remove_file(&root.join("gone.md")).unwrap();
        });
        assert_eq!(
            got,
            of(&[("New/b.md", false), ("a.md", true), ("gone.md", true)])
        );
    }

    #[test]
    fn a_folder_is_told_file_by_file_and_a_host_trash_is_not() {
        let (_d, root) = vault(&[("P/a.md", "a"), ("P/in/b.md", "b"), ("P/.hid", "h")]);
        let files = of(&[("P/.hid", true), ("P/a.md", true), ("P/in/b.md", true)]);
        let got = told(&root, || {
            open_folder::rename(&root.join("P"), &root.join("Q")).unwrap();
        });
        let mut both = files;
        both.extend(of(&[
            ("Q/.hid", false),
            ("Q/a.md", false),
            ("Q/in/b.md", false),
        ]));
        assert_eq!(got, both);
        let trash = root.join(open_folder::OWN_TRASH).join("1");
        std::fs::create_dir_all(&trash).unwrap();
        let got = told(&root, || {
            open_folder::rename(&root.join("Q/a.md"), &trash.join("a.md")).unwrap();
        });
        assert_eq!(got, of(&[("Q/a.md", true)]));
    }

    #[test]
    fn a_staged_file_a_chat_note_and_a_file_outside_the_vault_are_not_told() {
        let (_d, root) = vault(&[("Plan.md", "p")]);
        let out = tempfile::tempdir().unwrap();
        let out = out.path().canonicalize().unwrap();
        let staged = root.join(vault_ops::temp_name());
        std::fs::write(&staged, "new").unwrap();
        let chat = ".writer/chats/2027-01-01-1000-c-00000000.md";
        let got = told(&root, || {
            open_folder::rename(&staged, &root.join("Plan.md")).unwrap();
            vault_ops::write_bytes_creating(&root.join(chat), b"chat").unwrap();
            vault_ops::write_bytes(&out.join("x.md"), b"x").unwrap();
        });
        assert_eq!(got, of(&[("Plan.md", true)]));
    }

    #[test]
    fn nothing_is_told_outside_the_work_or_after_it_panicked() {
        let (_d, root) = vault(&[]);
        let log: Rc<RefCell<usize>> = Rc::default();
        let heard = Rc::clone(&log);
        let work = std::panic::AssertUnwindSafe(|| {
            reported(&root, move |_| *heard.borrow_mut() += 1, || panic!("x"))
        });
        assert!(std::panic::catch_unwind(work).is_err());
        vault_ops::write_bytes(&root.join("a.md"), b"one").unwrap();
        assert_eq!(*log.borrow(), 0);
    }

    /// The places that give a file of an open folder its name or take it away, by the count of each.
    /// One that commits a change of a vault file calls this module first; the others say why not.
    #[test]
    fn every_place_that_commits_a_vault_change_tells_it() {
        const CHANGES: [&str; 6] = [
            "folder.rename(",
            "folder.remove_tree(",
            "folder.link(",
            "from.link(",
            "trash::delete(",
            "write_new(",
        ];
        const LISTED: &[(&str, usize, &str)] = &[
            ("open_folder.rs", 4, "tells"),
            ("commands/fs.rs", 2, "tells: the atomic write"),
            (
                "vault_ops.rs",
                6,
                "tells: the creates and the conditional removal",
            ),
            (
                "relocate/mod.rs",
                1,
                "a staged temporary file, named by `open_folder::rename`",
            ),
            (
                "attachments.rs",
                1,
                "the app's own paste and drop, no tool's",
            ),
            (
                "agent/memory.rs",
                1,
                "the agent's memory, which a turn never lists",
            ),
            (
                "git/lfs.rs",
                2,
                "a sync's own files, whose commit is the sync's",
            ),
        ];
        let mut found: Vec<(String, usize)> = crate::path_inventory_tests::live_code()
            .into_iter()
            .map(|(file, code)| {
                let lines = code.lines().filter(|l| !l.trim_start().starts_with("//"));
                let count = |l: &str| CHANGES.iter().map(|c| l.matches(c).count()).sum::<usize>();
                (file, lines.map(count).sum())
            })
            .filter(|(_, n)| *n > 0)
            .collect();
        found.sort();
        let mut listed: Vec<(String, usize)> = LISTED
            .iter()
            .map(|(file, n, _)| (file.to_string(), *n))
            .collect();
        listed.sort();
        assert_eq!(found, listed);
    }
}
