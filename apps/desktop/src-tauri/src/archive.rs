//! The archive: the one rule for "is this vault path archived", shared by every search and
//! listing that leaves archived files out (`SPECs/search-spec.md` "Archive").
//!
//! The archive folder is the core setting `files.archive-folder` (Files & vault, default
//! `Archive`); it holds archived notes and, under `Projects/`, archived agent projects. It is
//! left out whether the Agent feature is on or off. Archived files stay in the index, so links,
//! backlinks, Bases, tags and the graph still reach them; only searches ask this rule, at query
//! time, so a change of the setting changes the next result with no reindex. The rule has three
//! forms of one fact, kept side by side so they cannot drift: [`is_archived`] for in-memory rows
//! (the name search), [`not_archived_sql`] for the index's queries, and [`folder`] which turns
//! the setting's raw value into the folder ([`resolve`] is the same with the reason it refused).
//! [`scoped`] lifts the filter when the caller scoped the search to the archive itself.
//! Tauri-free; the window's setting is read by `commands::archive`, the CLI's by [`cli_setting`].

use crate::index::paths::under_folder_sql;
use crate::vault_ops::{self, VaultOpError};
use rusqlite::types::Value as SqlValue;
use std::path::Path;

/// The setting that names the archive folder (blank: [`DEFAULT_FOLDER`]).
pub const SETTING_FOLDER: &str = "files.archive-folder";
pub const DEFAULT_FOLDER: &str = "Archive";

/// The archive folder for the setting's raw value (blank or absent: the default), confined to the
/// vault and never hidden. Returns its vault-relative path; the folder need not exist yet. The
/// path takes the case the disk has when the volume ignores case (the index holds paths as the
/// disk spells them).
pub fn resolve(root: &Path, setting: Option<&str>) -> Result<String, VaultOpError> {
    let rel = vault_ops::confine(&root.canonicalize()?, normalized(setting))?.rel;
    if vault_ops::has_hidden_segment(&rel) {
        return Err(VaultOpError::Invalid(format!(
            "{rel} is a hidden folder; the archive lives in a visible vault folder"
        )));
    }
    Ok(rel)
}

/// [`resolve`] for a search: `None` for a value `resolve` refuses (outside the vault, hidden) or
/// a folder that cannot be resolved, so nothing is archived then. The refusal is logged once per
/// distinct value (a search asks at every keystroke), never with the value or a path.
pub fn folder(root: &Path, setting: Option<&str>) -> Option<String> {
    let refused = |msg: &str| {
        if first_refusal(setting) {
            log::warn!("{msg}");
        }
        None
    };
    match resolve(root, setting) {
        Ok(f) => Some(f),
        // no path or message: either could name the vault
        Err(VaultOpError::Io(_)) => {
            refused("archive folder could not be resolved; searching every file")
        }
        Err(_) => refused(
            "archive folder setting is not a visible folder of the vault; nothing is archived",
        ),
    }
}

/// True when `setting` is not the value refused last (kept in memory only: the last one, so a
/// search that asks at every keystroke logs once and the memory stays one string). Keyed on the
/// value [`resolve`] reads: trimmed, without the trailing `/`.
fn first_refusal(setting: Option<&str>) -> bool {
    static LAST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let key = normalized(setting).to_string();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_deref() == Some(key.as_str()) {
        return false;
    }
    *last = Some(key);
    true
}

/// The setting as `resolve` reads it: trimmed, without a trailing `/`, blank meaning the default.
fn normalized(setting: Option<&str>) -> &str {
    setting
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_FOLDER)
}

/// The setting as the global `config` file in `data_dir` holds it: what the `writer` CLI has
/// (it has no settings layer). None: absent, or no data dir.
pub fn cli_setting(data_dir: Option<&Path>) -> Option<String> {
    data_dir.and_then(|d| crate::config::read_global_string(d, SETTING_FOLDER))
}

/// `rel` (vault-relative, forward slashes) is the archive `folder` or inside it. With no folder
/// nothing is archived.
pub fn is_archived(rel: &str, folder: Option<&str>) -> bool {
    folder.is_some_and(|f| within(rel, f))
}

/// `rel` is `folder` or inside it. The one definition of "inside a folder" for vault paths:
/// archives, `agent::project`, the linked skill folders (`pysandbox::skill::LinkedSkills`) and a
/// skill run's own folder (the skills feature's `files=` rule).
pub fn within(rel: &str, folder: &str) -> bool {
    rel == folder || rel.strip_prefix(folder).is_some_and(|r| r.starts_with('/'))
}

/// The filter a search applies: `exclude` (the archive folder), unless the caller's explicit
/// scope (`folder=`, `path=`) is the archive folder or inside it. Searching inside an archived
/// project is a choice, not a leak: it finds what is there.
pub fn scoped(exclude: Option<String>, scope: Option<&str>) -> Option<String> {
    let scope = scope.map(|s| s.trim().trim_matches('/'));
    match (&exclude, scope) {
        (Some(f), Some(s)) if within(s, f) => None,
        _ => exclude,
    }
}

/// The SQL form of `!is_archived(col, folder)`: a ` AND ...` fragment and its arguments, empty
/// when nothing is archived. `col` is a `files` path column (`f.path`).
pub fn not_archived_sql(col: &str, folder: Option<&str>) -> (String, Vec<SqlValue>) {
    match folder {
        None => (String::new(), Vec::new()),
        Some(f) => {
            let (under, mut binds) = under_folder_sql(col, f);
            binds.insert(0, f.to_string().into());
            (format!(" AND NOT ({col} = ? OR {under})"), binds)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_and_everything_under_it_is_archived_and_a_lookalike_is_not() {
        let f = Some("Archive/Projects");
        assert!(is_archived("Archive/Projects", f));
        assert!(is_archived("Archive/Projects/X/project.md", f));
        assert!(!is_archived("Archive/Projects 2/a.md", f));
        assert!(!is_archived("Archive/a.md", f));
        assert!(!is_archived("Archive/Projects/a.md", None));
    }

    #[test]
    fn the_sql_form_agrees_with_the_rust_form() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute("CREATE TABLE files (path TEXT)", []).unwrap();
        let paths = [
            "Archive/Projects",
            "Archive/Projects/a.md",
            "Archive/Projects/deep/b.md",
            "Archive/Projects 2/a.md",
            "Archive/Projects0",
            "Archive/Projects.md",
            "Archive/Projectsx.md",
            "Archive/a.md",
            "Notes/a.md",
            "a.md",
        ];
        for p in paths {
            c.execute("INSERT INTO files VALUES (?1)", [p]).unwrap();
        }
        let f = "Archive/Projects";
        let (sql, args) = not_archived_sql("path", Some(f));
        let mut st = c
            .prepare(&format!(
                "SELECT path FROM files WHERE 1=1{sql} ORDER BY path"
            ))
            .unwrap();
        let kept: Vec<String> = st
            .query_map(rusqlite::params_from_iter(args.iter()), |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut want: Vec<String> = paths
            .iter()
            .filter(|p| !is_archived(p, Some(f)))
            .map(|p| p.to_string())
            .collect();
        want.sort();
        assert_eq!(kept, want);
        assert!(kept.contains(&"Archive/Projects0".to_string()));
        assert!(kept.contains(&"Archive/Projects.md".to_string()));
        assert_eq!(not_archived_sql("path", None).0, "");
    }

    #[test]
    fn a_scope_inside_the_archive_lifts_the_filter_and_any_other_keeps_it() {
        let f = || Some("Archive/Projects".to_string());
        assert_eq!(scoped(f(), None), f());
        assert_eq!(scoped(f(), Some("Notes")), f());
        assert_eq!(scoped(f(), Some("Archive")), f());
        assert_eq!(scoped(f(), Some("Archive/Projects 2")), f());
        assert_eq!(scoped(f(), Some("Archive/Projects")), None);
        assert_eq!(scoped(f(), Some("Archive/Projects/Demo/")), None);
        assert_eq!(scoped(f(), Some("/Archive/Projects/Demo")), None);
        assert_eq!(scoped(None, Some("Archive/Projects")), None);
    }

    #[test]
    fn blank_is_the_default_and_a_refused_setting_archives_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        assert_eq!(folder(&root, None).as_deref(), Some("Archive"));
        assert_eq!(folder(&root, Some("  ")).as_deref(), Some("Archive"));
        assert_eq!(folder(&root, Some("Old/")).as_deref(), Some("Old"));
        assert_eq!(folder(&root, Some("../out")), None);
        // a hidden folder is refused, so nothing is archived
        assert_eq!(folder(&root, Some(".hidden/Archive")), None);
        assert_eq!(folder(&root, Some("A/node_modules")), None);
        for bad in ["../out", ".hidden/x", "A/.obsidian", "A/../../out"] {
            assert!(
                matches!(resolve(&root, Some(bad)), Err(VaultOpError::Invalid(_))),
                "{bad}"
            );
        }
        assert!(resolve(&root, Some(root.parent().unwrap().to_str().unwrap())).is_err());
    }

    #[test]
    fn a_refused_value_is_reported_once_however_often_it_is_asked() {
        // distinct to this test: the record is process-wide
        let v = Some("../refused-once-test");
        assert!(first_refusal(v));
        assert!(!first_refusal(v));
        // the same value as `resolve` reads it: spaces and a trailing slash do not make a new one
        assert!(!first_refusal(Some("  ../refused-once-test/ ")));
        // only the last one is kept: another value is new, and the first is new again after it
        assert!(first_refusal(Some("../another-refused-test")));
        assert!(first_refusal(v));
    }

    #[test]
    fn a_setting_in_another_case_takes_the_disks_case_when_the_volume_ignores_case() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Shelf/Done")).unwrap();
        let insensitive = root.join("shelf").is_dir();
        let got = folder(&root, Some("shelf/DONE"));
        if insensitive {
            assert_eq!(got.as_deref(), Some("Shelf/Done"));
        } else {
            // a case-sensitive volume: another folder, as typed
            assert_eq!(got.as_deref(), Some("shelf/DONE"));
        }
    }
}
