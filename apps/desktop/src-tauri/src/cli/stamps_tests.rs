//! `timestamps:migrate` against synthetic vaults in temp dirs: plain folders and repositories
//! whose history is written at chosen times (`git::testkit`). Never a real vault.

use super::*;
use crate::cli::{execute, Env, EXIT_OK};
use crate::git::testkit::Hist;
use crate::git::Repo;
use crate::note_stamp::format_instant;
use std::collections::BTreeMap;
use std::path::PathBuf;
use tempfile::TempDir;

const T1: i64 = 1_700_000_000;
const DAY: i64 = 86_400;

fn iso(secs: i64) -> String {
    format_instant(secs * 1000)
}

/// The vault and the app data folder of one test.
struct W {
    root: PathBuf,
    data: TempDir,
    /// Does the Git feature answer that versions are saved (what the real answer says of a vault
    /// that is set up, not paused, with the feature on)?
    versions: bool,
}

/// The Git feature's answer, as a test gives it (the feature's own is tested in its folder).
fn versions_where_set_up(_: &Ctx, root: &Path) -> Result<Option<crate::git::Lfs>, CliError> {
    Ok((git::is_set_up(root) && !git::state::paused(root)).then_some(crate::git::Lfs::OFF))
}

impl W {
    /// A vault: a folder with `.obsidian`, the mark `apply` asks for.
    fn at(root: &Path) -> W {
        std::fs::create_dir_all(root.join(".obsidian")).unwrap();
        W::bare(root)
    }

    /// A folder with no mark of a vault.
    fn bare(root: &Path) -> W {
        W {
            root: root.canonicalize().unwrap(),
            data: TempDir::new().unwrap(),
            versions: true,
        }
    }

    fn plain() -> (TempDir, W) {
        let dir = TempDir::new().unwrap();
        let w = W::at(dir.path());
        (dir, w)
    }

    fn env(&self) -> Env {
        Env::for_tests(Some(self.data.path().to_path_buf()))
    }

    fn run(&self, line: &[&str]) -> crate::cli::Outcome {
        let argv: Vec<String> = std::iter::once("timestamps:migrate")
            .chain(line.iter().copied())
            .map(str::to_string)
            .collect();
        self.run_with(&argv, &self.env())
    }

    fn run_with(&self, argv: &[String], env: &Env) -> crate::cli::Outcome {
        versions::provide_for_this_thread(self.versions.then_some(versions_where_set_up as _));
        execute(argv, &self.root, env)
    }

    fn ok(&self, line: &[&str]) -> String {
        let o = self.run(line);
        assert_eq!(o.code, EXIT_OK, "{line:?}: {}", o.stderr);
        o.stdout
    }

    fn json(&self, line: &[&str]) -> serde_json::Value {
        let mut args = line.to_vec();
        args.push("format=json");
        serde_json::from_str(&self.ok(&args)).unwrap()
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root.join(rel)).unwrap()
    }

    /// Every file of the vault but `.git`, by path.
    fn tree(&self) -> BTreeMap<String, Vec<u8>> {
        fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.file_name().is_some_and(|n| n == ".git") {
                    continue;
                }
                if p.is_dir() {
                    walk(&p, base, out);
                } else {
                    let rel = p.strip_prefix(base).unwrap().to_string_lossy().into_owned();
                    out.insert(rel, std::fs::read(&p).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.root, &self.root, &mut out);
        out
    }

    fn set_mtime(&self, rel: &str, secs: i64) {
        let f = std::fs::File::options()
            .write(true)
            .open(self.root.join(rel))
            .unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs as u64))
            .unwrap();
    }

    /// The values a note holds now.
    fn stamps(&self, rel: &str) -> (Option<String>, Option<String>) {
        let props = crate::index::patch::read_properties(&self.read(rel)).unwrap();
        let get = |k: &str| {
            props
                .iter()
                .find(|p| p.name == k)
                .and_then(|p| p.value.as_str().map(str::to_string))
        };
        (get("created_at"), get("updated_at"))
    }
}

/// A repository with a small history: `a.md` (created T1, edited T1+DAY, its keys only moved at
/// T1+3 DAY), `b.md` (created T1+DAY, moved from `old/b.md` at T1+4 DAY).
fn history() -> Hist {
    let mut h = Hist::new();
    h.commit(&[("a.md", Some("# A\none\n"))], T1);
    h.commit(
        &[
            ("a.md", Some("# A\none\ntwo\n")),
            ("old/b.md", Some("# B\nthe first distinctive line\nthe second distinctive line\nthe third distinctive line\n")),
        ],
        T1 + DAY,
    );
    h.commit(&[("c.md", Some("# C\n"))], T1 + 2 * DAY);
    h.commit(
        &[(
            "a.md",
            Some("---\nupdated_at: 2024-02-02T00:00:00Z\n---\n# A\none\ntwo\n"),
        )],
        T1 + 3 * DAY,
    );
    h.mv("old/b.md", "b.md", &[], T1 + 4 * DAY);
    h
}

// ---- the dry run ------------------------------------------------------------------------------

#[test]
fn a_dry_run_writes_nothing_and_says_what_it_would() {
    let h = history();
    let w = W::at(h.root());
    let (tree, head) = (w.tree(), h.repo().head_id_string());
    // the whole vault is one pass over the history, whatever the number of notes
    crate::git::note_history::PASSES.with(|p| p.set(0));
    let out = w.ok(&[]);
    assert_eq!(crate::git::note_history::PASSES.with(|p| p.get()), 1);
    assert!(out.contains("dry run"), "{out}");
    assert!(out.contains("would write: 3"), "{out}");
    // per note: path, old and new value, source
    let a = out.lines().find(|l| l.starts_with("a.md")).unwrap();
    assert!(
        a.contains(&format!("created_at: none -> {} (history)", iso(T1)))
            && a.contains("updated_at: kept"),
        "{a}"
    );
    let c = out.lines().find(|l| l.starts_with("c.md")).unwrap();
    assert!(
        c.contains(&format!(
            "updated_at: none -> {} (history)",
            iso(T1 + 2 * DAY)
        )),
        "{c}"
    );
    assert_eq!(w.tree(), tree, "no file changed");
    assert_eq!(h.repo().head_id_string(), head, "no commit was made");
    assert!(h.repo().changes().unwrap().is_empty());
}

#[test]
fn the_values_come_from_the_history() {
    let h = history();
    let w = W::at(h.root());
    let j = w.json(&[]);
    let note = |p: &str| {
        j["notes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["path"] == p)
            .unwrap()
            .clone()
    };
    // a.md: first commit T1, last content commit T1+DAY (the keys-only commit does not count)
    assert_eq!(note("a.md")["createdAt"]["new"], iso(T1));
    assert_eq!(note("a.md")["createdAt"]["source"], "history");
    // the stored updated_at of a.md is an exact instant: kept, whatever the history says
    assert_eq!(note("a.md")["updatedAt"]["kept"], true);
    assert_eq!(note("a.md")["updatedAt"]["new"], "2024-02-02T00:00:00Z");
    // b.md: created when it was added as old/b.md, updated by that add (the move is no content)
    assert_eq!(note("b.md")["createdAt"]["new"], iso(T1 + DAY));
    assert_eq!(note("b.md")["updatedAt"]["new"], iso(T1 + DAY));
    assert_eq!(note("c.md")["updatedAt"]["new"], iso(T1 + 2 * DAY));
    assert_eq!(j["counts"]["write"], 3);
    assert_eq!(j["applied"], false);
    assert_eq!(j["repository"]["present"], true);
    assert_eq!(j["repository"]["live"], true);
    assert_eq!(j["repository"]["incomplete"], false);
}

#[test]
fn the_vault_switch_is_said() {
    let (_d, w) = W::plain();
    w.write("a.md", "# A\n");
    // on by default: a vault that stored nothing keeps them
    assert!(w.ok(&[]).contains("vault keeps the keys: yes"));
    assert_eq!(w.json(&[])["keepsKeys"], true);
    w.write(".writer/config", "workspace.note-timestamps = false\n");
    assert!(w.ok(&[]).contains("vault keeps the keys: no"));
    assert_eq!(w.json(&[])["keepsKeys"], false);
}

// ---- no history ---------------------------------------------------------------------------------

#[test]
fn without_history_the_stored_value_then_the_file_times_are_used() {
    let (_d, w) = W::plain();
    // a legacy date-only value, a stored exact instant, and a note that says nothing
    w.write("legacy.md", "---\nupdated_at: 2024-05-01\n---\n# L\n");
    w.write(
        "exact.md",
        "---\ncreated_at: 2020-01-01T00:00:00Z\nupdated_at: 2021-01-01T00:00:00Z\n---\n# E\n",
    );
    w.write("bare.md", "# B\n");
    // the file time of `legacy.md` is on the stored day: used (it is a file time, said so)
    w.set_mtime("legacy.md", 1_714_560_000 + 3600); // 2024-05-01T10:00:00Z
    w.set_mtime("bare.md", T1);
    w.set_mtime("exact.md", T1);
    let j = w.json(&[]);
    let note = |p: &str| {
        j["notes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["path"] == p)
            .unwrap()
            .clone()
    };
    assert_eq!(
        note("legacy.md")["updatedAt"]["new"],
        iso(1_714_560_000 + 3600)
    );
    assert_eq!(note("legacy.md")["updatedAt"]["source"], "file time");
    assert_eq!(note("legacy.md")["updatedAt"]["old"], "2024-05-01");
    assert_eq!(note("bare.md")["updatedAt"]["new"], iso(T1));
    assert_eq!(note("bare.md")["updatedAt"]["source"], "file time");
    // created is never after updated, whatever the platform says of the birth time
    for n in j["notes"].as_array().unwrap() {
        assert!(n["createdAt"]["new"].as_str() <= n["updatedAt"]["new"].as_str());
    }
    // nothing to write for the note that already has both exact values
    assert!(j["notes"]
        .as_array()
        .unwrap()
        .iter()
        .all(|n| n["path"] != "exact.md"));
    assert_eq!(j["counts"]["unchanged"], 1);
    assert_eq!(j["repository"]["present"], false);
}

#[test]
fn a_legacy_date_with_no_history_on_its_day_is_local_midnight() {
    let (_d, w) = W::plain();
    w.write(
        "legacy.md",
        "---\nupdated_at: 2024-05-01\ncreated_at: 2024-04-01\n---\n# L\n",
    );
    w.set_mtime("legacy.md", T1); // another day
    w.ok(&["apply"]);
    let (created, updated) = w.stamps("legacy.md");
    assert_eq!(updated.as_deref(), Some("2024-05-01T00:00:00Z"));
    assert_eq!(created.as_deref(), Some("2024-04-01T00:00:00Z"));
}

// ---- apply -------------------------------------------------------------------------------------

#[test]
fn apply_makes_one_version_and_never_uses_its_own_time() {
    let h = history();
    let w = W::at(h.root());
    let before = h.repo().head_id_string().unwrap();
    let started = crate::index::now_ms();
    let out = w.ok(&["apply"]);
    assert!(out.contains("written: 3"), "{out}");
    assert!(out.contains("saved a version"), "{out}");
    // the notes
    assert_eq!(
        w.stamps("a.md"),
        (Some(iso(T1)), Some("2024-02-02T00:00:00Z".to_string()))
    );
    assert_eq!(w.stamps("b.md"), (Some(iso(T1 + DAY)), Some(iso(T1 + DAY))));
    assert_eq!(
        w.stamps("c.md"),
        (Some(iso(T1 + 2 * DAY)), Some(iso(T1 + 2 * DAY)))
    );
    for rel in ["a.md", "b.md", "c.md"] {
        let updated = w.stamps(rel).1.unwrap();
        let at = crate::note_stamp::parse_stored(&updated, None).unwrap();
        assert!(
            at < started - DAY * 1000,
            "{rel}: {updated} is the migration's time"
        );
    }
    // one commit on top of the old head, holding those notes and nothing else
    let repo = h.repo();
    let log = repo.log(None, 3).unwrap();
    assert_eq!(log[1].id, before, "exactly one commit");
    assert_eq!(log[0].message.ty, Some(crate::git::message::Type::Chore));
    assert!(log[0]
        .message
        .subject
        .starts_with("add created_at and updated_at to 3 notes"));
    let mut files: Vec<String> = repo
        .tree_changes(Some(&before), Some(&log[0].id))
        .unwrap()
        .into_iter()
        .map(|c| c.path)
        .collect();
    files.sort();
    assert_eq!(files, ["a.md", "b.md", "c.md"]);
    assert!(repo.changes().unwrap().is_empty(), "the vault is clean");
}

#[test]
fn a_second_run_has_nothing_to_do() {
    let h = history();
    let w = W::at(h.root());
    w.ok(&["apply"]);
    let (tree, head) = (w.tree(), h.repo().head_id_string());
    let out = w.ok(&["apply"]);
    assert!(
        out.contains("written: 0") && out.contains("nothing to do"),
        "{out}"
    );
    let j = w.json(&["apply"]);
    assert_eq!(j["counts"]["write"], 0);
    assert_eq!(j["counts"]["unchanged"], 3);
    assert_eq!(w.tree(), tree);
    assert_eq!(h.repo().head_id_string(), head, "no second commit");
}

#[test]
fn what_the_note_says_otherwise_is_not_touched_by_a_byte() {
    let (_d, w) = W::plain();
    let crlf = "---\r\ntitle: T\r\n---\r\nBody\r\nmore\r\n";
    let bom = "\u{feff}---\ntitle: T\n---\nBody\n";
    let none = "# No front matter\n\ntext\n";
    w.write("crlf.md", crlf);
    w.write("bom.md", bom);
    w.write("none.md", none);
    w.ok(&["apply"]);
    let hash = |t: &str| crate::note_stamp::stamp_hash(t);
    assert!(
        w.read("crlf.md").contains("\r\nupdated_at:")
            && !w.read("crlf.md").replace("\r\n", "").contains('\n')
    );
    assert_eq!(hash(&w.read("crlf.md")), hash(crlf));
    assert!(w.read("bom.md").starts_with("\u{feff}---\n"));
    assert_eq!(hash(&w.read("bom.md")), hash(bom));
    // a note with no front matter gets a block of only the two keys, and hashes as it did
    assert!(w.read("none.md").starts_with("---\ncreated_at: "));
    assert_eq!(w.read("none.md").matches("_at:").count(), 2);
    assert!(w
        .read("none.md")
        .ends_with("---\n# No front matter\n\ntext\n"));
    assert_eq!(hash(&w.read("none.md")), hash(none));
}

#[test]
fn only_eligible_notes_are_touched() {
    let (_d, w) = W::plain();
    for rel in [
        ".obsidian/n.md",
        ".claude/skills/s/SKILL.md",
        ".agents/skills/s/SKILL.md",
        "proj/.claude/agents/a.md",
        "drawing.excalidraw.md",
        "readme.txt",
        "t.base",
        "img.png",
    ] {
        w.write(rel, "# x\n");
    }
    w.write("note.md", "# N\n");
    let tree = w.tree();
    w.ok(&["apply"]);
    let after = w.tree();
    for (rel, bytes) in &tree {
        if rel != "note.md" {
            assert_eq!(&after[rel], bytes, "{rel} must not change");
        }
    }
    assert_ne!(after["note.md"], tree["note.md"]);
}

// ---- notes that are skipped ------------------------------------------------------------------

#[test]
fn notes_that_cannot_be_patched_or_written_are_skipped_with_the_reason() {
    let (_d, w) = W::plain();
    w.write("ok.md", "# Ok\n");
    w.write("open.md", "---\ntitle: never closes\nbody\n");
    w.write(
        "twice.md",
        "---\nupdated_at: 2024-01-01T00:00:00Z\nupdated_at: 2024-01-02T00:00:00Z\n---\nx\n",
    );
    w.write("bad.md", "---\ntitle: [oops\n---\nx\n");
    w.write("ro.md", "# Read only\n");
    let mut perms = std::fs::metadata(w.root.join("ro.md"))
        .unwrap()
        .permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(w.root.join("ro.md"), perms).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(w.root.join("ok.md"), w.root.join("link.md")).unwrap();
    }
    std::fs::write(w.root.join("latin1.md"), [0x23, 0x20, 0xe9, 0x0a]).unwrap();
    w.write("conflicted.md", "# C\n");
    note_stamp::provide_conflicts(Some(crate::git::conflicts::paths));
    crate::git::conflicts::write(
        &w.root,
        &crate::git::conflicts::Book {
            files: vec![crate::git::conflicts::Record {
                path: "conflicted.md".into(),
                hunks: 1,
                properties: vec![],
                base: None,
                theirs_path: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let tree = w.tree();
    let j = w.json(&["apply"]);
    let reasons: BTreeMap<String, String> = j["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["path"].as_str().unwrap().to_string(),
                s["reason"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(reasons["open.md"], "unpatchable");
    assert_eq!(reasons["twice.md"], "unpatchable");
    assert_eq!(reasons["bad.md"], "unpatchable");
    assert_eq!(reasons["ro.md"], "read-only");
    assert_eq!(reasons["latin1.md"], "not-utf8");
    assert_eq!(reasons["conflicted.md"], "conflicted");
    #[cfg(unix)]
    assert_eq!(reasons["link.md"], "symlink");
    // none of them was changed; the good note was
    let after = w.tree();
    for rel in reasons.keys().filter(|r| *r != "link.md") {
        assert_eq!(tree[rel], after[rel], "{rel}");
    }
    assert!(w.read("ok.md").starts_with("---\n"));
    assert_eq!(j["counts"]["write"], 1);
    // the text output lists them with the reason
    let out = w.ok(&[]);
    assert!(
        out.contains("skipped\topen.md\tfront matter cannot be patched safely"),
        "{out}"
    );
    assert!(out.contains("skipped\tro.md\tread-only"), "{out}");
}

// ---- refusals ----------------------------------------------------------------------------------

#[test]
fn a_merge_in_progress_refuses_and_writes_nothing() {
    let h = history();
    std::fs::write(h.root().join(".git/MERGE_HEAD"), "0".repeat(40)).unwrap();
    let w = W::at(h.root());
    let tree = w.tree();
    let o = w.run(&["apply"]);
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("merge in progress"), "{}", o.stderr);
    assert_eq!(w.tree(), tree);
    // the dry run says the apply would be refused, and still lists the work
    let out = w.ok(&[]);
    assert!(
        out.contains("apply would be refused: merge in progress"),
        "{out}"
    );
    assert!(out.contains("would write: 3"));
}

#[test]
fn a_conflict_refuses_the_apply() {
    let h = history();
    let w = W::at(h.root());
    note_stamp::provide_conflicts(Some(crate::git::conflicts::paths));
    crate::git::conflicts::write(
        h.root(),
        &crate::git::conflicts::Book {
            files: vec![crate::git::conflicts::Record {
                path: "a.md".into(),
                hunks: 1,
                properties: vec![],
                base: None,
                theirs_path: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let tree = w.tree();
    let o = w.run(&["apply"]);
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("in conflict"), "{}", o.stderr);
    assert_eq!(w.tree(), tree);
}

#[test]
fn uncommitted_changes_in_a_note_it_would_touch_refuse_but_other_notes_do_not() {
    let h = history();
    let w = W::at(h.root());
    // c.md has an edit that is not saved in a version yet
    w.write("c.md", "# C\nedited by hand\n");
    w.write("other.txt", "unrelated\n");
    let before = w.tree();
    let o = w.run(&["apply"]);
    assert_ne!(o.code, EXIT_OK);
    // the message (it reaches the log) has the count, the note is listed on stdout
    assert!(
        o.stderr
            .contains("1 note to migrate has uncommitted changes")
            && !o.stderr.contains("c.md"),
        "{}",
        o.stderr
    );
    assert!(o.stdout.contains("\tc.md"), "{}", o.stdout);
    assert_eq!(w.tree(), before, "nothing was written");
    // the same edit, saved in a version: fine; a pending change to a file it does not touch stays
    // pending and out of the migration's version
    let mut h = h;
    h.commit(&[("c.md", Some("# C\nedited by hand\n"))], T1 + 5 * DAY);
    w.write("other.txt", "unrelated, edited\n");
    let head = h.repo().head_id_string().unwrap();
    w.ok(&["apply"]);
    let repo = h.repo();
    let files: Vec<String> = repo
        .tree_changes(Some(&head), repo.head_id_string().as_deref())
        .unwrap()
        .into_iter()
        .map(|c| c.path)
        .collect();
    assert!(!files.contains(&"other.txt".to_string()), "{files:?}");
    assert!(files.contains(&"c.md".to_string()));
    assert!(repo
        .changes()
        .unwrap()
        .iter()
        .any(|c| c.path() == "other.txt"));
}

#[test]
fn a_note_git_does_not_track_yet_is_written_from_its_file_time_and_left_for_the_next_version() {
    let h = history();
    let w = W::at(h.root());
    w.write("fresh.md", "# Fresh\n");
    w.set_mtime("fresh.md", T1 + 10 * DAY);
    let j = w.json(&["apply"]);
    assert!(j["refusals"].as_array().unwrap().is_empty());
    assert_eq!(w.stamps("fresh.md").1, Some(iso(T1 + 10 * DAY)));
    // the version holds the notes that had history; the new note is still pending
    let repo = h.repo();
    let log = repo.log(None, 2).unwrap();
    let files: Vec<String> = repo
        .tree_changes(Some(&log[1].id), Some(&log[0].id))
        .unwrap()
        .into_iter()
        .map(|c| c.path)
        .collect();
    assert!(!files.contains(&"fresh.md".to_string()), "{files:?}");
    assert!(repo
        .changes()
        .unwrap()
        .iter()
        .any(|c| c.path() == "fresh.md"));
}

#[test]
fn an_agent_chat_cannot_apply() {
    let (_d, w) = W::plain();
    w.write("a.md", "# A\n");
    let env = w.env();
    let _ = env.mcp.set(crate::cli::AgentCall {
        chat: Some("0c0c0c0c-0000-0000-0000-000000000000".into()),
        ..Default::default()
    });
    let run = |extra: &[&str]| {
        let argv: Vec<String> = std::iter::once("timestamps:migrate")
            .chain(extra.iter().copied())
            .map(str::to_string)
            .collect();
        w.run_with(&argv, &env)
    };
    let o = run(&["apply"]);
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("vault's owner"), "{}", o.stderr);
    assert_eq!(w.read("a.md"), "# A\n");
    // a dry run reads only
    assert_eq!(run(&[]).code, EXIT_OK);
}

#[test]
fn the_command_is_not_a_tool_of_the_agent() {
    let spec = crate::cli::registry::find("timestamps:migrate").unwrap();
    assert!(!crate::cli::mcp::is_tool(spec));
}

// ---- the repository is not Writer's to commit into -------------------------------------------

#[test]
fn with_version_history_off_the_notes_are_written_and_not_committed() {
    let h = history();
    let mut w = W::at(h.root());
    w.versions = false;
    let head = h.repo().head_id_string();
    let out = w.ok(&["apply"]);
    assert!(
        out.contains("written: 3") && !out.contains("saved a version"),
        "{out}"
    );
    assert_eq!(h.repo().head_id_string(), head);
    assert!(w.stamps("c.md").0.is_some());
    // the history was still read: the values are the history's
    assert_eq!(w.stamps("c.md").1, Some(iso(T1 + 2 * DAY)));
}

// ---- interruption ---------------------------------------------------------------------------------

#[test]
fn a_rerun_finishes_what_an_interrupted_run_left_and_saves_it_in_one_version() {
    let h = history();
    let mut w = W::at(h.root());
    // a run that wrote the notes and saved no version (here: versions were not answered for)
    w.versions = false;
    let head = h.repo().head_id_string();
    w.ok(&["apply"]);
    assert_eq!(h.repo().head_id_string(), head);
    assert!(
        w.stamps("a.md").0.is_some(),
        "the notes were written, whole"
    );
    // a rerun: nothing left to write, the pending notes are saved in one version
    w.versions = true;
    let out = w.ok(&["apply"]);
    assert!(
        out.contains("written: 0") && out.contains("saved a version"),
        "{out}"
    );
    let repo = h.repo();
    let log = repo.log(None, 2).unwrap();
    assert_eq!(Some(log[1].id.clone()), head, "one version on top");
    assert!(repo.changes().unwrap().is_empty());
}

// ---- point 4: what stops a version is found before a note is written ----------------------------

#[test]
fn a_version_that_cannot_be_saved_refuses_before_any_note_is_written() {
    let h = history();
    let w = W::at(h.root());
    // no git identity
    let cfg = h.root().join(".git/config");
    let good = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, good.replace("[user]", "[usr]")).unwrap();
    let (tree, head) = (w.tree(), h.repo().head_id_string());
    let dry = w.ok(&[]);
    assert!(
        dry.contains("apply would be refused: no version can be saved"),
        "{dry}"
    );
    let o = w.run(&["apply"]);
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("no version can be saved"), "{}", o.stderr);
    assert_eq!(w.tree(), tree, "nothing was written");
    assert_eq!(h.repo().head_id_string(), head);
    // without the version (history off) the same vault applies
    let mut w = w;
    w.versions = false;
    assert!(w.ok(&["apply"]).contains("written: 3"));
}

// ---- the app running beside it ----------------------------------------------------------------

#[test]
fn the_written_notes_are_recorded_as_mechanical_and_never_stamped_as_edits() {
    let d = TempDir::new().unwrap();
    let db = crate::index::exempt::testing::recording_db(d.path());
    let (_v, w) = W::plain();
    w.write(".writer/config", "workspace.note-timestamps = true\n");
    w.write("a.md", "---\ntitle: A\n---\nBody\n");
    w.set_mtime("a.md", T1);
    let before = w.read("a.md");
    w.ok(&["apply"]);
    let after = w.read("a.md");
    // the exemption the app's index reads is recorded for the content written
    assert_eq!(
        crate::index::exempt::testing::recorded(&db),
        vec!["a.md".to_string()]
    );
    assert!(crate::index::exempt::covers(&w.root, "a.md", &after));
    // only the two keys differ: no candidate for the stamper, and a turn end skips the note
    assert_eq!(
        note_stamp::stamp_hash(&after),
        note_stamp::stamp_hash(&before)
    );
    assert!(!vault_ops::stamp_turn_note(
        &w.root,
        "a.md",
        &vault_ops::TurnPre::Changed,
        None
    ));
    assert_eq!(w.read("a.md"), after);
    crate::index::exempt::use_test_db(None);
}

// ---- the report ------------------------------------------------------------------------------------

#[test]
fn the_json_report_has_a_stable_shape() {
    let h = history();
    let w = W::at(h.root());
    let j = w.json(&[]);
    let keys: Vec<&str> = j.as_object().unwrap().keys().map(String::as_str).collect();
    let mut want = vec![
        "applied",
        "commit",
        "counts",
        "fileTimes",
        "heldBack",
        "keepsKeys",
        "notes",
        "refused",
        "refusals",
        "repository",
        "skipped",
        "summary",
    ];
    want.sort_unstable();
    let mut got = keys.clone();
    got.sort_unstable();
    assert_eq!(got, want);
    let n = &j["notes"][0];
    assert!(n["path"].is_string());
    for k in ["createdAt", "updatedAt"] {
        let v = n[k].as_object().unwrap();
        let mut got: Vec<&str> = v.keys().map(String::as_str).collect();
        got.sort_unstable();
        assert_eq!(got, ["kept", "new", "old", "source"]);
    }
    // no note's text anywhere in the report
    assert!(!j.to_string().contains("distinctive line"));
    // after an apply: the commit id
    let j = w.json(&["apply"]);
    assert_eq!(j["applied"], true);
    assert_eq!(j["commit"].as_str().map(str::len), Some(40));
}

// ---- the app running beside it (point 2) ---------------------------------------------------------

/// A running app, or what a failed socket says, for `status`.
struct FakeApp(
    Result<Option<bool>, fn() -> ClientError>,
    Option<Box<dyn Fn() + Send + Sync>>,
);

impl crate::cli::cmd_app::AppLink for FakeApp {
    fn call(
        &self,
        _: &Env,
        cmd: &str,
        _: Option<&Path>,
        _: crate::ipc::protocol::Routing,
        _: rmpv::Value,
    ) -> Result<rmpv::Value, ClientError> {
        assert_eq!(cmd, "status");
        if let Some(side) = &self.1 {
            side();
        }
        match &self.0 {
            Ok(open) => crate::ipc::protocol::to_wire(&crate::ipc::commands::StatusReply {
                version: "1".into(),
                vaults: vec![],
                vault_open: *open,
            })
            .map_err(|e| ClientError::Protocol(e.message)),
            Err(e) => Err(e()),
        }
    }
}

use crate::ipc::client::ClientError;

impl W {
    fn run_beside(&self, app: FakeApp, line: &[&str]) -> crate::cli::Outcome {
        let argv: Vec<String> = std::iter::once("timestamps:migrate")
            .chain(line.iter().copied())
            .map(str::to_string)
            .collect();
        let env = Env {
            app: std::sync::Arc::new(app),
            ..self.env()
        };
        self.run_with(&argv, &env)
    }
}

#[test]
fn apply_refuses_while_writer_has_the_vault_open_and_the_dry_run_says_so() {
    let (_d, w) = W::plain();
    w.write("a.md", "# A\n");
    let open = || FakeApp(Ok(Some(true)), None);
    let o = w.run_beside(open(), &["apply"]);
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("quit Writer first"), "{}", o.stderr);
    assert_eq!(w.read("a.md"), "# A\n");
    // the dry run works with the app open, and says the apply would not
    let o = w.run_beside(open(), &[]);
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert!(
        o.stdout
            .contains("apply would be refused: Writer has this vault open"),
        "{}",
        o.stdout
    );
    // a status that cannot say which vault is open is not a "no"
    let o = w.run_beside(FakeApp(Ok(None), None), &["apply"]);
    assert_ne!(o.code, EXIT_OK);
    assert_eq!(w.read("a.md"), "# A\n");
}

#[test]
fn no_app_answering_or_a_stale_socket_is_not_open_but_an_unknown_failure_is_not_a_no() {
    let (_d, w) = W::plain();
    w.write("a.md", "# A\n");
    // a stale socket (a crash left the file) refuses the connection: the client reads that as
    // "not running", the same as no socket at all
    let o = w.run_beside(FakeApp(Err(|| ClientError::NotRunning), None), &["apply"]);
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert!(w.stamps("a.md").1.is_some());
    // another failure (a timeout, a protocol error): the apply cannot tell and refuses
    w.write("b.md", "# B\n");
    let o = w.run_beside(FakeApp(Err(|| ClientError::Timeout), None), &["apply"]);
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("could not tell"), "{}", o.stderr);
    assert_eq!(w.read("b.md"), "# B\n");
}

#[test]
fn a_program_saving_between_the_read_and_the_write_is_not_overwritten() {
    let d = TempDir::new().unwrap();
    let db = crate::index::exempt::testing::recording_db(d.path());
    let (_v, w) = W::plain();
    w.write("a.md", "# A\n");
    let path = w.root.join("a.md");
    vault_ops::after_rewrite_read(Some(Box::new(move || {
        std::fs::write(&path, "# A\nsomeone else's edit, a few bytes longer\n").unwrap();
    })));
    let o = w.run(&["apply"]);
    vault_ops::after_rewrite_read(None);
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert_eq!(
        w.read("a.md"),
        "# A\nsomeone else's edit, a few bytes longer\n"
    );
    assert!(o.stdout.contains("changed while migrating"), "{}", o.stdout);
    // and the exemption recorded for the text it would have written is taken back
    assert!(crate::index::exempt::testing::recorded(&db).is_empty());
}

#[test]
fn a_link_planted_where_a_note_was_is_never_written_through() {
    let (_v, w) = W::plain();
    w.write("a.md", "# A\n");
    let outside = TempDir::new().unwrap();
    let target = outside.path().join("secret.md");
    std::fs::write(&target, "# secret\n").unwrap();
    let link = w.root.join("a.md");
    let t2 = target.clone();
    vault_ops::after_rewrite_read(Some(Box::new(move || {
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&t2, &link).unwrap();
    })));
    let o = w.run(&["apply"]);
    vault_ops::after_rewrite_read(None);
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "# secret\n");
    assert!(o.stdout.contains("changed while migrating"), "{}", o.stdout);
}

#[test]
fn a_note_deleted_between_the_plan_and_the_write_says_so_not_unreadable() {
    let (_v, w) = W::plain();
    w.write("a.md", "# A\n");
    w.write("b.md", "# B\n");
    let b = w.root.join("b.md");
    vault_ops::after_rewrite_read(Some(Box::new(move || {
        let _ = std::fs::remove_file(&b);
    })));
    let j = w.json(&["apply"]);
    vault_ops::after_rewrite_read(None);
    assert_eq!(
        j["skipped"],
        serde_json::json!([{ "path": "b.md", "reason": "gone" }])
    );
    assert_eq!(
        vault_ops::read_rewritable(&w.root, "missing.md"),
        Err(Unwritable::Gone)
    );
}

#[test]
fn a_history_that_moved_before_the_write_stops_the_apply_and_one_that_moved_after_it_says_so() {
    // before any note is written: the commit another program makes while the apply asks the app
    let h = history();
    let w = W::at(h.root());
    let root = h.root().to_path_buf();
    let tree = w.tree();
    let advance = {
        let root = root.clone();
        move || {
            let repo = Repo::open(&root).unwrap().unwrap();
            let head = repo.head_id_string().unwrap();
            Hist::commit_over(
                &root,
                &head,
                &[("z.md", Some("# Z\n"))],
                T1 + 9 * DAY,
                "elsewhere\n",
            );
        }
    };
    let o = w.run_beside(
        FakeApp(Err(|| ClientError::NotRunning), Some(Box::new(advance))),
        &["apply"],
    );
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("the history changed"), "{}", o.stderr);
    let mut now = w.tree();
    now.remove("z.md");
    assert_eq!(now, tree, "no note was written");

    // after the notes are written, before the version: they are written, the version is not
    let h = history();
    let w = W::at(h.root());
    let (root, once) = (h.root().to_path_buf(), std::cell::Cell::new(false));
    vault_ops::after_rewrite_read(Some(Box::new(move || {
        if once.replace(true) {
            return;
        }
        let repo = Repo::open(&root).unwrap().unwrap();
        let head = repo.head_id_string().unwrap();
        Hist::commit_over(
            &root,
            &head,
            &[("z.md", Some("# Z\n"))],
            T1 + 9 * DAY,
            "elsewhere\n",
        );
    })));
    let o = w.run(&["apply"]);
    vault_ops::after_rewrite_read(None);
    assert_ne!(o.code, EXIT_OK);
    assert!(
        o.stderr.contains("written, not saved in a version")
            && o.stderr.contains("the history changed"),
        "{}",
        o.stderr
    );
    assert!(w.stamps("a.md").0.is_some());
}

// ---- who may apply (points 5 and 6) ------------------------------------------------------------

#[test]
fn apply_needs_a_terminal_and_the_dry_run_does_not() {
    let (_d, w) = W::plain();
    w.write("a.md", "# A\n");
    let env = Env {
        interactive: || false,
        ..w.env()
    };
    let argv = |extra: &[&str]| -> Vec<String> {
        std::iter::once("timestamps:migrate")
            .chain(extra.iter().copied())
            .map(str::to_string)
            .collect()
    };
    let o = w.run_with(&argv(&["apply"]), &env);
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("needs a terminal"), "{}", o.stderr);
    assert_eq!(w.read("a.md"), "# A\n");
    assert_eq!(w.run_with(&argv(&[]), &env).code, EXIT_OK);
}

#[test]
fn a_shell_missing_the_chat_variables_is_not_an_agent_but_has_no_terminal() {
    use crate::cli::AgentCall;
    let chat = "0c0c0c0c-0000-0000-0000-000000000000".to_string();
    // the chat variable alone, or none: no agent call is recognised (the variables are the only
    // thing an agent's shell carries), so the terminal is what stops the apply
    let only_chat =
        AgentCall::from_vars(|k| (k == crate::cli::CHAT_ENV).then(|| chat.clone()), None);
    assert!(only_chat.chat.is_none() && only_chat.key.is_none());
    let neither = AgentCall::from_vars(|_| None, None);
    assert!(neither.chat.is_none() && neither.key.is_none());
}

#[test]
fn apply_in_a_folder_that_is_not_a_vault_is_refused_and_a_known_workspace_is_not() {
    let dir = TempDir::new().unwrap();
    let w = W::bare(dir.path());
    w.write("a.md", "# A\n");
    let o = w.run(&["apply"]);
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("not a vault"), "{}", o.stderr);
    assert_eq!(w.read("a.md"), "# A\n");
    // the dry run stays permissive and says it
    let o = w.run(&[]);
    assert_eq!(o.code, EXIT_OK);
    assert!(
        o.stdout
            .contains("apply would be refused: this folder is not a vault"),
        "{}",
        o.stdout
    );
    // a folder among Writer's workspaces is one
    std::fs::write(
        w.data.path().join("recent_workspaces.json"),
        serde_json::to_string(&[w.root.to_string_lossy()]).unwrap(),
    )
    .unwrap();
    assert!(w.ok(&["apply"]).contains("written: 1"));
    // and so is a folder with .writer
    let dir = TempDir::new().unwrap();
    let w = W::bare(dir.path());
    w.write(".writer/keep", "");
    w.write("a.md", "# A\n");
    assert!(w.ok(&["apply"]).contains("written: 1"));
}

// ---- a refusal answers in the format asked and carries no path in its message (point 12) ---------

#[test]
fn a_refused_apply_answers_json_and_keeps_every_path_out_of_the_message() {
    let h = history();
    let w = W::at(h.root());
    w.write("c.md", "# C\nedited by hand\n");
    let o = w.run(&["apply", "format=json"]);
    assert_ne!(o.code, EXIT_OK);
    let j: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(j["refused"], true);
    assert_eq!(j["applied"], false);
    assert_eq!(j["refusals"][0]["paths"][0], "c.md");
    // the stderr is what the log keeps: the count, never a note's path
    assert!(!o.stderr.contains("c.md"), "{}", o.stderr);
    assert!(
        o.stderr
            .contains("1 note to migrate has uncommitted changes"),
        "{}",
        o.stderr
    );
}

// ---- the shallow clone (point 7) -----------------------------------------------------------------

#[test]
fn a_note_the_history_cannot_date_keeps_both_keys_as_they_are_and_never_takes_the_clones_time() {
    let mut h = Hist::new();
    h.commit(
        &[("a.md", Some("# A\none\n")), ("c.md", Some("# C\none\n"))],
        T1,
    );
    h.cut(T1 + DAY);
    // c is edited inside the readable history, b is added there
    h.commit(&[("c.md", Some("# C\none\ntwo\n"))], T1 + 2 * DAY);
    h.commit(&[("b.md", Some("# B\n"))], T1 + 3 * DAY);
    let w = W::at(h.root());
    let a_before = w.read("a.md");
    let j = w.json(&["apply"]);
    // a: created and last edited are both beyond the boundary: the clone's file time is no date
    assert_eq!(w.read("a.md"), a_before, "left exactly as it was");
    // c: created beyond, last edit inside: only updated_at is written
    assert!(w.stamps("c.md").0.is_none(), "{}", w.read("c.md"));
    assert_eq!(w.stamps("c.md").1, Some(iso(T1 + 2 * DAY)));
    // b.md is inside the readable history: dated from it
    assert_eq!(w.stamps("b.md").0, Some(iso(T1 + 3 * DAY)));
    assert_eq!(j["repository"]["incomplete"], true);
    assert_eq!(j["counts"]["createdBeyondHistory"], 2);
    assert_eq!(j["summary"]["createdAt"]["historyEndsBefore"], 2);
    assert_eq!(j["summary"]["updatedAt"]["historyEndsBefore"], 1);
    let text = w.ok(&[]);
    assert!(
        text.contains("left as they are (the history ends before them)"),
        "{text}"
    );
}

// ---- the day a date-only value names (point 10) --------------------------------------------------

#[test]
fn a_date_only_updated_at_takes_the_newest_content_commit_on_its_day() {
    // 2024-05-01T00:00:00Z
    let day = 1_714_521_600;
    let mut h = Hist::new();
    let note = |body: &str| format!("---\nupdated_at: 2024-05-01\n---\n# A\n{body}");
    h.commit(&[("a.md", Some(&note("one\n")))], day + 3600);
    h.commit(&[("a.md", Some(&note("one\ntwo\n")))], day + 7200);
    h.commit(
        &[("a.md", Some(&note("one\ntwo\nthree\n")))],
        day + 10 * DAY,
    );
    let w = W::at(h.root());
    let j = w.json(&[]);
    let a = &j["notes"][0];
    assert_eq!(a["updatedAt"]["new"], iso(day + 7200), "{a}");
    assert_eq!(a["updatedAt"]["source"], "history");
    assert_eq!(a["createdAt"]["new"], iso(day + 3600));
}

// ---- the summary (point 11) ------------------------------------------------------------------------

#[test]
fn the_dry_run_counts_the_sources_and_warns_when_many_values_share_one_commit() {
    let mut h = Hist::new();
    let names: Vec<String> = (0..25).map(|i| format!("n{i}.md")).collect();
    let files: Vec<(&str, Option<&str>)> =
        names.iter().map(|n| (n.as_str(), Some("# N\n"))).collect();
    let id = h.commit(&files, T1);
    let w = W::at(h.root());
    let j = w.json(&[]);
    let s = &j["summary"];
    assert_eq!(s["createdAt"]["history"], 25);
    assert_eq!(s["updatedAt"]["history"], 25);
    assert_eq!(s["updatedAt"]["fileTime"], 0);
    let warnings = s["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert_eq!(warnings[0]["count"], 25);
    assert_eq!(warnings[0]["commits"][0]["id"], id);
    let text = w.ok(&[]);
    assert!(
        text.contains(&format!("25 values come from one commit, {}", &id[..8])),
        "{text}"
    );
    assert!(
        text.contains("created_at: history 25, stored 0, file time 0, lowered 0, kept 0"),
        "{text}"
    );
}

#[test]
fn many_file_times_within_one_minute_are_a_warning_and_a_few_are_not() {
    let (_d, w) = W::plain();
    for i in 0..25 {
        w.write(&format!("n{i}.md"), "# N\n");
        w.set_mtime(&format!("n{i}.md"), T1 + i);
    }
    let text = w.ok(&[]);
    assert!(
        text.contains("25 values are file times within one minute"),
        "{text}"
    );
    let j = w.json(&[]);
    assert_eq!(j["summary"]["updatedAt"]["fileTime"], 25);
    // a small vault is not a mass
    let (_d, w) = W::plain();
    for i in 0..3 {
        w.write(&format!("n{i}.md"), "# N\n");
    }
    assert!(!w.ok(&[]).contains("warning"));
}

// ---- what a stored value that is not text shows (point 14) ----------------------------------------------

#[test]
fn a_stored_value_that_is_not_text_is_shown_as_its_kind_and_never_as_its_text() {
    let (_d, w) = W::plain();
    w.write(
        "a.md",
        "---\ncreated_at: [secret-one, secret-two]\n---\n# A\n",
    );
    let text = w.ok(&[]);
    assert!(text.contains("<a list>"), "{text}");
    assert!(!text.contains("secret-one"), "{text}");
    let j = w.json(&[]);
    assert_eq!(j["notes"][0]["createdAt"]["oldKind"], "a list");
    assert!(!j.to_string().contains("secret-one"));
}

// ---- the file times (point 13) ----------------------------------------------------------------------------

#[test]
fn the_last_lines_say_the_file_times_are_the_runs_and_to_turn_the_setting_on_when_it_is_off() {
    let (_d, w) = W::plain();
    w.write(".writer/config", "workspace.note-timestamps = false\n");
    w.write("a.md", "# A\n");
    w.set_mtime("a.md", T1);
    let out = w.ok(&["apply"]);
    let mtime = std::fs::metadata(w.root.join("a.md"))
        .unwrap()
        .modified()
        .unwrap();
    assert!(
        mtime > std::time::UNIX_EPOCH + std::time::Duration::from_secs(T1 as u64 + DAY as u64),
        "the migration does not restore the file's time"
    );
    let tail: Vec<&str> = out.lines().rev().take(2).collect();
    assert!(tail[1].contains("file modified time"), "{out}");
    assert!(
        tail[0].contains("turn on workspace.note-timestamps"),
        "{out}"
    );
    // with the setting on (the default), the second line is not there
    let (_d, w) = W::plain();
    w.write("a.md", "# A\n");
    let out = w.ok(&["apply"]);
    assert!(
        out.contains("file modified time") && !out.contains("turn on workspace"),
        "{out}"
    );
}

// ---- the bot review of the first pass --------------------------------------------------------------

#[test]
fn commits_made_in_the_same_second_are_not_called_one_commit() {
    let mut h = Hist::new();
    let first: Vec<String> = (0..12).map(|i| format!("a{i}.md")).collect();
    let second: Vec<String> = (0..12).map(|i| format!("b{i}.md")).collect();
    let files = |names: &[String]| -> Vec<(String, Option<String>)> {
        names
            .iter()
            .map(|n| (n.clone(), Some("# N\n".to_string())))
            .collect()
    };
    let commit = |h: &mut Hist, names: &[String]| {
        let owned = files(names);
        let refs: Vec<(&str, Option<&str>)> = owned
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_deref()))
            .collect();
        h.commit(&refs, T1)
    };
    commit(&mut h, &first);
    commit(&mut h, &second);
    let w = W::at(h.root());
    let text = w.ok(&[]);
    assert!(
        text.contains("24 values come from 2 commits made in the same second"),
        "{text}"
    );
    assert!(!text.contains("come from one commit"), "{text}");
    let j = w.json(&[]);
    assert_eq!(
        j["summary"]["warnings"][0]["commits"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn a_kept_value_is_reported_as_the_note_has_it() {
    let (_d, w) = W::plain();
    w.write(
        "a.md",
        "---\nupdated_at: 2024-05-01T10:00:00.500+02:00\n---\n# A\n",
    );
    let j = w.json(&[]);
    let v = &j["notes"][0]["updatedAt"];
    assert_eq!(v["kept"], true);
    assert_eq!(v["new"], "2024-05-01T10:00:00.500+02:00");
}

#[test]
fn a_refused_apply_does_not_say_it_wrote_anything() {
    let (_d, w) = W::plain();
    w.write("a.md", "# A\n");
    let o = w.run_beside(FakeApp(Ok(Some(true)), None), &["apply"]);
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stdout.contains("would write: 1"), "{}", o.stdout);
    assert!(
        !o.stdout.contains("written:") && !o.stdout.contains("file modified time"),
        "{}",
        o.stdout
    );
    let o = w.run_beside(FakeApp(Ok(Some(true)), None), &["apply", "format=json"]);
    let j: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(j["applied"], false);
    assert_eq!(j["refused"], true);
}

#[test]
fn a_note_replaced_by_a_link_to_another_note_is_skipped_and_the_other_is_not_given_its_values() {
    let (_d, w) = W::plain();
    // equal text, different file times: different decisions
    w.write("a.md", "# N\n");
    w.write("b.md", "# N\n");
    w.set_mtime("a.md", T1);
    w.set_mtime("b.md", T1 + DAY);
    let (a, b) = (w.root.join("a.md"), w.root.join("b.md"));
    // another program swaps a for a link to b after the plan, while the apply asks the app
    let swap = move || {
        std::fs::remove_file(&a).unwrap();
        std::os::unix::fs::symlink(&b, &a).unwrap();
    };
    let o = w.run_beside(
        FakeApp(Err(|| ClientError::NotRunning), Some(Box::new(swap))),
        &["apply"],
    );
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert!(w.root.join("a.md").is_symlink());
    // b has its own values, not a's (a's file time is a day earlier)
    assert_eq!(w.stamps("b.md").1, Some(iso(T1 + DAY)));
    assert!(o.stdout.contains("a.md"), "{}", o.stdout);
}

#[test]
fn a_git_lfs_placeholder_is_never_rewritten() {
    let (_d, w) = W::plain();
    let pointer = "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 12345\n";
    w.write("a.md", pointer);
    let j = w.json(&["apply"]);
    assert_eq!(w.read("a.md"), pointer);
    assert_eq!(j["skipped"][0]["reason"], "lfs-placeholder");
}

#[test]
fn a_note_saved_by_someone_else_after_it_was_written_is_not_in_the_version() {
    let h = history();
    let w = W::at(h.root());
    let (root, calls) = (h.root().to_path_buf(), std::cell::Cell::new(0));
    // while the second note is read, a program edits the first, which the run has just written
    vault_ops::after_rewrite_read(Some(Box::new(move || {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            let p = root.join("a.md");
            let mut text = std::fs::read_to_string(&p).unwrap();
            text.push_str("an edit that is not the migration's\n");
            std::fs::write(&p, text).unwrap();
        }
    })));
    let j = w.json(&["apply"]);
    vault_ops::after_rewrite_read(None);
    assert_eq!(j["heldBack"], serde_json::json!(["a.md"]));
    // the edit stays pending: the version has b.md and c.md only
    let repo = h.repo();
    let log = repo.log(None, 2).unwrap();
    let files: Vec<String> = repo
        .tree_changes(Some(&log[1].id), Some(&log[0].id))
        .unwrap()
        .into_iter()
        .map(|c| c.path)
        .collect();
    assert!(!files.contains(&"a.md".to_string()), "{files:?}");
    assert!(repo.changes().unwrap().iter().any(|c| c.path() == "a.md"));
    let text = w.ok(&[]);
    assert!(!text.is_empty());
}

#[test]
fn a_save_during_the_write_of_the_replacement_is_caught_by_the_check_before_the_rename() {
    let (_v, w) = W::plain();
    w.write("a.md", "# A\n");
    let path = w.root.join("a.md");
    crate::commands::fs::before_rename_hook(Some(Box::new(move |target| {
        if target == path {
            std::fs::write(target, "# A\nsaved while the replacement was written\n").unwrap();
        }
    })));
    let o = w.run(&["apply"]);
    crate::commands::fs::before_rename_hook(None);
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert_eq!(
        w.read("a.md"),
        "# A\nsaved while the replacement was written\n"
    );
    assert!(o.stdout.contains("changed while migrating"), "{}", o.stdout);
    // no temporary file is left behind
    assert_eq!(w.tree().keys().filter(|k| k.contains(".~")).count(), 0);
}
