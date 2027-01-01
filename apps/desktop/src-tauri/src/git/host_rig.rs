//! A vault a headless host serves, for the tests of its repository: a temporary vault, the host's data
//! dir beside it, a folder that is in neither, and this thread as a host's.

use super::location::{decide, of, serve, Decided};
use super::message::{Change, Message, TemplateCtx, DEFAULT_TEMPLATE};
use super::repo::Repo;
use super::{config_write, test_child};
use crate::features::HostGuard;
use std::path::{Path, PathBuf};

pub(crate) const SENTINEL: &str = "sentinel-Tb48";

/// A served vault, its host's data dir and what is in neither.
pub(crate) struct Rig {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub data: PathBuf,
    pub outside: PathBuf,
    _host: HostGuard,
}

impl Rig {
    pub fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let [root, data, outside] = ["vault", "data", "outside"].map(|n| base.join(n));
        for d in [&root, &data, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(outside.join("key.md"), SENTINEL).unwrap();
        serve(&root, &data);
        Rig {
            _dir: dir,
            root,
            data,
            outside,
            _host: HostGuard::host(),
        }
    }

    pub fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The private repository with a name for its commits.
    pub fn init(&self) -> Repo {
        assert_eq!(decide(&self.root).unwrap(), Decided::Private);
        Repo::init(&self.root).unwrap();
        let entry = |key, value| config_write::Entry {
            section: "user",
            subsection: None,
            key,
            value,
        };
        config_write::set_local(
            &self.root,
            &[entry("name", "Ada"), entry("email", "ada@example.test")],
        )
        .unwrap();
        self.repo()
    }

    pub fn repo(&self) -> Repo {
        Repo::open(&self.root).unwrap().unwrap()
    }

    pub fn commit(&self) -> Option<String> {
        let repo = self.repo();
        let changes = repo.changes().unwrap();
        if changes.is_empty() {
            return None;
        }
        let ctx = TemplateCtx {
            date: "2026-01-02".into(),
            hostname: "Server".into(),
        };
        let message = Message::user(&changes, DEFAULT_TEMPLATE, &ctx, "Server");
        Some(repo.commit(&changes, &message).unwrap())
    }

    pub fn git_dir(&self) -> PathBuf {
        of(&self.root).git_dir
    }

    pub fn git(&self, args: &[&str]) -> String {
        let home = tempfile::tempdir().unwrap();
        let mut all = vec!["--git-dir", self.git_dir().to_str().unwrap()]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        all.extend(args.iter().map(|a| a.to_string()));
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        test_child::git(&test_child::env(home.path(), &[]), &self.data, &all)
    }

    /// Every object the repository holds, as git prints it.
    pub fn objects(&self) -> String {
        self.git(&["cat-file", "--batch-all-objects", "--batch"])
    }

    pub fn tree(&self) -> Vec<String> {
        self.git(&["ls-tree", "-r", "--name-only", "HEAD"])
            .lines()
            .map(String::from)
            .collect()
    }
}

pub(crate) fn paths(changes: &[Change]) -> Vec<&str> {
    changes.iter().map(|c| c.path()).collect()
}

/// Every file and link below `dir`, with its bytes or where it leads, and when it changed.
pub(crate) fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        let bytes = if meta.is_dir() {
            out.extend(snapshot(&path));
            Vec::new()
        } else if meta.is_symlink() {
            let to = std::fs::read_link(&path).unwrap();
            to.to_string_lossy().into_owned().into_bytes()
        } else if meta.is_file() {
            std::fs::read(&path).unwrap()
        } else {
            Vec::new() // the socket of the agents' tools
        };
        out.push((path, bytes, meta.modified().unwrap()));
    }
    out.sort();
    out
}
