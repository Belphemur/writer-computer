//! `timestamps:migrate` against synthetic vaults in temp dirs: plain folders and repositories
//! whose history is written at chosen times (`git::testkit`). Never a real vault.

use super::*;
use crate::cli::{execute, Env, EXIT_OK};
use crate::git::testkit::Hist;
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
}

impl W {
    fn at(root: &Path) -> W {
        W {
            root: root.canonicalize().unwrap(),
            data: TempDir::new().unwrap(),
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
        execute(&argv, &self.root, &self.env())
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
    assert!(w.ok(&[]).contains("vault keeps the keys: no"));
    assert_eq!(w.json(&[])["keepsKeys"], false);
    w.write(".writer/config", "workspace.note-timestamps = true\n");
    assert!(w.ok(&[]).contains("vault keeps the keys: yes"));
    assert_eq!(w.json(&[])["keepsKeys"], true);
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
    assert!(
        o.stderr.contains("uncommitted changes") && o.stderr.contains("c.md"),
        "{}",
        o.stderr
    );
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
        execute(&argv, &w.root, &env)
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
    let w = W::at(h.root());
    std::fs::write(
        w.data.path().join("config"),
        "features.git.enabled = false\n",
    )
    .unwrap();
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
    let w = W::at(h.root());
    // the run writes the notes, then cannot save the version (no git identity): it says so
    let cfg = h.root().join(".git/config");
    let good = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, good.replace("[user]", "[usr]")).unwrap();
    let head = h.repo().head_id_string();
    let o = w.run(&["apply"]);
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("run it again"), "{}", o.stderr);
    assert_eq!(h.repo().head_id_string(), head);
    assert!(
        w.stamps("a.md").0.is_some(),
        "the notes were written, whole"
    );
    // a rerun: nothing left to write, the pending notes are saved in one version
    std::fs::write(&cfg, good).unwrap();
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

#[test]
fn a_note_that_changed_since_it_was_read_is_not_overwritten() {
    let (_d, w) = W::plain();
    w.write("a.md", "# A\n");
    let before = vault_ops::read_rewritable(&w.root, "a.md").unwrap();
    // another program saves it between the read and the write
    w.write("a.md", "# A\nsomeone else's edit\n");
    let r = vault_ops::write_note_if_unchanged(
        &w.root,
        "a.md",
        &before,
        "---\nupdated_at: 2024-01-01T00:00:00Z\n---\n# A\n",
    );
    assert_eq!(r.unwrap(), ConditionalWrite::Changed);
    assert_eq!(w.read("a.md"), "# A\nsomeone else's edit\n");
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
        "keepsKeys",
        "notes",
        "refusals",
        "repository",
        "skipped",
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
