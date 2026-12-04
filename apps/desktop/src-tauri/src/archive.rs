//! The archive: the one rule for "is this vault path archived", shared by every search and
//! listing that leaves archived files out (`SPECs/search-spec.md` "Archive").
//!
//! The archive folder is the Agent setting `agent.projects-archive-folder`, but core never asks
//! for it by name: the Agent feature answers [`crate::features::Feature::search_exclusion`] and
//! `features::search_exclusion_*` hands the app and the `writer` CLI the folder (none while the
//! feature is off). Archived files stay in the index, so links, backlinks, Bases, tags and the
//! graph still reach them; only searches ask this rule, at query time, so a change of the setting
//! changes the next result with no reindex. The rule has three forms of one fact, kept side by
//! side so they cannot drift: [`is_archived`] for in-memory rows (the name search),
//! [`not_archived_sql`] for the index's queries, and [`folder`] which turns the setting's raw
//! value into the folder. [`scoped`] lifts the filter when the caller scoped the search to the
//! archive itself. Tauri-free.

use crate::agent::project;
use crate::index::paths::under_folder_sql;
use rusqlite::types::Value as SqlValue;
use std::path::Path;

/// The archive folder for the setting's raw value (blank or absent: the default folder),
/// vault-relative and confined to the vault, or `None` for a value the settings refuse (outside
/// the vault, hidden) or a folder that cannot be resolved: nothing is archived then. A folder that
/// does not exist yet is fine. The path takes the case the disk has when the volume ignores case
/// (the index holds paths as the disk spells them). Callers reach it through the Agent
/// feature's [`crate::features::Feature::search_exclusion`], never directly.
pub fn folder(root: &Path, setting: Option<&str>) -> Option<String> {
    match project::archive_folder(root, setting) {
        Ok(f) => Some(f),
        Err(project::ProjectError::Io(_)) => {
            // no path or message: either could name the vault
            log::warn!("archive folder could not be resolved; searching every file");
            None
        }
        Err(_) => None,
    }
}

/// `rel` (vault-relative, forward slashes) is the archive `folder` or inside it. With no folder
/// nothing is archived.
pub fn is_archived(rel: &str, folder: Option<&str>) -> bool {
    folder.is_some_and(|f| within(rel, f))
}

/// `rel` is `folder` or inside it. The one definition of "inside a folder" for archives
/// (`agent::project` uses it too).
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
        assert_eq!(folder(&root, None).as_deref(), Some("Archive/Projects"));
        assert_eq!(
            folder(&root, Some("  ")).as_deref(),
            Some("Archive/Projects")
        );
        assert_eq!(folder(&root, Some("Old/")).as_deref(), Some("Old"));
        assert_eq!(folder(&root, Some("../out")), None);
        // a hidden folder is refused, so nothing is archived
        assert_eq!(folder(&root, Some(".hidden/Archive")), None);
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
