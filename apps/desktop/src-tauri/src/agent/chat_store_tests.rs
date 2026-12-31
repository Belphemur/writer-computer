use super::*;
use tempfile::TempDir;

const ID: &str = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
const ID2: &str = "aaaaaaaa-0000-4000-8000-000000000002";

fn fixture(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/agent-chat-notes")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn vault() -> (TempDir, PathBuf) {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
    (d, root)
}

/// The basic golden note re-identified, with chosen frontmatter edits.
fn note(id: &str, project: Option<&str>, title: &str, updated: i64) -> String {
    let mut t = fixture("basic.md").replace(ID, id);
    t = t.replace("Plan the Q4 review", title);
    t = t.replace(
        "writer-chat-updated: 1794906785123",
        &format!("writer-chat-updated: {updated}"),
    );
    match project {
        Some(p) => t.replace("Projects/Demo", p),
        None => t.replace("writer-chat-project-path: Projects/Demo\n", ""),
    }
}

fn all(root: &Path) -> Vec<ChatSummary> {
    list(
        root,
        &ListOptions {
            scope: ListScope::All,
            include_archived: true,
            query: None,
        },
    )
    .unwrap()
}

#[test]
fn golden_notes_parse_to_the_shared_json() {
    for name in [
        "basic",
        "escape",
        "indented-marker",
        "props",
        "changes",
        "images",
        "subagents",
        "steer",
        "queued",
        "unsent",
        "branched",
        "canonical-json",
    ] {
        let (meta, body) = parse_note(&fixture(&format!("{name}.md"))).unwrap();
        let golden: Value = serde_json::from_str(&fixture(&format!("{name}.parsed.json"))).unwrap();
        assert_eq!(
            serde_json::to_value(&meta).unwrap(),
            golden["meta"],
            "{name} meta"
        );
        assert_eq!(
            serde_json::to_value(&body.turns).unwrap(),
            golden["turns"],
            "{name} turns"
        );
        assert_eq!(
            body.trimmed as u64,
            golden["trimmed"].as_u64().unwrap(),
            "{name} trimmed"
        );
    }
}

#[test]
fn handoff_comment_null_fields_and_zero_owner_epoch_parse_like_the_ts_twin() {
    let (_, body) = parse_note(&fixture("handoff-null-fields.md")).unwrap();
    let c = body.handoff.expect("handoff comment");
    assert_eq!(c.from, "dev-a");
    assert_eq!(c.from_name, None);
    assert_eq!(c.to, "dev-b");
    assert_eq!(c.epoch, 2);
    assert_eq!(c.reason, None);
    assert_eq!(c.summary, "Goal: carry on.");
    let line = c.comment_line();
    assert!(!line.contains("\"fromName\":null"), "{line}");
    assert!(!line.contains("\"reason\":null"), "{line}");

    let (meta, _) = parse_note(&fixture("owner-epoch-zero.md")).unwrap();
    assert_eq!(meta.owner.as_deref(), Some("dev-a"));
    assert_eq!(meta.owner_epoch, None, "epoch 0 is absent");
}

#[test]
fn an_empty_writer_chat_model_clears_the_saved_model() {
    let (_d, root) = vault();
    let md = note(
        ID,
        Some("Projects/Demo"),
        "Plan the Q4 review",
        1794906785123,
    );
    save(&root, ID, &md, None).unwrap();
    let (_, text) = load(&root, ID).unwrap();
    assert_eq!(
        meta_from_text(&text).unwrap().unwrap().model.as_deref(),
        Some("claude-sonnet-5-5")
    );
    let cleared = text.replace(
        "writer-chat-model: claude-sonnet-5-5",
        "writer-chat-model: \"\"",
    );
    save(&root, ID, &cleared, None).unwrap();
    let (_, after) = load(&root, ID).unwrap();
    assert_eq!(meta_from_text(&after).unwrap().unwrap().model, None);
    assert!(after.contains("writer-chat-model: \"\""), "{after}");
}

#[test]
fn escape_round_trip_and_structure_lines() {
    let t = "a\n## user · x\n> context: y\n<!-- writer:z\n\u{200B}## assistant · q\nplain > q";
    let e = escape_text(t);
    assert_eq!(e.split('\n').filter(|l| l.starts_with(ESCAPE)).count(), 4);
    let back: Vec<&str> = e.split('\n').map(unescape_line).collect();
    assert_eq!(back.join("\n"), t);
}

#[test]
fn names_and_ids() {
    assert!(is_valid_chat_id(ID));
    for bad in [
        "",
        "../x",
        "5328964b-5fe4-4e06-8843-5cf92bdc9e7",
        "zzzzzzzz-5fe4-4e06-8843-5cf92bdc9e7c",
        "5328964b/5fe4/4e06/8843/5cf92bdc9e7c",
    ] {
        assert!(!is_valid_chat_id(bad), "{bad}");
    }
    assert_eq!(slugify("Plan the Q4 review!"), "plan-the-q4-review");
    assert_eq!(slugify("日本語"), "chat");
    assert!(slugify(&"a".repeat(100)).len() <= 40);
    assert_eq!(
        file_name(1794906725123, "Plan the Q4 review", ID),
        "2026-11-17-0912-plan-the-q4-review-5328964b.md"
    );
}

#[test]
fn save_creates_in_the_project_and_loads_back() {
    let (_d, root) = vault();
    // the bytes are compared: this vault does not keep the two keys
    crate::vault_ops::keep_off_for_test(&root);
    let md = note(
        ID,
        Some("Projects/Demo"),
        "Plan the Q4 review",
        1794906785123,
    );
    let s = save(&root, ID, &md, None).unwrap();
    assert_eq!(
        s.path,
        "Projects/Demo/.chats/2026-11-17-0912-plan-the-q4-review-5328964b.md"
    );
    assert_eq!(s.project_path.as_deref(), Some("Projects/Demo"));
    assert_eq!(s.turn_count, 1);
    assert_eq!(
        s.preview.as_deref(),
        Some("Summarise the notes tagged #client.")
    );
    let (s2, text) = load(&root, ID).unwrap();
    assert_eq!(s, s2);
    assert_eq!(text, md);
    // No temp files left behind.
    let names: Vec<_> = std::fs::read_dir(root.join("Projects/Demo/.chats"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1);
}

#[test]
fn chats_dir_trims_the_shared_note_whitespace_set_from_the_project_path() {
    let (_d, root) = vault();
    std::fs::create_dir_all(root.join("Projects/Demo/.chats")).unwrap();
    assert_eq!(
        chats_dir(&root, Some("\u{FEFF}Projects/Demo")).unwrap(),
        chats_dir(&root, Some("Projects/Demo")).unwrap()
    );
    assert_eq!(
        chats_dir(&root, Some("\u{0085}")).unwrap(),
        chats_dir(&root, None).unwrap()
    );
}

#[test]
fn chats_without_a_project_live_under_dot_writer() {
    let (_d, root) = vault();
    let s = save(&root, ID, &note(ID, None, "Loose", 5), None).unwrap();
    assert!(s.path.starts_with(".writer/chats/"), "{}", s.path);
    assert_eq!(s.project_path, None);
    let only_root = list(
        &root,
        &ListOptions {
            scope: ListScope::Project(None),
            include_archived: false,
            query: None,
        },
    )
    .unwrap();
    assert_eq!(only_root.len(), 1);
}

#[test]
fn chat_notes_are_the_one_hidden_exception_of_the_index_and_never_visible() {
    // the index reads them (the scoped `chat` kind: links and the Chats search)...
    for rel in ["Projects/Demo/.chats/x.md", ".writer/chats/x.md"] {
        assert!(
            crate::index::paths::is_indexable_rel(Path::new(rel)),
            "{rel}"
        );
        assert!(is_chat_note_path(rel));
        // ...but they are not visible: the tree, Quick Open and the watcher's feed to the window
        assert!(!crate::code_files::rel_is_visible(Path::new(rel)), "{rel}");
    }
    assert!(!crate::index::paths::is_indexable_rel(Path::new(
        "Projects/Demo/.chats/assets/x.md"
    )));
    assert!(!is_chat_note_path("Projects/Demo/.chats/assets/x.md"));
}

#[test]
fn the_window_may_open_a_chat_note_under_a_dot_folder() {
    // "Reveal chat note": the editor reads it through `read_file`, which only needs the path to
    // be inside the workspace root (`WorkspaceState::authorize_path`), hidden or not.
    let (_d, root) = vault();
    let s = save(&root, ID, &note(ID, Some("Projects/Demo"), "T", 1), None).unwrap();
    let state = crate::state::WorkspaceState::default();
    *state.workspace_root.write() = Some(root.clone());
    let abs = root.join(&s.path);
    assert!(state.authorize_path(&abs).is_ok());
    assert!(crate::commands::fs::read_file_impl(abs.to_str().unwrap()).is_ok());
}

#[test]
fn save_rejects_mismatched_ids_missing_frontmatter_and_escaping_projects() {
    let (_d, root) = vault();
    assert!(save(&root, ID2, &note(ID, None, "x", 1), None).is_err());
    assert!(save(&root, ID, "just text", None).is_err());
    assert!(save(&root, "../../evil", "x", None).is_err());
    let escape = note(ID, Some("../outside"), "x", 1);
    assert!(save(&root, ID, &escape, None).is_err());
    let missing = note(ID, Some("Projects/Nope"), "x", 1);
    assert!(matches!(
        save(&root, ID, &missing, None),
        Err(ChatStoreError::NotFound(_))
    ));
    assert!(!root.join("../outside").exists());
}

#[test]
fn save_keeps_user_properties_and_action_state() {
    let (_d, root) = vault();
    save(
        &root,
        ID,
        &note(ID, Some("Projects/Demo"), "First title", 10),
        None,
    )
    .unwrap();
    // The user adds a property and a comment by hand, then renames and pins from the list.
    let abs = find(&root, ID).unwrap().unwrap();
    let hand = std::fs::read_to_string(&abs).unwrap().replacen(
        "writer-chat-pinned: false\n",
        "writer-chat-pinned: false\nowner: Ada # mine\n",
        1,
    );
    std::fs::write(&abs, hand).unwrap();
    action(&root, ID, ChatAction::Pin, None, true).unwrap();
    let renamed = action(&root, ID, ChatAction::Rename, Some("  My   plan "), true)
        .unwrap()
        .unwrap();
    assert_eq!(renamed.title, "My plan");
    assert!(
        renamed.path.ends_with("-my-plan-5328964b.md"),
        "{}",
        renamed.path
    );
    // A stale pane saves with the old title, unpinned, and new content.
    let mut stale = note(ID, Some("Projects/Demo"), "First title", 99);
    stale.push_str("\n## user · 2026-11-17 10:00\n\nnew message\n");
    let s = save(&root, ID, &stale, None).unwrap();
    assert_eq!(s.title, "My plan");
    assert!(s.pinned);
    assert_eq!(s.updated_at, 99);
    let (_, text) = load(&root, ID).unwrap();
    assert!(text.contains("owner: Ada # mine"));
    assert!(text.contains("new message"));
    assert!(text.contains("writer-chat-renamed: true"));
    assert_eq!(text.matches("writer-chat-id:").count(), 1);
}

#[test]
fn title_follows_the_pane_until_renamed() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, None, "Draft title", 1), None).unwrap();
    let s = save(&root, ID, &note(ID, None, "Better title", 2), None).unwrap();
    assert_eq!(s.title, "Better title");
}

#[test]
fn title_hint_names_a_chat_without_one() {
    let (_d, root) = vault();
    let md = note(ID, None, "x", 1).replace("writer-chat-title: x\n", "");
    let s = save(&root, ID, &md, Some("From hint")).unwrap();
    assert_eq!(s.title, "From hint");
}

#[test]
fn archive_pin_list_filters_and_search() {
    let (_d, root) = vault();
    save(
        &root,
        ID,
        &note(ID, Some("Projects/Demo"), "Quarterly review", 30),
        None,
    )
    .unwrap();
    save(&root, ID2, &note(ID2, None, "Groceries", 20), None).unwrap();
    let ids: Vec<_> = all(&root).iter().map(|c| c.chat_id.clone()).collect();
    assert_eq!(ids, [ID, ID2], "newest update first");

    let a = action(&root, ID2, ChatAction::Archive, None, true)
        .unwrap()
        .unwrap();
    assert!(a.archived);
    let opts = |include_archived, query: Option<&str>| ListOptions {
        scope: ListScope::All,
        include_archived,
        query: query.map(String::from),
    };
    assert_eq!(list(&root, &opts(false, None)).unwrap().len(), 1);
    assert_eq!(list(&root, &opts(true, None)).unwrap().len(), 2);
    assert!(
        !action(&root, ID2, ChatAction::Unarchive, None, true)
            .unwrap()
            .unwrap()
            .archived
    );

    // Title and first message are searched, every word must match, case-insensitively.
    assert_eq!(
        list(&root, &opts(true, Some("QUARTERLY"))).unwrap().len(),
        2 - 1
    );
    assert_eq!(
        list(&root, &opts(true, Some("notes tagged")))
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        list(&root, &opts(true, Some("quarterly nothing")))
            .unwrap()
            .len(),
        0
    );

    let p = action(&root, ID, ChatAction::Pin, None, true)
        .unwrap()
        .unwrap();
    assert!(p.pinned);
    assert!(
        !action(&root, ID, ChatAction::Unpin, None, true)
            .unwrap()
            .unwrap()
            .pinned
    );
}

#[test]
fn delete_removes_the_note() {
    let (_d, root) = vault();
    let s = save(&root, ID, &note(ID, None, "Gone", 1), None).unwrap();
    assert_eq!(
        action(&root, ID, ChatAction::Delete, None, true).unwrap(),
        None
    );
    assert!(!root.join(s.path).exists());
    assert!(matches!(load(&root, ID), Err(ChatStoreError::NotFound(_))));
    assert!(matches!(
        action(&root, ID, ChatAction::Pin, None, true),
        Err(ChatStoreError::NotFound(_))
    ));
}

const ASSETS: &str = ".writer/chats/assets";

/// A note of `id` whose first message carries the files at `paths` (vault-relative).
fn note_with_files(id: &str, project: Option<&str>, paths: &[&str]) -> String {
    let embeds: String = paths.iter().map(|p| format!("![[{p}]]\n")).collect();
    let text = note(id, project, "With files", 1)
        .replacen(
            "\"at\":1794906725123}",
            &format!("\"at\":1794906725123,\"images\":{}}}", json!(paths)),
            1,
        )
        .replacen("\nSummarise", &format!("\n{embeds}\nSummarise"), 1);
    let turns = parse_note(&text).unwrap().1.turns;
    assert_eq!(turns[0].images.as_ref().unwrap(), paths);
    text
}

fn put(root: &Path, rel: &str) -> PathBuf {
    let at = root.join(rel);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(&at, "x").unwrap();
    at
}

fn delete(root: &Path, id: &str) {
    action(root, id, ChatAction::Delete, None, true).unwrap();
}

/// A deleted chat takes the files only it names. One of the vault that was attached where it is, one
/// a branched chat names too and one no note names stay.
#[test]
fn delete_takes_the_chats_own_files_and_no_other() {
    let (_d, root) = vault();
    let own = put(&root, &format!("{ASSETS}/own.png"));
    let shared = put(&root, &format!("{ASSETS}/shared.pdf"));
    let unnamed = put(&root, &format!("{ASSETS}/unnamed.png"));
    let photo = put(&root, "Photos/map.png");
    let outside = put(&root, ".writer/other.png");
    let named = [
        format!("{ASSETS}/own.png"),
        format!("{ASSETS}/shared.pdf"),
        "Photos/map.png".into(),
        ".writer/other.png".into(),
        "../../out.png".into(),
        format!("{ASSETS}/gone.png"),
    ];
    let named: Vec<&str> = named.iter().map(String::as_str).collect();
    save(&root, ID, &note_with_files(ID, None, &named), None).unwrap();
    let branch = note_with_files(ID2, Some("Projects/Demo"), &named[1..2]);
    save(&root, ID2, &branch, None).unwrap();
    delete(&root, ID);
    assert!(!own.exists());
    for kept in [&shared, &unnamed, &photo, &outside] {
        assert!(kept.exists(), "{}", kept.display());
    }
    // the last chat that names it takes it, from another chat's folder too
    delete(&root, ID2);
    assert!(!shared.exists() && photo.exists());
}

/// A name the note cannot hold as it is: JSON writes its quote another way, the embed its bracket.
#[cfg(unix)]
#[test]
fn delete_keeps_a_shared_file_whose_name_is_written_another_way() {
    let (_d, root) = vault();
    let rel = format!("{ASSETS}/say \"hi\" [1].png");
    let shared = put(&root, &rel);
    let text = note_with_files(ID, None, &[&rel]);
    save(&root, ID, &text, None).unwrap();
    let encoded = rel
        .replace('"', "%22")
        .replace('[', "%5B")
        .replace(']', "%5D");
    let branch = note_with_files(ID2, None, &[&rel]);
    let branch = branch.replace(&format!("![[{rel}]]"), &format!("![](<{encoded}>)"));
    assert!(!branch.contains("say \"hi\""));
    save(&root, ID2, &branch, None).unwrap();
    delete(&root, ID);
    assert!(shared.exists());
    delete(&root, ID2);
    assert!(!shared.exists());
}

/// Another chat that cannot be read may name the files: they stay.
#[cfg(unix)]
#[test]
fn delete_keeps_the_files_while_another_chat_cannot_be_read() {
    let (_d, root) = vault();
    let rel = format!("{ASSETS}/own.png");
    let own = put(&root, &rel);
    save(&root, ID, &note_with_files(ID, None, &[&rel]), None).unwrap();
    // no text a note can hold
    let other = root.join(".writer/chats/other.md");
    std::fs::write(&other, b"\xff\xfe\xff").unwrap();
    delete(&root, ID);
    assert!(own.exists());
    std::fs::remove_file(other).unwrap();
    save(&root, ID2, &note_with_files(ID2, None, &[&rel]), None).unwrap();
    delete(&root, ID2);
    assert!(!own.exists(), "it was only the note that could not be read");
}

/// A chat with `own.png`, and the vault file `rel` with `text` in it: is the file there once the chat
/// is deleted?
fn stays_named_by(rel: &str, text: &str) -> bool {
    let (_d, root) = vault();
    let file = format!("{ASSETS}/own (1).png");
    let own = put(&root, &file);
    save(&root, ID, &note_with_files(ID, None, &[&file]), None).unwrap();
    std::fs::write(put(&root, rel), text).unwrap();
    delete(&root, ID);
    own.exists()
}

/// A picture of a chat that was embedded in a note is the note's too.
#[test]
fn delete_keeps_a_file_a_note_of_the_vault_names() {
    for (rel, text) in [
        ("Garden.md", "# Beds\n![[own (1).png]]\n"),
        (
            "Plans/Deep/Garden.md",
            "![[.writer/chats/assets/OWN (1).png|200]]",
        ),
        (
            "Garden.md",
            "![bed](.writer/chats/assets/own%20%281%29.png)",
        ),
        (
            "Garden.md",
            "![bed](<.writer/chats/assets/own \\(1\\).png>)",
        ),
        ("Beds.base", "views:\n  - image: own (1).png\n"),
        (
            "Beds.canvas",
            r#"{"nodes":[{"type":"file","file":".writer/chats/assets/own (1).png"}]}"#,
        ),
    ] {
        assert!(stays_named_by(rel, text), "{rel}: {text}");
    }
    assert!(!stays_named_by("Garden.md", "# Beds\nown (2).png"));
    // a note that cannot be read may name it
    let (_d, root) = vault();
    let file = format!("{ASSETS}/own.png");
    let own = put(&root, &file);
    save(&root, ID, &note_with_files(ID, None, &[&file]), None).unwrap();
    let garden = root.join("Garden.md");
    std::fs::write(&garden, b"\xff\xfe\xff").unwrap();
    delete(&root, ID);
    assert!(own.exists());
    // the embed is gone: the next chat that names the file takes it
    std::fs::write(&garden, "# Beds\n![[own.png]]").unwrap();
    save(&root, ID2, &note_with_files(ID2, None, &[&file]), None).unwrap();
    delete(&root, ID2);
    assert!(own.exists());
    std::fs::write(&garden, "# Beds").unwrap();
    save(&root, ID, &note_with_files(ID, None, &[&file]), None).unwrap();
    delete(&root, ID);
    assert!(!own.exists());
}

/// Another chat sent a message with the file, and its note is not saved yet.
#[test]
fn delete_keeps_a_file_another_chat_has_just_sent() {
    let (_d, root) = vault();
    let file = format!("{ASSETS}/own.png");
    let own = put(&root, &file);
    save(&root, ID, &note_with_files(ID, None, &[&file]), None).unwrap();
    // the chat itself sent it as well: that is no other chat
    attached(&root, ID, [file.as_str()].into_iter());
    attached(&root, ID2, [file.as_str()].into_iter());
    delete(&root, ID);
    assert!(own.exists());
    save(&root, ID2, &note_with_files(ID2, None, &[&file]), None).unwrap();
    delete(&root, ID2);
    assert!(!own.exists());
}

/// Another chat links to the file only in its text, written the way a link encodes it.
#[test]
fn delete_keeps_a_file_another_chat_links_to_encoded() {
    let (_d, root) = vault();
    let file = format!("{ASSETS}/Été à la mer.png");
    let shared = put(&root, &file);
    save(&root, ID, &note_with_files(ID, None, &[&file]), None).unwrap();
    let link = "[it](.writer/chats/assets/%C3%89t%C3%A9%20%C3%A0%20la%20mer.png)";
    let other =
        note(ID2, None, "Links", 1).replacen("\nSummarise", &format!("\n{link}\nSummarise"), 1);
    assert!(other.contains(link));
    save(&root, ID2, &other, None).unwrap();
    delete(&root, ID);
    assert!(shared.exists());
}

/// The vault is not looked through under the lock every save of a chat waits for.
#[test]
fn delete_takes_the_files_after_other_chats_can_be_saved() {
    struct Saves(PathBuf);
    impl Writes for Saves {
        fn wrote(&self, path: &Path) {
            if path.ends_with("own.png") {
                save(&self.0, ID2, &note(ID2, None, "Other", 1), None).unwrap();
            }
        }
    }
    let (_d, root) = vault();
    let file = format!("{ASSETS}/own.png");
    let own = put(&root, &file);
    save(&root, ID, &note_with_files(ID, None, &[&file]), None).unwrap();
    let expected = current_writer(&root, ID).unwrap();
    let on_write = Saves(root.clone());
    let delete = ChatAction::Delete;
    action_with(&root, ID, delete, None, true, &expected, None, &on_write).unwrap();
    assert!(!own.exists() && load(&root, ID2).is_ok());
}

/// A file a link stands for is not the chat's to delete.
#[cfg(unix)]
#[test]
fn delete_follows_no_link_to_a_file() {
    let (_d, root) = vault();
    let photo = put(&root, "Photos/map.png");
    let rel = format!("{ASSETS}/link.png");
    std::fs::create_dir_all(root.join(ASSETS)).unwrap();
    std::os::unix::fs::symlink(&photo, root.join(&rel)).unwrap();
    save(&root, ID, &note_with_files(ID, None, &[&rel]), None).unwrap();
    delete(&root, ID);
    assert!(photo.exists());
}

#[test]
fn rename_validates_the_title() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, None, "T", 1), None).unwrap();
    assert!(action(&root, ID, ChatAction::Rename, Some("   "), true).is_err());
    assert!(action(&root, ID, ChatAction::Rename, None, true).is_err());
}

#[test]
fn find_survives_a_cold_cache_and_ignores_foreign_files() {
    let (_d, root) = vault();
    let s = save(&root, ID, &note(ID, Some("Projects/Demo"), "T", 1), None).unwrap();
    forget(&root, ID);
    assert_eq!(find(&root, ID).unwrap().unwrap(), root.join(&s.path));
    // A foreign markdown file in a chats folder and a non-chat note do not break listing.
    std::fs::write(root.join("Projects/Demo/.chats/notes.md"), "# hello\n").unwrap();
    std::fs::write(
        root.join("Projects/Demo/.chats/broken.md"),
        "---\n: : :\n---\n",
    )
    .unwrap();
    assert_eq!(all(&root).len(), 1);
    // Hidden folders other than .chats and node_modules are not walked.
    std::fs::create_dir_all(root.join("node_modules/x/.chats")).unwrap();
    std::fs::write(
        root.join("node_modules/x/.chats/a-5328964b.md"),
        note(ID2, None, "N", 1),
    )
    .unwrap();
    assert_eq!(all(&root).len(), 1);
}

#[test]
fn unicode_title_and_cut_head_reads() {
    let (_d, root) = vault();
    let md = note(ID, None, "Café ☕ 日本語", 1);
    let s = save(&root, ID, &md, None).unwrap();
    assert_eq!(s.title, "Café ☕ 日本語");
    assert!(s.path.contains("-caf-5328964b.md"), "{}", s.path);
    // A head cut inside a multi-byte character still reads.
    let abs = root.join(&s.path);
    assert!(read_head(&abs, 700).is_ok());
}

fn big_note(turns: usize) -> String {
    let mut t = note(ID, None, "Big", 1);
    for i in 0..turns {
        t.push_str(&format!(
            "\n## user · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"u{i}\",\"at\":{i}}} -->\n\n{}\n",
            "x".repeat(2000)
        ));
    }
    t
}

#[test]
fn notes_are_bounded_oldest_first() {
    let text = big_note(100);
    let bounded = bound_note(&text, 20_000).unwrap();
    assert!(bounded.len() <= 20_000);
    let (_, body) = parse_note(&bounded).unwrap();
    assert!(body.trimmed > 0);
    assert_eq!(
        body.trimmed as usize + body.turns.len(),
        102,
        "2 from the golden note + 100"
    );
    assert_eq!(body.turns.last().unwrap().id, "u99", "newest kept");
    // Trimming twice accumulates.
    let again = bound_note(
        &format!(
            "{bounded}\n## user · 2026-11-17 09:12\n\n{}\n",
            "y".repeat(8000)
        ),
        20_000,
    )
    .unwrap();
    let (_, body2) = parse_note(&again).unwrap();
    assert!(body2.trimmed > body.trimmed);
    // Frontmatter survives.
    assert!(again.starts_with("---\nwriter-chat-id:"));
}

#[test]
fn bound_note_saturates_a_hand_edited_trimmed_count() {
    let mut t = note(ID, Some("Projects/Demo"), "Big", 1);
    let first = t.find("\n## user").unwrap();
    t.insert_str(
        first,
        "\n<!-- writer:trimmed {\"messages\":4294967295} -->\n",
    );
    for i in 0..5 {
        t.push_str(&format!(
            "\n## user · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"u{i}\",\"at\":{i}}} -->\n\n{}\n",
            "x".repeat(2000)
        ));
    }
    let b = bound_note(&t, 20_000).unwrap();
    assert!(b.len() <= 20_000);
    assert!(
        b.contains("writer:trimmed {\"messages\":4294967295}"),
        "the count stays at u32::MAX"
    );
    assert_eq!(parse_note(&b).unwrap().1.trimmed, u32::MAX);

    // the tight branch (the front-matter reserve leaves no room for the marker's 80-byte
    // padding) saturates the same way
    let head = &t[..crate::index::frontmatter::split(&t).body_start];
    let tight = format!(
        "{head}\n<!-- writer:trimmed {{\"messages\":4294967295}} -->\n\n## user · 2026-11-17 09:12\n"
    );
    let max = head.len() + 79;
    let b = bound_note(&tight, max).unwrap();
    assert!(b.len() <= max);
    assert!(b.contains("writer:trimmed {\"messages\":4294967295}"));
    assert_eq!(parse_note(&b).unwrap().1.trimmed, u32::MAX);
}

#[test]
fn a_single_oversized_message_is_cut_not_dropped() {
    let mut t = note(ID, None, "One", 1);
    t.push_str(&format!(
        "\n## user · 2026-11-17 09:12\n\n{}\n",
        "é".repeat(50_000)
    ));
    let first = t.find("\n## user").unwrap();
    let only_big = format!("{}{}", &t[..first], &t[t.rfind("\n## user").unwrap()..]);
    let b = bound_note(&only_big, 5_000).unwrap();
    assert!(b.len() <= 5_000);
    assert!(b.contains("writer:truncated") || b.contains("writer:trimmed"));
    assert!(parse_note(&b).is_ok());
}

#[test]
fn save_enforces_the_bound() {
    let (_d, root) = vault();
    let s = save(&root, ID, &big_note(700), None).unwrap();
    let len = std::fs::metadata(root.join(&s.path)).unwrap().len() as usize;
    assert!(len <= MAX_NOTE_BYTES);
}

#[test]
fn the_stamp_is_included_in_the_note_bound() {
    let (_d, root) = vault();
    std::fs::create_dir_all(root.join(".writer")).unwrap();
    std::fs::write(
        root.join(".writer/config"),
        "workspace.note-timestamps = true\n",
    )
    .unwrap();
    let mut md = note(ID, None, "Cap", 1);
    // one message past the bound: bound_note cuts it to exactly the limit
    md.push_str(&format!(
        "\n## user · 2026-11-17 09:12\n\n{}\n",
        "x".repeat(MAX_NOTE_BYTES + 2000)
    ));
    let s = save(&root, ID, &md, None).unwrap();
    let saved = std::fs::read_to_string(root.join(&s.path)).unwrap();
    assert!(saved.len() <= MAX_NOTE_BYTES, "{} bytes", saved.len());
    assert!(
        saved.starts_with("---\n"),
        "{}",
        &saved[..120.min(saved.len())]
    );
    assert!(
        saved.contains("created_at:"),
        "{}",
        &saved[..300.min(saved.len())]
    );
    assert!(saved.contains("writer:truncated") || saved.contains("writer:trimmed"));
    assert!(parse_note(&saved).is_ok());
}

#[test]
fn saving_the_same_oversized_chat_again_keeps_its_updated_at() {
    let (_d, root) = vault();
    std::fs::create_dir_all(root.join(".writer")).unwrap();
    std::fs::write(
        root.join(".writer/config"),
        "workspace.note-timestamps = true\n",
    )
    .unwrap();
    let mut md = note(ID, None, "Cap", 1);
    md.push_str(&format!(
        "\n## user · 2026-11-17 09:12\n\n{}\n",
        "x".repeat(MAX_NOTE_BYTES + 2000)
    ));
    let s = save(&root, ID, &md, None).unwrap();
    let first = std::fs::read_to_string(root.join(&s.path)).unwrap();
    assert!(first.len() <= MAX_NOTE_BYTES);
    // the same oversized input again retains the same content: updated_at does not advance
    let s2 = save(&root, ID, &md, None).unwrap();
    assert_eq!(s2.path, s.path);
    let second = std::fs::read_to_string(root.join(&s.path)).unwrap();
    assert_eq!(
        second, first,
        "an unchanged bounded save writes the same text"
    );
    // a change in the retained content still advances updated_at
    let changed = md.replace("xxxx", "yyyy");
    let _ = save(&root, ID, &changed, None).unwrap();
    let third = std::fs::read_to_string(root.join(&s.path)).unwrap();
    let updated_at = |text: &str| {
        patch::read_properties(text)
            .unwrap()
            .into_iter()
            .find(|p| p.name == "updated_at")
            .and_then(|p| p.value.as_str().map(str::to_string))
            .unwrap()
    };
    assert!(
        updated_at(&third) > updated_at(&first),
        "{} <= {}",
        updated_at(&third),
        updated_at(&first)
    );
}

/// A message the backend never took (`unsent`: a send still pending when Writer quit, or one that
/// was stopped or failed) is not history: a new session never receives it from the seed.
#[test]
fn the_replay_seed_leaves_out_a_message_the_backend_never_took() {
    let md = fixture("unsent.md");
    let turns = turns_of(&md);
    assert_eq!(turns.len(), 3);
    assert!(turns[2].unsent && !turns[0].unsent);
    let seed = replay_seed(&md, DEFAULT_REPLAY_TOKENS);
    assert!(seed.text.contains("User: List the notes."));
    assert!(seed.text.contains("Assistant: Two notes."));
    assert!(
        !seed.text.contains("Only the client ones."),
        "{}",
        seed.text
    );
    assert_eq!((seed.turns_included, seed.turns_total), (2, 2));
}

#[test]
fn replay_seed_matches_the_shared_goldens_generated_by_the_ts_twin() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/agent-chat-notes/replay-seed");
    for name in ["unsent", "branched", "attached", "attached-in-project"] {
        let md = std::fs::read_to_string(dir.join(format!("{name}.md")))
            .unwrap_or_else(|e| panic!("{name}.md: {e}"));
        let expected =
            std::fs::read_to_string(dir.join(format!("{name}.txt"))).unwrap_or_else(|e| {
                panic!("{name}.txt: {e} (run the TS test with WRITER_UPDATE_GOLDEN=1)")
            });
        assert_eq!(replay_seed(&md, 1_000).text, expected, "{name}");
    }
}

#[test]
fn replay_seed_is_capped_and_keeps_the_newest() {
    let mut t = note(ID, None, "R", 1);
    for i in 0..60 {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        t.push_str(&format!(
            "\n## {role} · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"r{i}\",\"at\":{i}}} -->\n\nmessage {i} {}\n",
            "w".repeat(400)
        ));
    }
    let seed = replay_seed(&t, 1_000);
    assert!(seed.turns_included > 0 && seed.turns_included < seed.turns_total);
    assert!(seed.text.contains("message 59"));
    assert!(!seed.text.contains("message 3 "));
    assert!(seed.estimated_tokens <= 1_100, "{}", seed.estimated_tokens);
    assert!(seed.text.starts_with("[Resumed from notes]"));
    let full = replay_seed(&fixture("basic.md"), DEFAULT_REPLAY_TOKENS);
    assert_eq!(full.turns_included, full.turns_total);
    assert!(full.text.contains("User: Summarise the notes"));
    assert!(full.text.contains("Assistant: Here is the summary."));
    assert!(!full.text.contains("writer:tools"));
}

#[test]
fn missing_session_errors_are_recognised_loosely() {
    for m in [
        "No conversation found with session ID: abc",
        "Error: conversation not found",
        "Session abc123 not found",
    ] {
        assert!(is_session_missing(m), "{m}");
    }
    for m in ["rate limited", "Invalid API key", ""] {
        assert!(!is_session_missing(m), "{m}");
    }
}

#[test]
fn transcript_markdown_has_no_metadata() {
    let md = transcript_markdown(&fixture("basic.md"));
    assert!(md.starts_with("**user**\n\nSummarise"));
    assert!(!md.contains("writer-chat"));
    assert!(!md.contains("context:"));
}

#[test]
fn auto_title_applies_once_survives_a_stale_save_and_renames_the_file() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, None, "First message cut", 1), None).unwrap();
    let s = action(
        &root,
        ID,
        ChatAction::AutoTitle,
        Some("Q4 review plan"),
        true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(s.title, "Q4 review plan");
    assert_eq!(s.title_source, TitleSource::Auto);
    assert!(
        s.path.ends_with("-q4-review-plan-5328964b.md"),
        "{}",
        s.path
    );
    // one automatic attempt: a second one changes nothing
    let again = action(&root, ID, ChatAction::AutoTitle, Some("Other words"), true)
        .unwrap()
        .unwrap();
    assert_eq!(again.title, "Q4 review plan");
    // a pane that still has the placeholder saves: the title stays
    let stale = save(&root, ID, &note(ID, None, "First message cut", 5), None).unwrap();
    assert_eq!(stale.title, "Q4 review plan");
    assert_eq!(stale.title_source, TitleSource::Auto);
    assert_eq!(stale.path, s.path, "found by its id, wherever it is now");
    let (_, text) = load(&root, ID).unwrap();
    assert_eq!(text.matches("writer-chat-title-auto: true").count(), 1);
    assert!(!text.contains("writer-chat-renamed"));
}

#[test]
fn auto_title_never_overwrites_a_user_title_and_a_user_rename_beats_an_auto_one() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, None, "Draft", 1), None).unwrap();
    action(&root, ID, ChatAction::Rename, Some("Mine"), true).unwrap();
    let s = action(&root, ID, ChatAction::AutoTitle, Some("Robot title"), true)
        .unwrap()
        .unwrap();
    assert_eq!(s.title, "Mine");
    assert_eq!(s.title_source, TitleSource::User);

    save(&root, ID2, &note(ID2, None, "Draft", 1), None).unwrap();
    action(&root, ID2, ChatAction::AutoTitle, Some("Robot title"), true).unwrap();
    let r = action(&root, ID2, ChatAction::Rename, Some("Human title"), true)
        .unwrap()
        .unwrap();
    assert_eq!(r.title, "Human title");
    assert_eq!(r.title_source, TitleSource::User);
    assert!(action(&root, ID2, ChatAction::AutoTitle, Some("  "), true).is_ok());
}

#[test]
fn auto_title_rejects_an_empty_title_and_keeps_the_placeholder() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, None, "Draft", 1), None).unwrap();
    assert!(action(&root, ID, ChatAction::AutoTitle, Some("  "), true).is_err());
    let s = all(&root).pop().unwrap();
    assert_eq!(s.title, "Draft");
    assert_eq!(s.title_source, TitleSource::None);
}

#[test]
fn regenerate_overwrites_a_user_title_as_an_auto_one_and_a_later_rename_wins() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, None, "Draft", 1), None).unwrap();
    action(&root, ID, ChatAction::Rename, Some("Mine"), true).unwrap();
    let s = action(
        &root,
        ID,
        ChatAction::RegenerateTitle,
        Some("Q4 review plan"),
        true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(s.title, "Q4 review plan");
    assert_eq!(s.title_source, TitleSource::Auto);
    assert!(
        s.path.ends_with("-q4-review-plan-5328964b.md"),
        "{}",
        s.path
    );
    let (_, text) = load(&root, ID).unwrap();
    assert_eq!(text.matches("writer-chat-title-auto: true").count(), 1);
    assert!(!text.contains("writer-chat-renamed"), "{text}");
    // a stale pane that still holds the user's flags cannot bring the old title back
    let stale = save(&root, ID, &note(ID, None, "Mine", 9), None).unwrap();
    assert_eq!(stale.title, "Q4 review plan");
    assert_eq!(stale.title_source, TitleSource::Auto);
    // regenerating again replaces an automatic title too (AutoTitle would not)
    let again = action(&root, ID, ChatAction::RegenerateTitle, Some("Fresh"), true)
        .unwrap()
        .unwrap();
    assert_eq!(again.title, "Fresh");
    // a manual rename wins afterwards
    let r = action(&root, ID, ChatAction::Rename, Some("Human"), true)
        .unwrap()
        .unwrap();
    assert_eq!(
        (r.title.as_str(), r.title_source),
        ("Human", TitleSource::User)
    );
}

#[test]
fn regenerate_rejects_an_empty_title_and_keeps_the_user_title() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, None, "Draft", 1), None).unwrap();
    action(&root, ID, ChatAction::Rename, Some("Mine"), true).unwrap();
    assert!(action(&root, ID, ChatAction::RegenerateTitle, Some(" "), true).is_err());
    let s = all(&root).pop().unwrap();
    assert_eq!(
        (s.title.as_str(), s.title_source),
        ("Mine", TitleSource::User)
    );
}

#[test]
fn a_user_message_with_images_keeps_their_paths_and_leaves_the_embeds_out_of_its_text() {
    let body = "## user · 2026-11-17 09:12\n\
<!-- writer:msg {\"id\":\"m1\",\"at\":1,\"images\":[\".writer/chats/assets/a b.png\",\"pics/c.png\"]} -->\n\n\
![[.writer/chats/assets/a b.png]]\n![[pics/c.png]]\n\n\
what is this?\n\n\
> context: [[Plan]]\n\n\
## assistant · 2026-11-17 09:13\n<!-- writer:msg {\"id\":\"m2\",\"at\":2} -->\n\nA chart.\n";
    let parsed = parse_body(body);
    let user = &parsed.turns[0];
    assert_eq!(user.text, "what is this?");
    assert_eq!(user.context.as_deref(), Some("[[Plan]]"));
    assert_eq!(
        user.images.as_deref(),
        Some(
            &[
                ".writer/chats/assets/a b.png".to_string(),
                "pics/c.png".to_string()
            ][..]
        )
    );
    assert_eq!(parsed.turns[1].images, None);
    // a text line that looks like an embed stays text when the message has no images
    let plain = parse_body(
        "## user · 2026-11-17 09:12\n<!-- writer:msg {\"id\":\"m1\",\"at\":1} -->\n\n![[x.png]]\n",
    );
    assert_eq!(plain.turns[0].text, "![[x.png]]");
    assert_eq!(plain.turns[0].images, None);
}

#[test]
fn a_chat_note_whose_front_matter_leaves_no_room_is_refused() {
    let (_d, root) = vault();
    std::fs::create_dir_all(root.join(".writer")).unwrap();
    std::fs::write(
        root.join(".writer/config"),
        "workspace.note-timestamps = true\n",
    )
    .unwrap();
    let base = note(ID2, None, "Huge", 1);
    let closing = base.find("\n---\n").unwrap() + 1;
    let prefix = &base[..closing];
    let suffix = &base[closing..];
    // with the stamp's two keys the front matter crosses the limit, leaving no room for the
    // closing fence and marker
    let pad = MAX_NOTE_BYTES - 50 - prefix.len() - 12;
    let md = format!("{prefix}big: \"{}\"\n{suffix}", "x".repeat(pad));
    let e = save(&root, ID2, &md, None).unwrap_err();
    assert!(e.to_string().contains("front matter"), "{e}");
    assert!(find(&root, ID2).unwrap().is_none());
}

#[test]
fn bound_note_drops_the_session_list_before_the_newest_messages() {
    let mut t = note(ID, None, "Big", 1);
    for i in 0..10 {
        t.push_str(&format!(
            "\n## user · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"s{i}\",\"at\":{i}}} -->\n\nmessage-{i} {}\n",
            "x".repeat(200)
        ));
    }
    let list = format!(
        r#"<!-- writer:session-changes {{"files":[{{"path":"{}","status":"modified","added":1,"removed":0}}]}} -->"#,
        "a".repeat(4000)
    );
    let before_first_message = t.find("\n## user").unwrap();
    t.insert_str(before_first_message, &format!("\n{list}\n"));
    let b = bound_note(&t, 2_000).unwrap();
    assert!(b.len() <= 2_000, "{} bytes", b.len());
    let (_, body) = parse_note(&b).unwrap();
    assert!(body.trimmed > 0, "the trimmed count is recorded");
    assert_eq!(body.turns.last().unwrap().id, "s9", "newest kept");
    assert!(!b.contains("message-0"), "oldest dropped");
    assert!(
        !b.contains("session-changes"),
        "the list is dropped to make room"
    );
    assert!(b.starts_with("---\nwriter-chat-id:"));
}

#[test]
fn bound_note_cuts_from_the_front_of_the_body_when_the_front_matter_is_near_the_max() {
    let mut t = note(ID, None, "Cap", 1);
    t.push_str(&format!(
        "\n## user · 2026-11-17 09:12\nOLDEST {}\n",
        "o".repeat(200)
    ));
    t.push_str(&format!(
        "\n## user · 2026-11-17 09:12\n{} NEWEST-END\n",
        "n".repeat(200)
    ));
    let body_start = crate::index::frontmatter::split(&t).body_start;
    // near the limit the body has only a few dozen bytes: not even a message header survives,
    // so the save is refused like oversized front matter instead of replaying nothing
    let too_small = body_start + TRUNCATED_TAIL_LEN + 30;
    let err = bound_note(&t, too_small).unwrap_err();
    assert!(err.to_string().contains("front matter"), "{err}");
    // with room for the newest header and its tail, the newest message survives
    let max = body_start + TRUNCATED_TAIL_LEN + 400;
    let b = bound_note(&t, max).unwrap();
    assert!(b.len() <= max, "{} bytes > {max}", b.len());
    assert!(b.starts_with("---\nwriter-chat-id:"), "front matter intact");
    let (_, body) = parse_note(&b).unwrap();
    assert!(!body.turns.is_empty(), "the bounded chat replays a message");
    assert!(b.contains("NEWEST-END"), "newest tail kept");
    assert!(!b.contains("OLDEST"), "oldest dropped");
    assert!(parse_note(&b).is_ok());
}

const TRUNCATED_TAIL_LEN: usize = "\n\n<!-- writer:truncated -->\n".len();

#[test]
fn a_refused_chat_save_does_not_record_a_write() {
    let (_d, root) = vault();
    std::fs::create_dir_all(root.join(".writer")).unwrap();
    std::fs::write(
        root.join(".writer/config"),
        "workspace.note-timestamps = true\n",
    )
    .unwrap();
    let base = note(ID2, None, "Huge", 1);
    let closing = base.find("\n---\n").unwrap() + 1;
    let prefix = &base[..closing];
    let suffix = &base[closing..];
    let pad = MAX_NOTE_BYTES - 50 - prefix.len() - 12;
    let md = format!("{prefix}big: \"{}\"\n{suffix}", "x".repeat(pad));
    let wrote = std::cell::RefCell::new(Vec::<std::path::PathBuf>::new());
    let on_write = |p: &std::path::Path| wrote.borrow_mut().push(p.to_path_buf());
    let e = save_with(&root, ID2, &md, None, &ExpectedWriter::none(), &on_write).unwrap_err();
    assert!(e.to_string().contains("front matter"), "{e}");
    assert!(wrote.borrow().is_empty(), "a refused save wrote nothing");
}

#[test]
fn bound_note_keeps_the_session_changes_list_it_trims_around() {
    let list = r#"<!-- writer:session-changes {"files":[{"path":"a.md","status":"modified","added":1,"removed":0}]} -->"#;
    let mut t = big_note(700);
    let before_first_message = t.find("\n## user").unwrap();
    t.insert_str(before_first_message, &format!("\n{list}\n"));
    let b = bound_note(&t, 20_000).unwrap();
    assert!(b.len() <= 20_000);
    assert!(b.contains("writer:trimmed"));
    assert!(b.contains(list), "the list survives a trim");
    assert!(parse_note(&b).is_ok());
}

const PARENT_ID: &str = "7c1e5b2a-0d3f-4c55-9a77-2f6f0c1b9e10";

/// The `branched-from` property of a note, as written.
fn link_of(text: &str) -> String {
    let props = patch::read_properties(text).unwrap();
    prop_str(&props, PROP_BRANCHED_FROM).expect("a branched-from property")
}

/// A branched chat's note as the pane writes it (`chat-note.ts`).
fn child(id: &str, parent: &str, parent_stem: &str) -> String {
    note(id, Some("Projects/Demo"), "Child", 5).replacen(
        "---\n\n",
        &format!(
            "branched-from: \"[[{parent_stem}]]\"\nwriter-chat-parent: {parent}\nwriter-chat-branch-message: m-user-1\nwriter-chat-branched-at: 1794907000000\n---\n\n"
        ),
        1,
    )
}

#[test]
fn the_parent_property_round_trips_through_the_note_and_the_summary() {
    let (_d, root) = vault();
    let parent = save(
        &root,
        PARENT_ID,
        &note(PARENT_ID, Some("Projects/Demo"), "Parent", 1),
        None,
    )
    .unwrap();
    let stem = parent
        .path
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".md")
        .to_string();
    let md = child(ID, PARENT_ID, &stem);
    let s = save(&root, ID, &md, None).unwrap();
    assert_eq!(s.parent_id.as_deref(), Some(PARENT_ID));
    assert_eq!(s.branch_message.as_deref(), Some("m-user-1"));
    assert_eq!(s.branched_at, Some(1794907000000));
    // the front matter holds the wiki-link property, quoted, once
    let (_, text) = load(&root, ID).unwrap();
    assert_eq!(text.matches("branched-from: \"[[").count(), 1, "{text}");
    assert_eq!(link_of(&text), format!("[[{stem}]]"));
    // a chat that was not branched has none of it
    assert_eq!(parent.parent_id, None);
    assert!(!load(&root, PARENT_ID).unwrap().1.contains("branched-from"));
    // the children of a chat are the summaries that name it
    let kids: Vec<String> = all(&root)
        .into_iter()
        .filter(|c| c.parent_id.as_deref() == Some(PARENT_ID))
        .map(|c| c.chat_id)
        .collect();
    assert_eq!(kids, vec![ID.to_string()]);
    // a later pane save (it carries the property again) neither duplicates nor drops it
    let again = save(&root, ID, &child(ID, PARENT_ID, "stale-name"), None).unwrap();
    assert_eq!(again.parent_id.as_deref(), Some(PARENT_ID));
    let (_, text) = load(&root, ID).unwrap();
    assert_eq!(text.matches("branched-from:").count(), 1);
    assert!(
        text.contains(&format!("[[{stem}]]")),
        "an existing link is the rename's, not the pane's"
    );
}

/// The app's rename of a chat file: `relocate::move_path_filtered` over the vault's index,
/// skipping chat-note referrers (their links are the ownership-aware `relink_children`'s).
struct Relocating<'a> {
    root: &'a Path,
    index: &'a crate::index::Index,
}

impl Writes for Relocating<'_> {
    fn wrote(&self, _: &Path) {}
    fn rename(&self, _: &Path, from: &Path, to: &Path, _: Option<&str>) -> std::io::Result<bool> {
        crate::relocate::move_path_filtered(
            self.root,
            Some(self.index),
            crate::relocate::MoveScope::Authorized,
            &from.to_string_lossy(),
            &to.to_string_lossy(),
            crate::relocate::LinkEdits::ExceptChatNotes,
        )
        .map(|m| m.links_updated)
        .map_err(std::io::Error::other)
    }
}

#[test]
fn renaming_a_chat_through_relocate_rewrites_the_link_of_its_children_and_nothing_else() {
    let (_d, root) = vault();
    let parent = save(
        &root,
        PARENT_ID,
        &note(PARENT_ID, Some("Projects/Demo"), "Parent", 1),
        None,
    )
    .unwrap();
    let old_stem = parent
        .path
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".md")
        .to_string();
    save(&root, ID, &child(ID, PARENT_ID, &old_stem), None).unwrap();
    // a grandchild and an unrelated chat
    let kid_stem = |id: &str| {
        find(&root, id)
            .unwrap()
            .unwrap()
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    };
    save(&root, ID2, &child(ID2, ID, &kid_stem(ID)), None).unwrap();
    let other = "bbbbbbbb-0000-4000-8000-000000000009";
    save(
        &root,
        other,
        &note(other, Some("Projects/Demo"), "Other", 1),
        None,
    )
    .unwrap();
    let before_other = load(&root, other).unwrap().1;
    // the rename is the app's one: `relocate`, which rewrites each child's `branched-from`
    let data = TempDir::new().unwrap();
    let index = crate::index::Index::open_for_cli(&root, Some(data.path())).unwrap();
    let writes = Relocating {
        root: &root,
        index: &index,
    };

    let renamed = action_with(
        &root,
        PARENT_ID,
        ChatAction::Rename,
        Some("A better name"),
        true,
        &ExpectedWriter::none(),
        None,
        &writes,
    )
    .unwrap()
    .unwrap();
    let new_stem = renamed
        .path
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".md")
        .to_string();
    assert_ne!(new_stem, old_stem, "the file follows the title");
    let link_of = |id: &str| link_of(&load(&root, id).unwrap().1);
    assert_eq!(link_of(ID), format!("[[{new_stem}]]"));
    // the link still resolves: it names a file that exists
    assert!(root
        .join("Projects/Demo/.chats")
        .join(format!("{new_stem}.md"))
        .is_file());
    // the grandchild points at the child, whose name did not change
    assert_eq!(link_of(ID2), format!("[[{}]]", kid_stem(ID)));
    assert_eq!(load(&root, other).unwrap().1, before_other);
    // renaming the child rewrites the grandchild, not the child's own link
    index.refresh_blocking().unwrap();
    action_with(
        &root,
        ID,
        ChatAction::Rename,
        Some("Renamed child"),
        true,
        &ExpectedWriter::none(),
        None,
        &writes,
    )
    .unwrap();
    assert_eq!(link_of(ID2), format!("[[{}]]", kid_stem(ID)));
    assert_eq!(link_of(ID), format!("[[{new_stem}]]"));
    // the identity (the id) never moved
    assert_eq!(
        load(&root, ID).unwrap().0.parent_id.as_deref(),
        Some(PARENT_ID)
    );
}

#[test]
fn a_search_hit_s_path_names_its_chat() {
    let (_d, root) = vault();
    let s = save(&root, ID, &note(ID, Some("Projects/Demo"), "T", 1), None).unwrap();
    assert_eq!(summary_of_path(&root, &s.path).unwrap().chat_id, ID);
    assert!(summary_of_path(&root, "Projects/Demo/readme.md").is_err());
    assert!(summary_of_path(&root, "Projects/Demo/.chats/gone.md").is_err());
}

#[test]
fn a_replay_of_turns_up_to_a_message_is_capped_like_the_resume_replay() {
    let md = fixture("basic.md");
    let all = turns_of(&md);
    let up = turns_through(&md, Some("m-user-1")).unwrap();
    assert_eq!((all.len(), up.len()), (2, 1));
    assert!(turns_through(&md, Some("nope")).is_none());
    let seed = replay_of(&up, 8_000, "intro", None);
    assert!(seed.text.starts_with("intro") && seed.text.contains("User: Summarise"));
    assert!(!seed.text.contains("Assistant:"));
    // the one cap: the resume replay is the same function over every turn
    assert_eq!(
        replay_seed(&md, 8_000),
        replay_of(&all, 8_000, replay_intro(), None)
    );
}

#[test]
fn the_link_is_set_from_the_parents_current_name_even_when_it_was_renamed_before_the_first_save() {
    let (_d, root) = vault();
    save(
        &root,
        PARENT_ID,
        &note(PARENT_ID, Some("Projects/Demo"), "Parent", 1),
        None,
    )
    .unwrap();
    // the pane branched while the parent was "Parent"; the parent is renamed before the child saves
    let first = load(&root, PARENT_ID).unwrap().0.path;
    action(&root, PARENT_ID, ChatAction::Rename, Some("Renamed"), true).unwrap();
    let now = load(&root, PARENT_ID).unwrap().0.path;
    assert_ne!(first, now);
    let stem = now
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".md")
        .to_string();
    // the pane sends only the parent's id: no link at all
    let pane = note(ID, Some("Projects/Demo"), "Child", 5).replacen(
        "---\n\n",
        &format!("writer-chat-parent: {PARENT_ID}\nwriter-chat-branch-message: m-user-1\nwriter-chat-branched-at: 1794907000000\n---\n\n"),
        1,
    );
    save(&root, ID, &pane, None).unwrap();
    assert_eq!(link_of(&load(&root, ID).unwrap().1), format!("[[{stem}]]"));
    // a stale link in a first save is replaced as well
    let other = "bbbbbbbb-0000-4000-8000-000000000008";
    save(&root, other, &child(other, PARENT_ID, "stale-name"), None).unwrap();
    assert_eq!(
        link_of(&load(&root, other).unwrap().1),
        format!("[[{stem}]]")
    );
}

#[test]
fn saving_an_existing_child_never_looks_for_its_parent_again() {
    let (_d, root) = vault();
    save(
        &root,
        PARENT_ID,
        &note(PARENT_ID, Some("Projects/Demo"), "Parent", 1),
        None,
    )
    .unwrap();
    save(&root, ID, &child(ID, PARENT_ID, "x"), None).unwrap();
    let before = link_of(&load(&root, ID).unwrap().1);
    // the link is edited under it while the parent is present: a first save would put it right,
    // a later one (no search for the parent) leaves it alone
    let path = root.join(load(&root, ID).unwrap().0.path);
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace(&before, "[[hand edited]]")).unwrap();
    save(&root, ID, &child(ID, PARENT_ID, "x"), None).unwrap();
    assert_eq!(link_of(&load(&root, ID).unwrap().1), "[[hand edited]]");
    // and the child of a deleted parent keeps its link and its parent id
    action(&root, PARENT_ID, ChatAction::Delete, None, true).unwrap();
    let s = save(&root, ID, &child(ID, PARENT_ID, "x"), None).unwrap();
    assert_eq!(s.parent_id.as_deref(), Some(PARENT_ID));
    assert_eq!(link_of(&load(&root, ID).unwrap().1), "[[hand edited]]");
}

#[test]
fn the_replay_seed_keeps_the_branch_summary_even_when_the_older_turns_are_omitted() {
    let long = "word ".repeat(600);
    let mut md = String::from("---\nwriter-chat-id: x\n---\n\n");
    md.push_str(
        "## user · 2026-12-01 09:12\n<!-- writer:msg {\"id\":\"u1\",\"at\":1,\"summaries\":[{\"chatId\":\"p\",\"title\":\"Plan the review\",\"text\":\"## Goal\\nship the review by Friday\",\"replay\":false}]} -->\n\ncarry on\n\n",
    );
    for i in 0..12 {
        md.push_str(&format!(
            "## assistant · 2026-12-01 09:12\n<!-- writer:msg {{\"id\":\"a{i}\",\"at\":{i}}} -->\n\n{long}{i}\n\n## user · 2026-12-01 09:12\n<!-- writer:msg {{\"id\":\"u{i}\",\"at\":{i}}} -->\n\n{long}{i}\n\n"
        ));
    }
    let seed = replay_seed(&md, 2_000);
    assert!(
        seed.turns_included < seed.turns_total,
        "older turns are omitted"
    );
    assert!(
        seed.text.contains("branched from \"Plan the review\""),
        "{}",
        seed.text
    );
    assert!(seed.text.contains("ship the review by Friday"));
    // it is a share of the budget, not all of it
    assert!(seed.estimated_tokens <= 2_100, "{}", seed.estimated_tokens);
    // a chat that was not branched has no preamble
    assert!(!replay_seed(&md.replace("summaries", "nothing"), 2_000)
        .text
        .contains("branched from"));
}

/// A mover whose rename went through and then reported a failure (a rollback that failed).
struct MovedThenFailed;

impl Writes for MovedThenFailed {
    fn wrote(&self, _: &Path) {}
    fn rename(&self, _: &Path, from: &Path, to: &Path, _: Option<&str>) -> std::io::Result<bool> {
        std::fs::rename(from, to)?;
        Err(std::io::Error::other("rollback failed"))
    }
}

#[test]
fn a_move_that_went_through_before_it_failed_is_remembered_at_its_new_name() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, Some("Projects/Demo"), "T", 1), None).unwrap();
    let done = action_with(
        &root,
        ID,
        ChatAction::Rename,
        Some("New name"),
        true,
        &ExpectedWriter::none(),
        None,
        &MovedThenFailed,
    )
    .unwrap()
    .unwrap();
    assert!(root.join(&done.path).is_file());
    assert!(done.path.contains("new-name"), "{}", done.path);
    forget(&root, ID);
    assert_eq!(find(&root, ID).unwrap().unwrap(), root.join(&done.path));
}

/// A vault with a chat whose body links `[[Alpha]]` (and the notes the tests move), an index over
/// it, and the pane's text of the chat.
fn chat_with_links(
    links: &str,
    notes: &[&str],
) -> (TempDir, PathBuf, crate::index::Index, TempDir, String) {
    let (d, root) = vault();
    let pane = note(ID, Some("Projects/Demo"), "T", 1).replace(
        "Summarise the notes tagged #client.",
        &format!("Summarise {links} please."),
    );
    save(&root, ID, &pane, None).unwrap();
    for n in notes {
        std::fs::write(root.join(format!("{n}.md")), format!("# {n}\n")).unwrap();
    }
    let data = TempDir::new().unwrap();
    let index = crate::index::Index::open_for_cli(&root, Some(data.path())).unwrap();
    (d, root, index, data, pane)
}

/// Move through `plan` and `apply`, as `writer move` does (no `move_path`).
fn cli_move(root: &Path, index: &crate::index::Index, from: &str, to: &str) {
    index.refresh_blocking().unwrap();
    let p = crate::relocate::plan(root, index, from, to, true).unwrap();
    crate::relocate::apply(&p).unwrap();
}

fn body_text(root: &Path) -> String {
    let t = load(root, ID).unwrap().1;
    t[crate::index::frontmatter::split(&t).body_start..].to_string()
}

#[test]
fn a_save_keeps_the_links_a_cli_move_rewrote_in_a_busy_chat() {
    let (_d, root, index, _data, pane) = chat_with_links("[[Alpha]]", &["Alpha"]);
    cli_move(&root, &index, "Alpha.md", "Beta.md");
    assert!(body_text(&root).contains("[[Beta]]"));
    // the pane ran a turn meanwhile and saves its older text, with a new message after it
    let busier = format!("{}\n## user\n\nand [[Alpha]] again\n", pane.trim_end());
    save(&root, ID, &busier, None).unwrap();
    let after = body_text(&root);
    assert!(after.contains("Summarise [[Beta]] please."), "{after}");
    // a link the pane added keeps its own target: it names whatever Alpha is now
    assert!(after.contains("and [[Alpha]] again"), "{after}");
}

#[test]
fn every_save_while_the_pane_has_not_adopted_keeps_the_rewrite() {
    let (_d, root, index, _data, pane) = chat_with_links("[[Alpha]]", &["Alpha"]);
    cli_move(&root, &index, "Alpha.md", "Beta.md");
    // a turn streams: the pane saves again and again, each time its own text, grown
    let mut text = pane.trim_end().to_string();
    for n in 0..3 {
        text = format!("{text}\n\n## user\n\nmore {n}\n");
        save(&root, ID, &text, None).unwrap();
        let after = body_text(&root);
        assert!(
            after.contains("Summarise [[Beta]] please."),
            "save {n}: {after}"
        );
        assert!(after.contains(&format!("more {n}")), "save {n}: {after}");
    }
}

#[test]
fn a_hand_edit_that_shifts_the_links_leaves_the_panes_text_alone() {
    let (_d, root, _index, _data, pane) = chat_with_links("[[Alpha]]", &["Alpha"]);
    // someone typed a line above the link in the note: not a retargeted link, positions shift
    let at = find(&root, ID).unwrap().unwrap();
    let disk = std::fs::read_to_string(&at).unwrap();
    std::fs::write(
        &at,
        disk.replace("Summarise [[Alpha]]", "Please summarise [[Alpha]]"),
    )
    .unwrap();
    let busier = format!("{}\n\n## user\n\nnext\n", pane.trim_end());
    save(&root, ID, &busier, None).unwrap();
    let after = body_text(&root);
    assert!(after.contains("Summarise [[Alpha]] please."), "{after}");
    assert!(after.contains("next"), "{after}");
}

#[test]
fn a_retry_that_rewrote_the_linked_message_is_not_retargeted() {
    let (_d, root, index, _data, pane) = chat_with_links("[[Alpha]]", &["Alpha"]);
    cli_move(&root, &index, "Alpha.md", "Beta.md");
    // the pane edited the message before the link: its positions no longer match the baseline
    let retried = pane.replace("Summarise [[Alpha]]", "Re-read [[Alpha]]");
    save(&root, ID, &retried, None).unwrap();
    let after = body_text(&root);
    assert!(after.contains("Re-read [[Alpha]] please."), "{after}");
}

#[test]
fn a_carried_link_keeps_the_disks_preview() {
    let (_d, root, index, _data, pane) = chat_with_links("[[Alpha]]", &["Alpha"]);
    cli_move(&root, &index, "Alpha.md", "Beta.md");
    let disk_preview = load(&root, ID).unwrap().0.preview;
    save(&root, ID, &pane, None).unwrap();
    let (summary, _) = load(&root, ID).unwrap();
    assert_eq!(summary.preview, disk_preview);
    assert!(!summary.preview.unwrap_or_default().contains("[[Alpha]]"));
}

#[test]
fn each_window_holds_its_own_baseline() {
    let (_d, root, index, _data, pane) = chat_with_links("[[Alpha]]", &["Alpha"]);
    cli_move(&root, &index, "Alpha.md", "Beta.md");
    // another window adopted the moved text: its save carries nothing and must not disturb ours
    let moved = load_for_pane(&root, ID, "other").unwrap().1;
    assert!(moved.contains("[[Beta]]"));
    assert!(baseline(&root, ID, "").is_some());
    assert_ne!(
        baseline(&root, ID, "").unwrap(),
        baseline(&root, ID, "other").unwrap()
    );
    forget_location(&root, ID);
    save(&root, ID, &pane, None).unwrap();
    assert!(body_text(&root).contains("[[Beta]]"));
}

#[test]
fn a_pane_text_without_the_trailing_newline_still_carries() {
    let (_d, root, index, _data, pane) = chat_with_links("[[Alpha]]", &["Alpha"]);
    let first = format!("{}\n\n\n", pane.trim_end());
    save(&root, ID, &first, None).unwrap();
    cli_move(&root, &index, "Alpha.md", "Beta.md");
    let next = format!("{}\n## user\n\nmore", first.trim_end());
    save(&root, ID, &next, None).unwrap();
    let after = body_text(&root);
    assert!(after.contains("Summarise [[Beta]] please."), "{after}");
}

#[test]
fn a_reused_path_is_not_retargeted_twice() {
    let (_d, root, index, _data, pane) = chat_with_links("[[Alpha]]", &["Alpha", "Gamma"]);
    cli_move(&root, &index, "Alpha.md", "Beta.md");
    cli_move(&root, &index, "Gamma.md", "Alpha.md");
    // the chat links the old Alpha, which is Beta now; Alpha is a different note
    save(&root, ID, &pane, None).unwrap();
    assert!(body_text(&root).contains("Summarise [[Beta]] please."));
}

#[test]
fn a_swap_of_two_notes_swaps_the_chats_links_once() {
    let (_d, root, index, _data, pane) = chat_with_links("[[A]] then [[B]]", &["A", "B"]);
    cli_move(&root, &index, "A.md", "T.md");
    cli_move(&root, &index, "B.md", "A.md");
    cli_move(&root, &index, "T.md", "B.md");
    assert!(body_text(&root).contains("[[B]] then [[A]]"));
    save(&root, ID, &pane, None).unwrap();
    assert!(body_text(&root).contains("Summarise [[B]] then [[A]] please."));
}

#[test]
fn a_save_with_no_outside_change_leaves_the_note_byte_identical() {
    let (_d, root, _index, _data, pane) = chat_with_links("[[Alpha]]", &["Alpha"]);
    let first = load_for_pane(&root, ID, "").unwrap().1;
    save(&root, ID, &first, None).unwrap();
    let again = load(&root, ID).unwrap().1;
    save(&root, ID, &again, None).unwrap();
    assert_eq!(load(&root, ID).unwrap().1, again);
    // and the pane's older text over an unchanged disk is just a save
    save(&root, ID, &pane, None).unwrap();
    assert!(body_text(&root).contains("[[Alpha]]"));
}

#[test]
fn renaming_a_parent_without_an_index_relinks_its_children_itself() {
    let (_d, root) = vault();
    let parent = save(
        &root,
        PARENT_ID,
        &note(PARENT_ID, Some("Projects/Demo"), "Parent", 1),
        None,
    )
    .unwrap();
    let old_stem = parent
        .path
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".md")
        .to_string();
    save(&root, ID, &child(ID, PARENT_ID, &old_stem), None).unwrap();
    // `Quiet` renames through the default `Writes::rename`: `move_path` with no index
    let renamed = action(
        &root,
        PARENT_ID,
        ChatAction::Rename,
        Some("New parent name"),
        true,
    )
    .unwrap()
    .unwrap();
    let new_stem = renamed
        .path
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".md")
        .to_string();
    assert_ne!(new_stem, old_stem);
    assert_eq!(
        link_of(&load(&root, ID).unwrap().1),
        format!("[[{new_stem}]]")
    );
}

#[test]
fn a_rename_relinks_a_child_the_index_has_not_seen_yet() {
    let (_d, root) = vault();
    let parent = save(
        &root,
        PARENT_ID,
        &note(PARENT_ID, Some("Projects/Demo"), "Parent", 1),
        None,
    )
    .unwrap();
    let data = TempDir::new().unwrap();
    // the index is built before the child exists, and not refreshed after
    let index = crate::index::Index::open_for_cli(&root, Some(data.path())).unwrap();
    let old_stem = parent
        .path
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".md")
        .to_string();
    save(&root, ID, &child(ID, PARENT_ID, &old_stem), None).unwrap();
    let writes = Relocating {
        root: &root,
        index: &index,
    };
    let renamed = action_with(
        &root,
        PARENT_ID,
        ChatAction::Rename,
        Some("Fresh name"),
        true,
        &ExpectedWriter::none(),
        None,
        &writes,
    )
    .unwrap()
    .unwrap();
    let new_stem = renamed
        .path
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".md")
        .to_string();
    assert_ne!(new_stem, old_stem);
    assert_eq!(
        link_of(&load(&root, ID).unwrap().1),
        format!("[[{new_stem}]]")
    );
}

#[test]
fn create_owned_folds_one_owned_note_in_one_write() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counting(AtomicUsize);
    impl Writes for Counting {
        fn wrote(&self, _: &Path) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn window(&self) -> &str {
            "serve"
        }
    }
    let (_d, root) = vault();
    let writes = Counting(AtomicUsize::new(0));
    let meta = create_owned(
        &root,
        ID,
        Some("Demo"),
        Some("Projects/Demo"),
        Some("claude"),
        Some("m2"),
        "host-device-1",
        1_000,
        &writes,
    )
    .unwrap();
    assert_eq!(meta.owner.as_deref(), Some("host-device-1"));
    assert_eq!(meta.owner_epoch, Some(1));
    assert_eq!(meta.owner_at, Some(1_000));
    assert_eq!(meta.backend.as_deref(), Some("claude"));
    assert_eq!(meta.project_path.as_deref(), Some("Projects/Demo"));
    assert_eq!(meta.model.as_deref(), Some("m2"));
    assert_eq!(writes.0.load(Ordering::SeqCst), 1, "one note write");
    let (summary, text) = load(&root, ID).unwrap();
    assert_eq!(summary.title, "New chat");
    let parsed = meta_from_text(&text).unwrap().unwrap();
    assert_eq!(parsed.owner, meta.owner);
    assert_eq!(parsed.owner_epoch, Some(1));
    // keys the shared fold emits (never hand-written by the gateway)
    assert!(text.contains("writer-chat-created: 1000"));
    assert!(text.contains("writer-chat-turns: 0"));
    assert!(text.contains("writer-chat-pinned: false"));
    // creating the same id again is refused
    assert!(create_owned(
        &root,
        ID,
        None,
        None,
        Some("claude"),
        None,
        "host-device-1",
        2_000,
        &writes,
    )
    .is_err());
    assert_eq!(writes.0.load(Ordering::SeqCst), 1);
}

/// The three ways a chat gets its first note, where another file has the name it would get: that
/// file stays, and the chat is found by its id after a restart too.
#[test]
fn a_first_note_never_replaces_the_file_that_has_its_name() {
    // the same first 8 characters, minute and title
    let twin = "5328964b-0000-4000-8000-000000000009";
    // a title as long as a slug gets, so a number has no room in it
    let long = "A title that is longer than the forty characters of a slug";
    let owned = |id: &str| {
        let t = note(id, None, long, 1);
        let t = patch::set_property(&t, K_OWNER, &json!("dev-a"), None).unwrap();
        patch::set_property(&t, K_OWNER_EPOCH, &json!(1), None).unwrap()
    };
    type First<'a> = &'a dyn Fn(&Path, &str);
    let ways: [(&str, First); 3] = [
        ("save", &|root, id| {
            save(root, id, &note(id, None, long, 1), None).unwrap();
        }),
        ("adopt", &|root, id| {
            adopt_owned_handoff(root, id, "dev-a", &owned(id), 1, &Quiet).unwrap();
        }),
        ("create", &|root, id| {
            create_owned(root, id, None, None, None, None, "dev-a", 1_000, &Quiet).unwrap();
        }),
    ];
    for (way, first) in ways {
        let (_d, root) = vault();
        let at = |id: &str| {
            forget(&root, id);
            find(&root, id).unwrap()
        };
        first(&root, ID);
        let one = at(ID).unwrap();
        let text = std::fs::read(&one).unwrap();
        first(&root, twin);
        let two = at(twin).unwrap_or_else(|| panic!("{way}: the second chat is found"));
        assert_ne!(one, two, "{way}");
        assert_eq!(std::fs::read(&one).unwrap(), text, "{way}");
        assert_eq!(at(ID).as_deref(), Some(one.as_path()), "{way}");

        // the front matter that says whose note it is was damaged: "Save as new note" makes another
        let damaged = String::from_utf8(text)
            .unwrap()
            .replace("writer-chat-id:", "<<<<<<< ours\nwriter-chat-id:");
        std::fs::write(&one, &damaged).unwrap();
        std::fs::remove_file(&two).unwrap();
        assert!(at(ID).is_none(), "{way}");
        first(&root, ID);
        assert_ne!(at(ID).unwrap(), one, "{way}");
        assert_eq!(std::fs::read_to_string(&one).unwrap(), damaged, "{way}");
    }
}

/// A note that came since its chat was looked for is that chat's: nothing is written over it, and no
/// second note is made.
#[test]
fn a_note_that_came_meanwhile_is_neither_replaced_nor_doubled() {
    let (_d, root) = vault();
    let s = save(&root, ID, &note(ID, None, "T", 1), None).unwrap();
    let before = std::fs::read(root.join(&s.path)).unwrap();
    forget(&root, ID);
    note_missing_hint(&root, ID);
    let again = |text: &str| save_with(&root, ID, text, None, &ExpectedWriter::none(), &Quiet);
    let newer = note(ID, None, "T", 2);
    assert!(matches!(again(&newer), Err(ChatStoreError::Io(_))));
    assert_eq!(std::fs::read(root.join(&s.path)).unwrap(), before);
    assert_eq!(
        again(&newer).unwrap().path,
        s.path,
        "the next save finds it"
    );
    assert_eq!(all(&root).len(), 1);
}

#[test]
fn window_writes_marks_paths_and_reports_its_label() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&seen);
    let writes = WindowWrites::new(
        "main",
        Arc::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    );
    writes.wrote(Path::new("a.md"));
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    assert_eq!(writes.window(), "main");
}

// ----- is this chat gone, or is the vault away? -----

/// Makes `dir` unreadable until it is dropped. `None` for a user no mode stops (root).
struct Locked(PathBuf);

impl Locked {
    fn new(path: &Path) -> Option<Self> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let locked = Self(path.to_path_buf());
        let readable = std::fs::read_dir(path).is_ok() || std::fs::read(path).is_ok();
        (!readable).then_some(locked)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

fn unreadable<T: std::fmt::Debug>(answer: Result<T>) {
    let error = answer.unwrap_err();
    assert!(matches!(error, ChatStoreError::Io(_)), "{error:?}");
    assert_eq!(error.save_reason(), VAULT_UNREADABLE);
}

#[test]
fn a_chat_is_gone_only_when_the_vault_was_read() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, Some("Projects/Demo"), "Plan", 1), None).unwrap();
    assert!(!is_gone(&root, ID).unwrap());

    // the vault's folder is missing
    let away = root.with_extension("unplugged");
    std::fs::rename(&root, &away).unwrap();
    unreadable(is_gone(&root, ID));
    let missing = load(&root, ID).unwrap_err();
    assert!(matches!(missing, ChatStoreError::NotFound(_)));
    unreadable(Err::<(), _>(confirm_gone(&root, ID, missing)));

    // an unmounted mount point, also with what a running host puts into it
    std::fs::create_dir(&root).unwrap();
    unreadable(is_gone(&root, ID));
    std::fs::create_dir_all(root.join(VAULT_CHATS_DIR)).unwrap();
    std::fs::create_dir_all(root.join(".agents/skills")).unwrap();
    std::fs::create_dir_all(root.join(LOST_AND_FOUND)).unwrap();
    unreadable(is_gone(&root, ID));

    // back again
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::rename(&away, &root).unwrap();
    assert!(!is_gone(&root, ID).unwrap());

    // the file alone is deleted: that is a deletion
    std::fs::remove_file(find(&root, ID).unwrap().unwrap()).unwrap();
    assert!(is_gone(&root, ID).unwrap());
    let missing = load(&root, ID).unwrap_err();
    assert!(matches!(
        confirm_gone(&root, ID, missing),
        ChatStoreError::NotFound(_)
    ));
}

#[test]
fn a_folder_or_a_note_that_cannot_be_read_hides_no_deletion() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, Some("Projects/Demo"), "Plan", 1), None).unwrap();
    let path = find(&root, ID).unwrap().unwrap();
    for locked in [
        path.parent().unwrap().to_path_buf(),
        root.join("Projects"),
        path.clone(),
    ] {
        forget_location(&root, ID);
        let Some(_locked) = Locked::new(&locked) else {
            return;
        };
        unreadable(is_gone(&root, ID));
        // a copy that is there is never taken for none; a folder on the way says nothing about it
        if locked != root.join("Projects") {
            unreadable(find_readable(&root, ID));
        }
    }
    assert!(!is_gone(&root, ID).unwrap());
    assert_eq!(find_readable(&root, ID).unwrap(), Some(path));
    assert_eq!(find_readable(&root, ID2).unwrap(), None);
}

/// The walk that did not look everywhere is no proof that a note is nowhere.
#[test]
fn a_chat_below_what_the_walk_reaches_is_not_gone() {
    let deep = |root: &Path, below: usize| {
        let mut dir = root.to_path_buf();
        for _ in 0..below {
            dir.push("d");
        }
        dir.join(PROJECT_CHATS_DIR)
    };
    for (below, found) in [(MAX_WALK_DEPTH, true), (MAX_WALK_DEPTH + 1, false)] {
        let (_d, root) = vault();
        let chats = deep(&root, below);
        std::fs::create_dir_all(&chats).unwrap();
        let name = format!("2026-01-01-plan-{}.md", id8(ID));
        std::fs::write(chats.join(name), note(ID, None, "Plan", 1)).unwrap();
        if found {
            assert!(!is_gone(&root, ID).unwrap());
        } else {
            unreadable(is_gone(&root, ID));
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_folder_whose_name_is_not_utf_8_hides_no_deletion() {
    use std::os::unix::ffi::OsStrExt;
    let (_d, root) = vault();
    let odd = root.join(std::ffi::OsStr::from_bytes(b"pro\xffject"));
    std::fs::create_dir(&odd).unwrap();
    unreadable(is_gone(&root, ID));
    // a hidden one is no place for a chat
    let hidden = root.join(std::ffi::OsStr::from_bytes(b".pro\xffject"));
    std::fs::rename(&odd, hidden).unwrap();
    assert!(is_gone(&root, ID).unwrap());
}

/// Many chats are looked for in one walk, each with its own answer.
#[test]
fn one_walk_answers_for_every_chat() {
    let (_d, root) = vault();
    let (gone, broken) = (
        "aaaaaaaa-0000-4000-8000-000000000003",
        "bbbbbbbb-0000-4000-8000-000000000004",
    );
    save(&root, ID, &note(ID, None, "Plan", 1), None).unwrap();
    save(
        &root,
        ID2,
        &note(ID2, Some("Projects/Demo"), "Plan", 1),
        None,
    )
    .unwrap();
    let chats = root.join("Projects/Demo").join(PROJECT_CHATS_DIR);
    let name = format!("2026-01-01-plan-{}.md", id8(broken));
    std::fs::write(chats.join(name), "no chat note").unwrap();
    for id in [ID, ID2] {
        forget_location(&root, id);
    }
    WALKS.set(0);
    let places = whereabouts(&root, &[ID, gone, ID2, broken, "not an id"]);
    assert_eq!(WALKS.get(), 1);
    assert!(
        matches!(
            &places[..],
            [
                Whereabouts::At(_),
                Whereabouts::Gone,
                Whereabouts::At(_),
                Whereabouts::Unknown(ChatStoreError::Io(_)),
                Whereabouts::Unknown(ChatStoreError::Invalid(_)),
            ]
        ),
        "{places:?}"
    );
}

/// The walk-limit warning is told once until a walk fits again, and then told again on a new stop.
#[test]
fn a_walk_that_stops_being_too_large_is_told_again_after_succeeding() {
    let (_d, root) = vault();
    // a walk that hits the limit records the warning
    WALK_LIMIT.set(Some(1));
    let _ = all_chat_dirs(&root);
    assert!(WALK_TOLD.has(&root), "the stop is told");
    assert!(!WALK_TOLD.first(&root), "once while it keeps stopping");
    // a walk that finishes clears it, so a later stop is told again
    WALK_LIMIT.set(Some(usize::MAX));
    let _ = all_chat_dirs(&root);
    assert!(
        !WALK_TOLD.has(&root),
        "a successful walk clears the warning"
    );
    WALK_LIMIT.set(Some(1));
    assert!(WALK_TOLD.first(&root), "a later stop is told again");
    WALK_LIMIT.set(None);
    WALK_TOLD.over(&root);
}

/// A fresh vault holds nothing but chats. It is still the folder they were seen in, so a deletion
/// is one, whoever made it; the mount point of an unplugged disk is another folder.
#[test]
fn a_deleted_chat_is_gone_in_a_vault_with_nothing_else() {
    a_fresh_vault_tells_a_deletion_from_an_unplugged_disk();
}

/// The same on a file system that keeps no creation time (a container's bind mount can be on one).
#[test]
fn a_deleted_chat_is_gone_where_no_creation_time_is_kept() {
    let _none = vault_identity::NoCreationTime::new();
    a_fresh_vault_tells_a_deletion_from_an_unplugged_disk();
}

/// A link that took the place of the vault shows what it leads to, not the vault.
#[test]
fn a_link_in_the_place_of_the_vault_proves_no_deletion() {
    let (_d, root) = vault();
    save(&root, ID, &note(ID, None, "Plan", 1), None).unwrap();
    std::fs::write(root.join("Welcome.md"), "hello").unwrap();
    vault_is_readable(&root).unwrap();
    let moved = root.with_extension("moved");
    std::fs::rename(&root, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &root).unwrap();
    unreadable(vault_is_readable(&root));
    std::fs::remove_file(&root).unwrap();
    std::fs::rename(&moved, &root).unwrap();
}

fn a_fresh_vault_tells_a_deletion_from_an_unplugged_disk() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap().join("vault");
    std::fs::create_dir(&root).unwrap();
    // nothing was ever seen here
    unreadable(is_gone(&root, ID));
    for id in [ID, ID2] {
        save(&root, id, &note(id, None, "Plan", 1), None).unwrap();
    }
    let expected = ExpectedWriter::at(None, None);
    action_with(
        &root,
        ID,
        ChatAction::Delete,
        None,
        true,
        &expected,
        None,
        &Quiet,
    )
    .unwrap();
    assert!(is_gone(&root, ID).unwrap());

    // the disk goes away: no chat is written into the folder it leaves behind, where it would be
    // hidden when the disk comes back
    let away = root.with_extension("unplugged");
    std::fs::rename(&root, &away).unwrap();
    unreadable(is_gone(&root, ID2));
    let other = "cccccccc-0000-4000-8000-000000000003";
    let new_chat = || save(&root, other, &note(other, None, "Plan", 1), None);
    unreadable(new_chat());
    std::fs::create_dir(&root).unwrap();
    unreadable(is_gone(&root, ID2));
    unreadable(new_chat());
    unreadable(is_gone(&root, ID2));
    // nothing at all was made in it
    std::fs::remove_dir(&root).unwrap();
    std::fs::rename(&away, &root).unwrap();
    new_chat().unwrap();
    assert!(!is_gone(&root, ID2).unwrap());
    std::fs::remove_file(find(&root, ID2).unwrap().unwrap()).unwrap();
    assert!(is_gone(&root, ID2).unwrap());
}

/// What Writer deleted itself is proof on its own, and only until the chat is written again.
#[test]
fn a_chat_writer_deleted_stays_gone_while_the_vault_is_away() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap().join("vault");
    std::fs::create_dir(&root).unwrap();
    save(&root, ID, &note(ID, None, "Plan", 1), None).unwrap();
    let expected = ExpectedWriter::at(None, None);
    let delete = ChatAction::Delete;
    action_with(&root, ID, delete, None, true, &expected, None, &Quiet).unwrap();
    let away = root.with_extension("unplugged");
    std::fs::rename(&root, &away).unwrap();
    std::fs::create_dir(&root).unwrap();
    assert!(is_gone(&root, ID).unwrap());

    std::fs::remove_dir(&root).unwrap();
    std::fs::rename(&away, &root).unwrap();
    save(&root, ID, &note(ID, None, "Plan", 2), None).unwrap();
    std::fs::rename(&root, &away).unwrap();
    std::fs::create_dir(&root).unwrap();
    unreadable(is_gone(&root, ID));
}

/// An error printed with `{:?}` carries its text, and that can be a path or a title: the features
/// that log about chats on a server name the reason instead.
#[test]
fn no_log_line_of_the_server_prints_a_whole_error() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    let mut dirs: Vec<PathBuf> = [
        "../features/server/rust",
        "../features/gateway/rust",
        "src/control",
        "src/serve",
    ]
    .iter()
    .map(|d| base.join(d))
    .collect();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    assert!(files.len() > 20, "{}", files.len());
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap();
        for macro_name in ["error", "warn", "info", "debug", "trace"] {
            for (at, _) in text.match_indices(&format!("log::{macro_name}!(")) {
                let statement = text[at..].split(");\n").next().unwrap();
                let line = text[..at].lines().count();
                assert!(!statement.contains(":?}"), "{}:{line}", path.display());
            }
        }
    }
}
