//! Inventory: the only code that renames a file on disk. A vault file or folder is renamed or
//! moved by `relocate::move_path` and nothing else (the sidebar, the Obsidian host's vault, a
//! chat's rename, a project's archive, `writer move`), so that every link to it is rewritten like
//! Obsidian's "Automatically update internal links". A new caller of `fs::rename` fails here until
//! it is listed with the reason no link can point at what it renames, or goes through `relocate`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// (file under `src-tauri/src` or `features/*/rust`, how many renames, why a bare rename is fine
/// there). The count is pinned: a second rename in a listed file fails too.
const ALLOWED: &[(&str, usize, &str)] = &[
    (
        "relocate/mod.rs",
        5,
        "THE move: `rename_atomic`, and the commit of staged referrers",
    ),
    (
        "commands/fs.rs",
        1,
        "atomic write: a temp file next to the target",
    ),
    (
        "open_folder.rs",
        3,
        "`Folder::rename` and `open_folder::rename` themselves, whose callers are counted where they call it",
    ),
    (
        "pysandbox/chat_tmp_files.rs",
        1,
        "atomic write of a file in a chat's temp storage, outside the vault",
    ),
    (
        "pysandbox/skill.rs",
        1,
        "a run's staged skill folder, moved out of the run's reach into its layers folder",
    ),
    (
        "pysandbox/layer.rs",
        1,
        "a run's own clone of the vault moves out of the run's folder; no vault note is renamed",
    ),
    (
        "dropped.rs",
        1,
        "a dropped file staged under a fresh name, never an existing note",
    ),
    (
        "commands/recents.rs",
        1,
        "atomic write of the app's own list",
    ),
    ("telemetry.rs", 1, "atomic write of the app's own file"),
    ("hotkeys.rs", 1, "app data (`hotkeys.json`)"),
    (
        "managed_skills/bundle_dir.rs",
        1,
        "the swap of the skill bundle in the app data dir (never a vault note)",
    ),
    (
        "managed_skills/user_dir.rs",
        1,
        "the swap of the user-skills folder in the app data dir (never a vault note)",
    ),
    (
        "skills_store.rs",
        1,
        "Move to .agents: a skill folder between two dot folders; links resolve by file name and no note links into a skill",
    ),
    (
        "features/gateway/rust/matrix/matrix_transport.rs",
        5,
        "the host-local Matrix store swap and rollback under <data-dir>/gateway/matrix on login (never a vault note)",
    ),
    ("plugins.rs", 1, "plugin install in the app's data dir"),
    (
        "plugin_home_files.rs",
        1,
        "atomic write of a plugin's home file",
    ),
    (
        "spellcheck/dictionaries.rs",
        1,
        "dictionary download in the app's data dir",
    ),
    (
        "pysandbox/run.rs",
        1,
        "the sandbox's environment folder in the app's data dir",
    ),
    (
        "pysandbox/envs.rs",
        1,
        "the sandbox's environment folder in the app's data dir",
    ),
    (
        "managed_skills/mod.rs",
        1,
        "atomic write of a managed skill file (never linked)",
    ),
    ("git/lfs.rs", 2, "atomic write of an LFS object"),
    (
        "control/pairing.rs",
        2,
        "claim/restore of the host's own control/pairing.json in its app data dir (never a vault note)",
    ),
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            if name != "tests" && name != "node_modules" {
                rust_files(&p, out);
            }
        } else if name.ends_with(".rs") && name != "tests.rs" && !name.ends_with("_tests.rs") {
            out.push(p);
        }
    }
}

/// Renames in `text`: `fs::rename(`, `renameat(`, `folder.rename(` and `open_folder::rename` (an
/// open folder's, `open_folder.rs`), and a bare call of `rename` (or an alias it was imported
/// as: `use std::fs::rename as mv`) in a file that imported it, however it is imported
/// (`use std::fs::rename`, `use std::{fs::rename, ..}`, `use std::fs::{.., rename}`). A bare call
/// follows whitespace, `=`, `{`, `(`, `;`, `,` or `!`, never `.`, `::` or `fn `. Comment lines
/// count for nothing.
fn renames_in(text: &str) -> usize {
    let code: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect();
    let mut n: usize = code
        .iter()
        .map(|l| {
            [
                "fs::rename(",
                "renameat(",
                "folder.rename(",
                "open_folder::rename",
            ]
            .iter()
            .map(|call| l.matches(call).count())
            .sum::<usize>()
        })
        .sum();
    let mut names: Vec<String> = Vec::new();
    for l in code
        .iter()
        .filter(|l| l.trim_start().starts_with("use std::"))
    {
        if let Some(at) = l.find("rename") {
            // `rename` must be the imported item (`fs::rename`, `{.., rename}`), not a prefix
            let rest = &l[at + "rename".len()..];
            if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
                continue;
            }
            names.push("rename".to_string());
            if let Some(alias) = rest.trim_start().strip_prefix("as ") {
                let alias: String = alias
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !alias.is_empty() {
                    names.push(alias);
                }
            }
        }
    }
    for name in names {
        let call = format!("{name}(");
        for l in code.iter().filter(|l| !l.trim_start().starts_with("use ")) {
            for (at, _) in l.match_indices(&call) {
                let before = &l[..at];
                let ok_before = match before.chars().last() {
                    None => true,
                    Some(c) => c.is_whitespace() || "={(;,!&|".contains(c),
                };
                if ok_before && !before.trim_end().ends_with("fn") {
                    n += 1;
                }
            }
        }
    }
    n
}

/// The lines of `path` before its test module, which may rename what it likes.
fn production_text(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap();
    match text.find("#[cfg(test)]\nmod tests {") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}

#[test]
fn only_relocate_renames_a_vault_file() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&manifest.join("src"), &mut files);
    for f in std::fs::read_dir(manifest.join("../features"))
        .unwrap()
        .flatten()
    {
        rust_files(&f.path().join("rust"), &mut files);
    }
    let mut found: BTreeMap<String, usize> = BTreeMap::new();
    for f in &files {
        let n = renames_in(&production_text(f));
        if n > 0 {
            let rel = f
                .strip_prefix(manifest.join("src"))
                .map(|r| r.to_string_lossy().into_owned())
                .unwrap_or_else(|_| {
                    f.strip_prefix(manifest.join("../features"))
                        .map(|r| format!("features/{}", r.to_string_lossy()))
                        .unwrap_or_else(|_| f.to_string_lossy().into_owned())
                });
            found.insert(rel, n);
        }
    }
    let allowed: Vec<&str> = ALLOWED.iter().map(|(f, _, _)| *f).collect();
    let unlisted: Vec<_> = found
        .keys()
        .filter(|f| !allowed.contains(&f.as_str()))
        .collect();
    assert!(
        unlisted.is_empty(),
        "these rename a file without `relocate::move_path` (a vault note must go through it; list \
         the file in ALLOWED only if no link can point at what it renames): {unlisted:?}"
    );
    let wrong_count: Vec<_> = ALLOWED
        .iter()
        .filter(|(f, n, _)| found.get(*f).is_some_and(|m| m != n))
        .map(|(f, n, _)| format!("{f}: pinned {n}, found {}", found[*f]))
        .collect();
    assert!(wrong_count.is_empty(), "{wrong_count:?}");
    let stale: Vec<_> = allowed
        .iter()
        .filter(|f| !found.contains_key(**f))
        .collect();
    assert!(
        stale.is_empty(),
        "no longer renames, drop from ALLOWED: {stale:?}"
    );
}

#[test]
fn a_bare_rename_after_a_use_is_counted_too() {
    let n = renames_in;
    assert_eq!(
        n("use std::fs::rename;\nfn f() { rename(a, b).unwrap(); }\n"),
        1
    );
    assert_eq!(
        n("use std::fs::{self, rename};\nlet _ = rename(a, b);\n"),
        1
    );
    assert_eq!(n("use std::{fs::rename, io};\nlet r = rename(a, b);\n"), 1);
    assert_eq!(
        n("use std::{self, fs::{rename, copy}};\nif x { rename(a, b) }\n"),
        1
    );
    assert_eq!(
        n("use std::fs::rename as mv;\nlet r = mv(a, b);\nmv(c, d);\n"),
        2
    );
    assert_eq!(n("use std::fs::rename;\nopt.map(|p| (rename(p, q)));\n"), 1);
    assert_eq!(n("fn f() { std::fs::rename(a, b) }\n"), 1);
    // not renames: methods, definitions, comments, other names, a prefix
    assert_eq!(n("fn rename(&self) {}\nlet x = y.rename(a);\n"), 0);
    assert_eq!(
        n("use std::fs::rename;\n// rename(a, b)\n/// = rename(a, b)\n"),
        0
    );
    assert_eq!(n("use std::fs::rename_all;\nlet x = rename(a, b);\n"), 0);
    assert_eq!(
        n("use std::fs::rename;\nlet x = self::rename(a, b);\nfn rename(a: A) {}\n"),
        0
    );
}
