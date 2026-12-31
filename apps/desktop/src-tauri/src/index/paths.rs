//! Where the index lives and which vault paths it covers.

use rusqlite::types::Value as SqlValue;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Release bundle identifier (`tauri.conf.json`). The `writer` CLI derives the
/// app data directory from it so it opens the same index files as the app. A
/// test asserts it equals the identifier in `tauri.conf.json`.
pub const RELEASE_IDENTIFIER: &str = "com.writer-computer";

/// Environment override for the app data directory (tests, sandboxes).
pub const INDEX_DIR_ENV: &str = "WRITER_INDEX_DIR";

/// `<app_data_dir>/index/<sha256(root)[0..16]>.sqlite3`. `canonical_root` must
/// already be canonical so the app and the CLI agree on the key.
pub fn index_db_path(app_data_dir: &Path, canonical_root: &Path) -> PathBuf {
    app_data_dir
        .join("index")
        .join(format!("{}.sqlite3", vault_key(canonical_root)))
}

/// The 16 hex digits that name one vault in the app data directory (`sha256(root)[0..8]`): the
/// key of every per-vault, per-device file kept there, so no two disagree on it.
pub fn vault_key(canonical_root: &Path) -> String {
    let digest = Sha256::digest(canonical_root.to_string_lossy().as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// `[folder + "/", folder + "0")` covers exactly the paths under `folder/` under SQLite's
/// byte-wise TEXT ordering ('0' follows '/'). `folder` has no trailing slash.
pub fn folder_range(folder: &str) -> (String, String) {
    (format!("{folder}/"), format!("{folder}0"))
}

/// The one SQL condition "this `files` path column is below `folder`" (any depth, the folder
/// itself and a lookalike such as `folder0` or `folder.md` not included): a bare condition and its
/// binds, for the caller to join with `AND`. `folder` has no trailing slash and is not empty.
pub fn under_folder_sql(col: &str, folder: &str) -> (String, Vec<SqlValue>) {
    let (lo, hi) = folder_range(folder);
    (
        format!("({col} >= ? AND {col} < ?)"),
        vec![lo.into(), hi.into()],
    )
}

/// The platform app data directory for `identifier`, mirroring Tauri's
/// `app_data_dir()` (`data_dir()/identifier`) without a Tauri handle.
pub fn platform_app_data_dir(identifier: &str) -> Result<PathBuf, String> {
    platform_dir_from(identifier, &|k| std::env::var_os(k))
}

fn platform_dir_from(
    identifier: &str,
    var: &dyn Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, String> {
    let var = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        var("HOME")
            .map(|h| h.join("Library").join("Application Support"))
            .ok_or("HOME is not set")?
    } else if cfg!(windows) {
        var("APPDATA").ok_or("APPDATA is not set")?
    } else {
        match var("XDG_DATA_HOME") {
            Some(x) => x,
            None => var("HOME")
                .map(|h| h.join(".local").join("share"))
                .ok_or("neither XDG_DATA_HOME nor HOME is set")?,
        }
    };
    Ok(base.join(identifier))
}

static APP_DATA_DIR: parking_lot::Mutex<Option<PathBuf>> = parking_lot::Mutex::new(None);

/// Remembers the app data directory an [`Index`](super::Index) was opened with, so code with no
/// handle to it (a write that records an exemption, `index::exempt`) finds the same database. The
/// CLI opens its index with its own resolution of the same directory, so it needs no call.
pub(crate) fn remember_app_data_dir(dir: &Path) {
    *APP_DATA_DIR.lock() = Some(dir.to_path_buf());
}

/// The app data directory of this process: the one an index was opened with, else the CLI's.
pub(crate) fn app_data_dir() -> Option<PathBuf> {
    APP_DATA_DIR
        .lock()
        .clone()
        .or_else(|| cli_app_data_dir().ok())
}

/// App data directory for the headless CLI: `WRITER_INDEX_DIR` if set, else the
/// release identifier's platform directory.
pub fn cli_app_data_dir() -> Result<PathBuf, String> {
    cli_app_data_dir_from(&|k| std::env::var_os(k))
}

/// [`cli_app_data_dir`] of a process whose environment is `var`.
pub(crate) fn cli_app_data_dir_from(
    var: &dyn Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, String> {
    if let Some(dir) = var(INDEX_DIR_ENV).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    platform_dir_from(RELEASE_IDENTIFIER, var)
}

/// Is this vault-relative path covered by the index? Everything except hidden
/// segments (which covers `.obsidian`, `.git`, `.DS_Store`), `node_modules` and the
/// ignored-folder list, with the two exceptions of the `skills` subtree of `.agents` / `.claude`
/// and the agent's chat notes (`.chats`, `.writer/chats`), both `code_files`'s. The entry may be
/// gone (an event for a deleted path), so a path that could be a folder on the way to chat notes
/// passes too.
pub fn is_indexable_rel(rel: &Path) -> bool {
    crate::code_files::with_policy(|p| crate::code_files::rel_is_indexed_with(p, rel, None))
}

/// Forward-slash relative path; `None` when the path is not valid UTF-8.
pub fn rel_to_string(rel: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for c in rel.components() {
        parts.push(c.as_os_str().to_str()?.to_string());
    }
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_path_is_hashed_and_outside_vault() {
        let p = index_db_path(Path::new("/data"), Path::new("/vault"));
        assert_eq!(p.parent().unwrap(), Path::new("/data/index"));
        let name = p.file_name().unwrap().to_str().unwrap();
        assert_eq!(name.len(), 16 + ".sqlite3".len());
        assert_ne!(p, index_db_path(Path::new("/data"), Path::new("/vault2")));
    }

    #[test]
    fn indexable_rules() {
        assert!(is_indexable_rel(Path::new("a/b.md")));
        assert!(!is_indexable_rel(Path::new(".obsidian/app.json")));
        assert!(!is_indexable_rel(Path::new("a/.git/x")));
        assert!(!is_indexable_rel(Path::new("a/node_modules/x.md")));
        // the chat notes of a project and of the vault are the one hidden exception
        assert!(is_indexable_rel(Path::new("Projects/Demo/.chats/x.md")));
        assert!(is_indexable_rel(Path::new(".chats/x.md")));
        assert!(is_indexable_rel(Path::new(".writer/chats/x.md")));
        assert!(!is_indexable_rel(Path::new("Projects/Demo/.chats/x.png")));
        assert!(!is_indexable_rel(Path::new(
            "Projects/Demo/.chats/assets/x.md"
        )));
        assert!(!is_indexable_rel(Path::new(".writer/config")));
        assert!(!is_indexable_rel(Path::new(".writer/other/x.md")));
        // never another dot folder: a chats folder inside one is not read
        assert!(!is_indexable_rel(Path::new(".git/.chats/x.md")));
        assert!(!is_indexable_rel(Path::new(".obsidian/.chats/x.md")));
        assert!(!is_indexable_rel(Path::new("a/.hidden/.chats/x.md")));
        assert!(!is_indexable_rel(Path::new("a/.hidden/x.md")));
    }

    #[test]
    fn identifier_matches_tauri_conf() {
        let conf = include_str!("../../tauri.conf.json");
        let v: serde_json::Value = serde_json::from_str(conf).unwrap();
        assert_eq!(v["identifier"], RELEASE_IDENTIFIER);
    }
}
