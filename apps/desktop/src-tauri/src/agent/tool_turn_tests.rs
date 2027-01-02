//! What Writer's real tools change in a turn, from the `tools/call` of the agent to the card and its
//! Undo (`vault_writes`, `call_changes.rs`, `changes.rs`): above all, that no Undo loses a file.

use super::call_changes::CallChanges;
use super::changes::ChangeStore;
use super::events::*;
use crate::cli::{mcp, AppLink, Env};
use crate::vault_writes::Ledger;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

const CHAT: &str = "chat-1";
const DATED: &str =
    "---\ncreated_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n---\nprecious\n";
const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0, 1, 2, 3];

struct Link {
    store: Arc<ChangeStore>,
    root: PathBuf,
    turn: u64,
}

impl AppLink for Link {
    fn call(
        &self,
        _: &Env,
        _: &str,
        _: Option<&Path>,
        _: crate::ipc::protocol::Routing,
        _: rmpv::Value,
    ) -> Result<rmpv::Value, crate::ipc::client::ClientError> {
        Err(crate::ipc::client::ClientError::NotRunning)
    }

    fn ledger(&self) -> Option<Box<dyn Ledger>> {
        let (store, root) = (Arc::clone(&self.store), self.root.clone());
        let late = |_| panic!("the turn runs");
        Some(Box::new(CallChanges::new(
            store, CHAT, root, self.turn, late,
        )))
    }
}

/// A vault with a turn that runs.
struct Turn {
    _vault: TempDir,
    data: TempDir,
    root: PathBuf,
    store: Arc<ChangeStore>,
}

impl Turn {
    fn new(files: &[(&str, &[u8])]) -> Turn {
        let vault = TempDir::new().unwrap();
        let root = vault.path().canonicalize().unwrap();
        for (rel, bytes) in files {
            let at = root.join(rel);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, bytes).unwrap();
        }
        let store = Arc::new(ChangeStore::default());
        store.begin_turn(CHAT, 1);
        Turn {
            _vault: vault,
            data: TempDir::new().unwrap(),
            root,
            store,
        }
    }

    fn tool(&self, name: &str, arguments: Value) -> &Self {
        let reply = self.call(name, arguments);
        assert_eq!(reply["result"]["isError"], false, "{name}: {reply}");
        self
    }

    fn call(&self, name: &str, arguments: Value) -> Value {
        let link = Link {
            store: Arc::clone(&self.store),
            root: self.root.clone(),
            turn: self.store.turn_of(CHAT),
        };
        let env = Env {
            app: Arc::new(link),
            ..Env::for_tests(Some(self.data.path().to_path_buf()))
        };
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}});
        let root = self.root.to_string_lossy();
        mcp::handle_in_band(&call, &self.root, &env, &root).unwrap()
    }

    /// The turn's end: its card, when it changed anything.
    fn end(&self) -> Option<TurnChangesSummary> {
        self.store.finish(self.store.close_turn(CHAT)?)
    }

    fn undo(&self, turn: &TurnChangesSummary, paths: &[&str]) -> Vec<RevertResult> {
        let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        let out = self.store.revert(CHAT, &turn.turn_id, &self.root, &paths);
        out.unwrap().into_iter().map(|o| o.result).collect()
    }

    fn state(&self, turn: &TurnChangesSummary, rel: &str) -> UndoState {
        let d = self.store.detail(CHAT, &turn.turn_id, &self.root).unwrap();
        d.files.iter().find(|f| f.summary.path == rel).unwrap().undo
    }

    /// Every file of the vault by the spelling its folder lists, with what it holds.
    fn files(&self) -> Vec<(String, Vec<u8>)> {
        let mut out: Vec<(String, Vec<u8>)> = ignore::WalkBuilder::new(&self.root)
            .standard_filters(false)
            .build()
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(|e| {
                let rel = e.path().strip_prefix(&self.root).unwrap();
                (
                    rel.to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        out.sort();
        out
    }

    fn text(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root.join(rel)).unwrap()
    }
}

/// (status, path, old path) of each row.
fn rows(s: &TurnChangesSummary) -> Vec<(ChangeStatus, &str, Option<&str>)> {
    s.files
        .iter()
        .map(|f| (f.status, f.path.as_str(), f.old_path.as_deref()))
        .collect()
}

#[test]
fn undo_of_a_moved_file_with_no_text_gives_it_its_old_path_back() {
    let large = "a line of a large note\n".repeat(100_000);
    for (from, to, content) in [
        ("pic.png", "Media/pic2.png", PNG),
        ("big.md", "Media/large.md", large.as_bytes()),
    ] {
        for reversed in [false, true] {
            let link = format!("![[{from}]]\n");
            let t = Turn::new(&[(from, content), ("Note.md", link.as_bytes())]);
            let before = t.files();
            t.tool("move", json!({"path": from, "to": to}));
            let s = t.end().unwrap();
            assert_eq!(
                rows(&s),
                [
                    (ChangeStatus::Renamed, to, Some(from)),
                    (ChangeStatus::Modified, "Note.md", None)
                ]
            );
            assert!(!s.files[0].no_diff, "a move alone has nothing to show");
            let mut all = [to, "Note.md"];
            if reversed {
                all.reverse();
            }
            assert_eq!(t.undo(&s, &all), [RevertResult::Reverted; 2]);
            assert_eq!(t.files(), before);
            assert!(!t.root.join("Media").exists(), "the folder the move made");
            assert_eq!(t.state(&s, to), UndoState::Reverted);
        }
    }
}

/// Undo of the move alone leaves the note that links to it: it has its own row.
#[test]
fn undo_of_a_move_alone_leaves_the_links_to_their_own_rows() {
    let t = Turn::new(&[("pic.png", PNG), ("Note.md", b"![[pic.png]]\n")]);
    t.tool("move", json!({"path": "pic.png", "to": "Media/new.png"}));
    let s = t.end().unwrap();
    assert_eq!(t.undo(&s, &["Media/new.png"]), [RevertResult::Reverted]);
    assert_eq!(std::fs::read(t.root.join("pic.png")).unwrap(), PNG);
    assert!(t.text("Note.md").contains("new.png"));
    assert_eq!(t.state(&s, "Note.md"), UndoState::Available);
}

#[test]
fn undo_of_a_moved_file_never_takes_the_place_of_another() {
    let t = Turn::new(&[("pic.png", PNG)]);
    t.tool("move", json!({"path": "pic.png", "to": "new.png"}));
    let s = t.end().unwrap();
    std::fs::write(t.root.join("pic.png"), "another").unwrap();
    assert_eq!(t.state(&s, "new.png"), UndoState::ChangedSince);
    assert_eq!(t.undo(&s, &["new.png"]), [RevertResult::ChangedSince]);
    assert_eq!(t.text("pic.png"), "another");
    assert_eq!(std::fs::read(t.root.join("new.png")).unwrap(), PNG);
}

/// On a disk that ignores case the two names are one file (the default of macOS).
#[test]
fn a_rename_by_case_is_one_row_and_undo_gives_the_old_spelling_back() {
    let t = Turn::new(&[("plan.md", DATED.as_bytes()), ("N.md", b"[[plan]]\n")]);
    let before = t.files();
    t.tool("move", json!({"path": "plan.md", "name": "Plan"}));
    let s = t.end().unwrap();
    assert_eq!(
        rows(&s)[0],
        (ChangeStatus::Renamed, "Plan.md", Some("plan.md"))
    );
    assert_eq!(t.text("Plan.md"), DATED, "a rename is no edit");
    let all: Vec<&str> = s.files.iter().map(|f| f.path.as_str()).collect();
    assert!(t
        .undo(&s, &all)
        .iter()
        .all(|r| *r == RevertResult::Reverted));
    assert_eq!(t.files(), before);
}

#[test]
fn created_at_goes_with_a_note_that_moves_and_changes_in_one_turn() {
    let append = |rel: &str| json!({"path": rel, "content": "two"});
    let to = json!({"path": "Plan.md", "to": "Done/Goal.md"});
    for (first, second) in [
        (("move", to.clone()), ("append", append("Done/Goal.md"))),
        (("append", append("Plan.md")), ("move", to)),
    ] {
        let t = Turn::new(&[("Plan.md", DATED.as_bytes())]);
        t.tool(first.0, first.1).tool(second.0, second.1);
        let s = t.end().unwrap();
        let row = (ChangeStatus::Renamed, "Done/Goal.md", Some("Plan.md"));
        assert_eq!(rows(&s), [row]);
        assert!(s.files[0].added > 0, "what changed in it is on the row");
        let now = t.text("Done/Goal.md");
        assert!(now.contains("created_at: 2026-01-01T00:00:00Z"), "{now}");
        assert!(!now.contains("updated_at: 2026-01-01"), "{now}");
        assert_eq!(t.undo(&s, &["Done/Goal.md"]), [RevertResult::Reverted]);
        assert_eq!(t.text("Plan.md"), DATED);
        assert!(!t.root.join("Done").exists());
    }
}

/// A note made in the turn from a text that says when it was created keeps that.
#[test]
fn a_made_note_that_says_when_it_was_created_keeps_it() {
    let t = Turn::new(&[]);
    std::fs::create_dir(t.root.join("In")).unwrap();
    t.tool("create", json!({"path": "In/New.md", "content": "x"}));
    std::fs::write(t.root.join("In/New.md"), DATED).unwrap();
    let s = t.end().unwrap();
    assert_eq!(rows(&s), [(ChangeStatus::Added, "In/New.md", None)]);
    assert!(t
        .text("In/New.md")
        .contains("created_at: 2026-01-01T00:00:00Z"));
}

#[test]
fn a_file_moved_about_is_one_row_from_where_it_was() {
    let note: &[(&str, &[u8])] = &[("a.png", PNG)];
    let mv = |from: &str, to: &str| json!({"path": from, "to": to});
    let t = Turn::new(note);
    t.tool("move", mv("a.png", "b.png"));
    t.tool("move", mv("b.png", "c.png"));
    let s = t.end().unwrap();
    assert_eq!(rows(&s), [(ChangeStatus::Renamed, "c.png", Some("a.png"))]);
    assert_eq!(t.undo(&s, &["c.png"]), [RevertResult::Reverted]);
    assert_eq!(t.files().last().unwrap().0, "a.png");
    // back where it was: nothing changed
    let t = Turn::new(note);
    t.tool("move", mv("a.png", "b.png"));
    t.tool("move", mv("b.png", "a.png"));
    assert!(t.end().is_none());
    // made in the turn, then moved: made where it is
    let t = Turn::new(&[]);
    t.tool("create", json!({"path": "a.md", "content": "x"}));
    t.tool("move", mv("a.md", "b.md"));
    let s = t.end().unwrap();
    assert_eq!(rows(&s), [(ChangeStatus::Added, "b.md", None)]);
    assert_eq!(t.undo(&s, &["b.md"]), [RevertResult::Reverted]);
    // moved, then deleted: gone from where it was
    let t = Turn::new(&[("a.md", b"x\n")]);
    t.tool("move", mv("a.md", "b.md"));
    t.tool("delete", json!({"path": "b.md", "permanent": true}));
    let s = t.end().unwrap();
    assert_eq!(rows(&s), [(ChangeStatus::Deleted, "a.md", None)]);
    assert_eq!(t.undo(&s, &["a.md"]), [RevertResult::Reverted]);
    assert_eq!(t.text("a.md"), "x\n");
}

/// A file takes the place of one the turn deleted, in turn: each undone, every file is where it was.
#[test]
fn files_that_change_places_all_come_back() {
    let t = Turn::new(&[("a.png", PNG), ("b.png", b"\0b"), ("c.png", b"\0c")]);
    let before = t.files();
    let mv = |from: &str, to: &str| json!({"path": from, "to": to});
    t.tool("move", mv("a.png", "x.png"));
    t.tool("move", mv("b.png", "a.png"));
    t.tool("move", mv("c.png", "b.png"));
    let s = t.end().unwrap();
    assert_eq!(s.files.len(), 3);
    assert!(s.files.iter().all(|f| f.status == ChangeStatus::Renamed));
    let all: Vec<&str> = s.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(t.undo(&s, &all), [RevertResult::Reverted; 3]);
    assert_eq!(t.files(), before);
}

/// What is at a path is another file than the turn found there: writing the old text over it would
/// take the only copy of the moved one.
#[test]
fn a_file_moved_over_a_deleted_one_is_not_undone_there() {
    let t = Turn::new(&[("a.md", DATED.as_bytes()), ("b.md", b"bee\n")]);
    t.tool("delete", json!({"path": "b.md", "permanent": true}));
    t.tool("move", json!({"path": "a.md", "to": "b.md"}));
    let s = t.end().unwrap();
    assert_eq!(
        rows(&s),
        [
            (ChangeStatus::Modified, "b.md", None),
            (ChangeStatus::Deleted, "a.md", None)
        ]
    );
    assert_eq!(t.state(&s, "b.md"), UndoState::Unavailable);
    assert!(t.text("b.md").contains("created_at: 2026-01-01T00:00:00Z"));
    assert_eq!(t.undo(&s, &["b.md", "a.md"])[1], RevertResult::Reverted);
    assert_eq!(t.text("a.md"), DATED);
    assert!(t.text("b.md").contains("precious"));
}

/// Deleted for good with no text kept: nothing else of the turn is a file to delete.
#[test]
fn undo_all_after_every_tool_loses_no_file() {
    let t = Turn::new(&[("pic.png", PNG), ("doc.pdf", b"%PDF\0"), ("a.md", b"one\n")]);
    t.tool("move", json!({"path": "pic.png", "to": "Media/p.png"}));
    t.tool("delete", json!({"path": "doc.pdf", "permanent": true}));
    t.tool("create", json!({"path": "b.md", "content": "x"}));
    t.tool("append", json!({"path": "a.md", "content": "two"}));
    let s = t.end().unwrap();
    let detail = t.store.detail(CHAT, &s.turn_id, &t.root).unwrap();
    let undo = detail
        .files
        .iter()
        .filter(|f| f.undo == UndoState::Available);
    let undo: Vec<&str> = undo.map(|f| f.summary.path.as_str()).collect();
    assert_eq!(undo, ["Media/p.png", "a.md"]);
    assert_eq!(t.undo(&s, &undo), [RevertResult::Reverted; 2]);
    assert_eq!(std::fs::read(t.root.join("pic.png")).unwrap(), PNG);
    assert!(t.root.join("b.md").exists());
}

/// A create that lost the race to another program made nothing: the other's file is not the turn's.
#[test]
fn a_file_another_program_made_first_is_not_the_turns() {
    use crate::cli::testkit::while_another_program_saves;
    let t = Turn::new(&[]);
    let raced = t.root.join("new.md");
    let reply = while_another_program_saves(raced, "theirs", || {
        t.call("create", json!({"path": "new.md", "content": "mine"}))
    });
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    assert_eq!(t.text("new.md"), "theirs");
    assert!(t.end().is_none());
}

/// The folders a tool made go with the files it made in them, and only while they are empty.
#[test]
fn undo_takes_the_folders_the_turn_made_while_they_are_empty() {
    for users in [false, true] {
        let t = Turn::new(&[("Kept/a.md", b"x\n")]);
        t.tool(
            "create",
            json!({"path": "Kept/In/Deep/new.md", "content": "x"}),
        );
        if users {
            std::fs::write(t.root.join("Kept/In/mine.md"), "mine").unwrap();
        }
        let s = t.end().unwrap();
        let undone = t.undo(&s, &["Kept/In/Deep/new.md"]);
        assert_eq!(undone, [RevertResult::Reverted]);
        assert!(!t.root.join("Kept/In/Deep").exists());
        assert_eq!(t.root.join("Kept/In").exists(), users);
        assert!(t.root.join("Kept/a.md").exists());
    }
}

/// A file put in the place of one that was set aside, and the set aside one deleted: one record takes
/// the place of another when the turn ends, wherever they are among the others.
#[test]
fn a_turn_that_replaces_a_file_by_a_draft_ends() {
    for drafted in [true, false] {
        for more in [false, true] {
            let draft: &[u8] = b"the user's draft\n";
            let mut files = vec![("a.md", &b"old\n"[..]), ("z.md", b"zed\n")];
            if !drafted {
                files.push(("draft.md", draft));
            }
            let t = Turn::new(&files);
            if drafted {
                t.tool("create", json!({"path": "draft.md", "content": "new"}));
            } else {
                t.tool("append", json!({"path": "draft.md", "content": "new"}));
            }
            t.tool("move", json!({"path": "a.md", "to": "backup.md"}));
            t.tool("move", json!({"path": "draft.md", "to": "a.md"}));
            t.tool("delete", json!({"path": "backup.md", "permanent": true}));
            if more {
                t.tool("append", json!({"path": "z.md", "content": "more"}));
            }
            let session = t.store.session_summary(CHAT, &t.root).unwrap();
            let s = t.end().unwrap();
            let listed = |files: &[FileChangeSummary]| {
                let mut rows: Vec<_> = files.iter().map(|f| (f.path.clone(), f.status)).collect();
                rows.sort_by(|a, b| a.0.cmp(&b.0));
                rows
            };
            let mut expected = vec![("a.md".to_string(), ChangeStatus::Modified)];
            if !drafted {
                // the user's own file is missed where it was
                expected.push(("draft.md".into(), ChangeStatus::Deleted));
            }
            if more {
                expected.push(("z.md".into(), ChangeStatus::Modified));
            }
            assert_eq!(listed(&s.files), expected);
            assert_eq!(listed(&session.files), expected);
            assert_eq!(t.state(&s, "a.md"), UndoState::Unavailable);
            let a = t.text("a.md");
            let all: Vec<&str> = s.files.iter().map(|f| f.path.as_str()).collect();
            t.undo(&s, &all);
            assert_eq!(t.text("a.md"), a);
            if !drafted {
                assert_eq!(t.text("draft.md").as_bytes(), draft);
            }
            if more {
                assert_eq!(t.text("z.md"), "zed\n");
            }
        }
    }
}

#[test]
fn a_note_the_user_made_where_a_file_was_moved_from_is_not_undone() {
    for reported in [true, false] {
        let t = Turn::new(&[("a.md", b"old\n")]);
        t.tool("move", json!({"path": "a.md", "to": "b.md"}));
        std::fs::write(t.root.join("a.md"), "USER NEW NOTE\n").unwrap();
        if reported {
            let saved = [t.root.join("a.md")];
            t.store.note_own_writes(CHAT, &t.root, &saved);
        }
        t.tool("delete", json!({"path": "b.md", "permanent": true}));
        let s = t.end().unwrap();
        assert_eq!(rows(&s), [(ChangeStatus::Modified, "a.md", None)]);
        assert_eq!(t.undo(&s, &["a.md"]), [RevertResult::Unavailable]);
        // (nor stamped at the turn's end: it is no note of the turn's)
        assert_eq!(t.text("a.md"), "USER NEW NOTE\n");
    }
}

#[test]
fn undo_puts_a_file_taken_out_of_the_trash_back_in_it() {
    for (name, content) in [("n.md", &b"only copy\n"[..]), ("p.png", PNG)] {
        let from = format!(".writer/trash/1-run/{name}");
        let t = Turn::new(&[(&from, content)]);
        let before = t.files();
        t.tool("move", json!({"path": from, "to": name}));
        let s = t.end().unwrap();
        assert_eq!(rows(&s), [(ChangeStatus::Renamed, name, Some(&*from))]);
        assert_eq!(t.undo(&s, &[name]), [RevertResult::Reverted]);
        assert_eq!(t.files(), before);
    }
}

/// A folder holds more than its rows (the chats, the memory): a part of it is not moved back.
#[test]
fn an_archived_project_has_no_undo_and_says_which_tool_takes_it_back() {
    let project = b"---\ncopilot-project-id: p1\ncopilot-project-name: Demo\n---\nbody\n";
    let t = Turn::new(&[
        ("Projects/Demo/project.md", project),
        ("Projects/Demo/a.md", b"a\n"),
        ("Projects/Demo/in/b.png", PNG),
        (
            "Projects/Demo/.chats/2027-01-01-1000-c-00000000.md",
            b"---\nid: x\n---\nchat\n",
        ),
        ("Projects/Demo/.memory/fact.md", b"fact\n"),
    ]);
    t.tool("project_archive", json!({"path": "Projects/Demo"}));
    let archived = t.files();
    assert!(archived.iter().all(|(p, _)| !p.starts_with("Projects/")));
    let s = t.end().unwrap();
    let d = t.store.detail(CHAT, &s.turn_id, &t.root).unwrap();
    assert_eq!(d.files.len(), 3, "{:?}", rows(&s));
    for f in &d.files {
        assert_eq!(f.undo, UndoState::Unavailable);
        let why = f.undo_why.as_deref().unwrap();
        assert!(why.contains("project_unarchive"), "{why}");
    }
    let all: Vec<&str> = s.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(t.undo(&s, &all), [RevertResult::Unavailable; 3]);
    assert_eq!(t.files(), archived);
}
