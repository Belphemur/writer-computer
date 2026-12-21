//! A synthetic vault repository with a history at chosen times, for the tests of the note
//! timestamps migration (never a real vault): commits are written as objects with the given
//! author and committer time, the working tree and the index follow, so the vault reads as clean.

use super::message::DEFAULT_TEMPLATE;
use super::message::{Change, Message};
use super::repo::{Entry, Mode, Repo, Sig, TreeEdit};
use super::{setup, SetupMode};
use std::path::Path;

pub(crate) struct Hist {
    pub dir: tempfile::TempDir,
    head: String,
}

impl Hist {
    /// A repository set up as Writer sets it up (the managed ignore block, one setup commit with
    /// the time of now), identity local to the repository.
    pub fn new() -> Hist {
        let dir = tempfile::tempdir().unwrap();
        Repo::init(dir.path()).unwrap();
        let cfg = dir.path().join(".git/config");
        let mut text = std::fs::read_to_string(&cfg).unwrap();
        text.push_str("[user]\n\tname = Ada Writer\n\temail = ada@example.test\n");
        std::fs::write(cfg, text).unwrap();
        setup(dir.path(), SetupMode::Existing, "Studio").unwrap();
        let head = Repo::open(dir.path())
            .unwrap()
            .unwrap()
            .head_id_string()
            .unwrap();
        Hist { dir, head }
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn repo(&self) -> Repo {
        Repo::open(self.root()).unwrap().unwrap()
    }

    /// A user commit at `secs` (committer time, UTC) writing `files` (`None` deletes), with the
    /// message of the changes it holds, trailers included.
    pub fn commit(&mut self, files: &[(&str, Option<&str>)], secs: i64) -> String {
        let changes: Vec<Change> = files
            .iter()
            .map(|(p, t)| match t {
                Some(_) => Change::Edit(p.to_string()),
                None => Change::Delete(p.to_string()),
            })
            .collect();
        let message = Message::user(
            &changes,
            DEFAULT_TEMPLATE,
            &super::template_ctx("Studio"),
            "Studio",
        );
        self.commit_as(files, secs, &message.render())
    }

    /// A commit that moves `from` to `to` (same text), as Writer records it: `Writer-Move`
    /// trailers. `also` are other notes the move rewrote.
    pub fn mv(&mut self, from: &str, to: &str, also: &[(&str, &str)], secs: i64) -> String {
        let text = std::fs::read_to_string(self.root().join(from)).unwrap();
        let mut files: Vec<(&str, Option<&str>)> = vec![(from, None), (to, Some(&text))];
        files.extend(also.iter().map(|(p, t)| (*p, Some(*t))));
        let mut changes = vec![Change::Move {
            from: from.to_string(),
            to: to.to_string(),
        }];
        changes.extend(also.iter().map(|(p, _)| Change::Edit(p.to_string())));
        let message = Message::user(
            &changes,
            DEFAULT_TEMPLATE,
            &super::template_ctx("Studio"),
            "Studio",
        );
        self.commit_as(&files, secs, &message.render())
    }

    /// Makes the history end here as a shallow clone's does: a commit holding the current tree
    /// whose parent is not in the repository. The commits made after it follow it.
    pub fn cut(&mut self, secs: i64) -> String {
        let repo = self.repo();
        let tree = repo.write_tree(Some(&self.head), &[]).unwrap();
        let sig = Sig {
            name: "Ada Writer".into(),
            email: "ada@example.test".into(),
            seconds: secs,
            offset: 0,
        };
        let missing = "1111111111111111111111111111111111111111".to_string();
        let id = repo
            .write_commit(None, &tree, &[missing], b"shallow boundary", &sig, &sig)
            .unwrap();
        repo.move_head(&id, Some(&self.head)).unwrap();
        self.head = id.clone();
        id
    }

    /// A commit with this exact message.
    pub fn commit_as(
        &mut self,
        files: &[(&str, Option<&str>)],
        secs: i64,
        message: &str,
    ) -> String {
        let id = Self::commit_over(self.dir.path(), &self.head, files, secs, message);
        self.head = id.clone();
        id
    }

    /// A commit with this exact message on top of `head` in the repository at `root`, moving the
    /// branch: what another program's commit is, for a test that makes one mid-run.
    pub fn commit_over(
        root: &Path,
        head: &str,
        files: &[(&str, Option<&str>)],
        secs: i64,
        message: &str,
    ) -> String {
        let repo = Repo::open(root).unwrap().unwrap();
        let mut edits = Vec::new();
        let mut paths = Vec::new();
        for (rel, text) in files {
            let abs = root.join(rel);
            paths.push(rel.to_string());
            match text {
                Some(t) => {
                    std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
                    std::fs::write(&abs, t).unwrap();
                    edits.push(TreeEdit::Upsert {
                        path: rel.to_string(),
                        entry: Entry {
                            id: repo.write_blob(t.as_bytes()).unwrap(),
                            mode: Mode::Blob,
                        },
                    });
                }
                None => {
                    let _ = std::fs::remove_file(&abs);
                    edits.push(TreeEdit::Remove {
                        path: rel.to_string(),
                    });
                }
            }
        }
        let tree = repo.write_tree(Some(head), &edits).unwrap();
        let sig = Sig {
            name: "Ada Writer".into(),
            email: "ada@example.test".into(),
            seconds: secs,
            offset: 0,
        };
        let id = repo
            .write_commit(
                None,
                &tree,
                std::slice::from_ref(&head.to_string()),
                message.as_bytes(),
                &sig,
                &sig,
            )
            .unwrap();
        repo.move_head(&id, Some(head)).unwrap();
        repo.refresh_index(&paths).unwrap();
        id
    }
}
