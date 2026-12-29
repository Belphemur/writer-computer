use super::*;
use crate::relocate::apply;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

fn vault(files: &[(&str, &str)]) -> (TempDir, TempDir, PathBuf, Index) {
    let v = TempDir::new().unwrap();
    let d = TempDir::new().unwrap();
    let root = v.path().canonicalize().unwrap();
    for (p, c) in files {
        let abs = root.join(p);
        fs::create_dir_all(abs.parent().unwrap()).unwrap();
        fs::write(abs, c).unwrap();
    }
    let index = Index::open_for_cli(&root, Some(d.path())).unwrap();
    (v, d, root, index)
}

fn read(root: &Path, p: &str) -> String {
    fs::read_to_string(root.join(p)).unwrap()
}

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("Spec.md", "---\ntitle: Old Name\ntags: [a]\n---\n# Heading\n[[Spec|Old Name]]\n"),
        (
            "Home.md",
            "[[Spec|Old Name]] ![[Spec|Old Name]] [[Spec]] [[Spec|Other]] [[Spec#H|Old Name]] `[[Spec|Old Name]]`\n",
        ),
        ("Else.md", "[[Home|Old Name]]\n"),
    ]
}

#[test]
fn plan_writes_nothing_and_counts_links() {
    let (_v, _d, root, index) = vault(&files());
    let r = plan(&root, &index, "Spec.md", Some("New Name"), true, None).unwrap();
    assert_eq!(r.old.as_deref(), Some("Old Name"));
    assert_eq!(r.new.as_deref(), Some("New Name"));
    // Home: 3 links (plain, embed, with heading); Spec itself: 1
    assert_eq!(r.link_counts(), (4, 2));
    assert!(read(&root, "Spec.md").contains("title: Old Name"));
    assert!(read(&root, "Home.md").contains("[[Spec|Old Name]]"));
}

#[test]
fn apply_rewrites_only_matching_aliases_and_the_property() {
    let (_v, _d, root, index) = vault(&files());
    let r = plan(&root, &index, "Spec.md", Some("New Name"), true, None).unwrap();
    apply(&r.plan).unwrap();
    assert_eq!(
        read(&root, "Home.md"),
        "[[Spec|New Name]] ![[Spec|New Name]] [[Spec]] [[Spec|Other]] [[Spec#H|New Name]] `[[Spec|Old Name]]`\n"
    );
    let spec = read(&root, "Spec.md");
    assert!(spec.starts_with("---\ntitle: New Name\ntags: [a]\n---\n# Heading\n[[Spec|New Name]]"));
    // the file was not renamed, unrelated notes untouched
    assert_eq!(read(&root, "Else.md"), "[[Home|Old Name]]\n");
    assert!(!root.join("New Name.md").exists());
}

#[test]
fn without_link_updates_only_the_frontmatter_changes() {
    let (_v, _d, root, index) = vault(&files());
    let r = plan(&root, &index, "Spec.md", Some("New Name"), false, None).unwrap();
    assert_eq!(r.link_counts(), (0, 0));
    apply(&r.plan).unwrap();
    assert!(read(&root, "Spec.md").contains("title: New Name"));
    assert!(read(&root, "Spec.md").contains("[[Spec|Old Name]]"));
    assert!(read(&root, "Home.md").contains("[[Spec|Old Name]]"));
}

#[test]
fn clear_removes_the_property_and_the_old_alias() {
    let (_v, _d, root, index) = vault(&files());
    let r = plan(&root, &index, "Spec.md", None, true, None).unwrap();
    apply(&r.plan).unwrap();
    assert_eq!(
        read(&root, "Home.md"),
        "[[Spec]] ![[Spec]] [[Spec]] [[Spec|Other]] [[Spec#H]] `[[Spec|Old Name]]`\n"
    );
    assert!(!read(&root, "Spec.md").contains("title:"));
}

#[test]
fn first_title_on_a_note_without_one_touches_only_its_frontmatter() {
    let (_v, _d, root, index) = vault(&[
        ("N.md", "# H\nbody\n"),
        ("Home.md", "[[N|N]] [[N|Anything]]\n"),
    ]);
    let r = plan(&root, &index, "N.md", Some("Pretty"), true, None).unwrap();
    assert_eq!(r.old, None);
    assert_eq!(r.plan.edits.len(), 1);
    apply(&r.plan).unwrap();
    assert_eq!(read(&root, "N.md"), "---\ntitle: Pretty\n---\n# H\nbody\n");
    assert_eq!(read(&root, "Home.md"), "[[N|N]] [[N|Anything]]\n");
}

#[test]
fn same_title_is_a_no_op_and_bad_input_is_refused() {
    let (_v, _d, root, index) = vault(&files());
    let r = plan(&root, &index, "Spec.md", Some("  Old Name "), true, None).unwrap();
    assert!(r.plan.edits.is_empty());
    assert!(plan(&root, &index, "Spec.md", Some("a\nb"), true, None).is_err());
    assert!(plan(&root, &index, "missing.md", Some("x"), true, None).is_err());
    fs::write(root.join("pic.png"), "x").unwrap();
    assert!(plan(&root, &index, "pic.png", Some("x"), true, None).is_err());
}

#[test]
fn stale_referrer_refuses_and_changes_nothing() {
    let (_v, _d, root, index) = vault(&files());
    let r = plan(&root, &index, "Spec.md", Some("New Name"), true, None).unwrap();
    fs::write(root.join("Home.md"), "changed [[Spec|Old Name]]\n").unwrap();
    assert!(apply(&r.plan).is_err());
    assert!(read(&root, "Spec.md").contains("title: Old Name"));
    assert_eq!(read(&root, "Home.md"), "changed [[Spec|Old Name]]\n");
}

#[test]
fn failure_while_committing_rolls_back_every_file() {
    let (_v, _d, root, index) = vault(&files());
    let mut r = plan(&root, &index, "Spec.md", Some("New Name"), true, None).unwrap();
    // The note's own write fails (its path is now a directory): referrers must be restored.
    fs::remove_file(root.join("Spec.md")).unwrap();
    fs::create_dir(root.join("Spec.md")).unwrap();
    r.plan.edits.retain(|e| e.rel != "Spec.md");
    r.plan.edits.push(crate::relocate::FileEdit {
        rel: "Spec.md".into(),
        before: String::new(),
        after: "x".into(),
        links: 0,
    });
    assert!(apply(&r.plan).is_err());
    assert_eq!(read(&root, "Home.md"), files()[1].1);
}

#[test]
fn table_cell_escaped_pipe_alias() {
    let (_v, _d, root, index) = vault(&[
        ("N.md", "---\ntitle: Old\n---\n"),
        ("T.md", "| a |\n|---|\n| [[N\\|Old]] |\n"),
    ]);
    let r = plan(&root, &index, "N.md", Some("New"), true, None).unwrap();
    apply(&r.plan).unwrap();
    assert!(read(&root, "T.md").contains("[[N\\|New]]"));
    let r = plan(&root, &index, "N.md", None, true, None).unwrap();
    apply(&r.plan).unwrap();
    assert!(read(&root, "T.md").contains("[[N]]"));
}

#[test]
fn chat_note_referrers_are_rewritten_only_when_the_acting_device_owns_them() {
    let own_path = ".writer/chats/2026-01-01-own-22222222.md";
    let foreign_path = ".writer/chats/2026-01-01-foreign-11111111.md";
    let legacy_path = ".writer/chats/2026-01-01-legacy-33333333.md";
    let own = "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\n[[Spec|Old Name]]\n";
    let foreign = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n[[Spec|Old Name]]\n";
    let legacy =
        "---\nwriter-chat-id: 33333333-3333-4333-8333-333333333333\n---\n\n[[Spec|Old Name]]\n";
    let (_v, _d, root, index) = vault(&[
        ("Spec.md", "---\ntitle: Old Name\n---\n# Heading\n"),
        ("Home.md", "[[Spec|Old Name]]\n"),
        (own_path, own),
        (foreign_path, foreign),
        (legacy_path, legacy),
    ]);
    let r = plan(
        &root,
        &index,
        "Spec.md",
        Some("New Name"),
        true,
        Some("dev-a"),
    )
    .unwrap();
    apply(&r.plan).unwrap();
    assert_eq!(
        read(&root, own_path),
        own.replace("Old Name", "New Name"),
        "this device's own chat note is rewritten"
    );
    assert_eq!(
        read(&root, foreign_path),
        foreign,
        "a foreign chat note is untouched"
    );
    assert_eq!(
        read(&root, legacy_path),
        legacy.replace("Old Name", "New Name"),
        "a legacy/unowned chat note is rewritten"
    );
    assert_eq!(read(&root, "Home.md"), "[[Spec|New Name]]\n");
}

/// SRV-V16: another device's chat note that shows the old title is left alone and named; one that
/// links without it has nothing to change and is not.
#[test]
fn a_retitle_reports_the_foreign_chat_note_it_skips() {
    let stale = ".writer/chats/2026-01-01-foreign-11111111.md";
    let plain = ".writer/chats/2026-01-02-foreign-22222222.md";
    let head = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n";
    let (stale_text, plain_text) = (
        format!("{head}[[Spec|Old Name]]\n"),
        format!("{head}[[Spec]]\n"),
    );
    let (_v, _d, root, index) = vault(&[
        ("Spec.md", "---\ntitle: Old Name\n---\n# Heading\n"),
        (stale, &stale_text),
        (plain, &plain_text),
    ]);
    let r = plan(
        &root,
        &index,
        "Spec.md",
        Some("New Name"),
        true,
        Some("dev-a"),
    )
    .unwrap();
    assert_eq!(r.plan.foreign, [stale]);
    assert!(r.plan.edits.iter().all(|e| e.rel == "Spec.md"));
}

#[test]
fn retitling_a_foreign_owned_chat_note_is_refused_and_writes_nothing() {
    let foreign_path = ".writer/chats/2026-01-01-foreign-11111111.md";
    let own_path = ".writer/chats/2026-01-01-own-22222222.md";
    let legacy_path = ".writer/chats/2026-01-01-legacy-33333333.md";
    let foreign = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\nBody.\n";
    let own = "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\nBody.\n";
    let legacy = "---\nwriter-chat-id: 33333333-3333-4333-8333-333333333333\n---\n\nBody.\n";
    let (_v, _d, root, index) = vault(&[
        (foreign_path, foreign),
        (own_path, own),
        (legacy_path, legacy),
    ]);
    let err = plan(
        &root,
        &index,
        foreign_path,
        Some("New title"),
        true,
        Some("dev-a"),
    )
    .unwrap_err();
    assert!(
        matches!(err, VaultOpError::Refused(ref m) if m == crate::agent::chat_store::ownership_refused_message()),
        "{err:?}"
    );
    assert_eq!(read(&root, foreign_path), foreign, "nothing was written");
    // no identity at all cannot prove ownership of an owned chat note either
    assert!(plan(&root, &index, foreign_path, Some("New title"), true, None).is_err());
    // the owner device and a legacy note may be retitled
    let r = plan(
        &root,
        &index,
        own_path,
        Some("Own title"),
        true,
        Some("dev-a"),
    )
    .unwrap();
    apply(&r.plan).unwrap();
    assert!(read(&root, own_path).contains("title: Own title"));
    let r = plan(&root, &index, legacy_path, Some("Legacy title"), true, None).unwrap();
    apply(&r.plan).unwrap();
    assert!(read(&root, legacy_path).contains("title: Legacy title"));
}

#[cfg(unix)]
#[test]
fn retitling_a_chat_note_through_a_symlink_is_refused_before_links_are_resolved() {
    let foreign = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\nBody.\n";
    let own = "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\nBody.\n";
    let (_v, _d, root, index) =
        vault(&[("RealChats/foreign.md", foreign), ("RealChats/own.md", own)]);
    std::fs::create_dir_all(root.join("Project")).unwrap();
    std::os::unix::fs::symlink(root.join("RealChats"), root.join("Project/.chats")).unwrap();
    for p in ["Project/.chats/foreign.md", "Project/.chats/own.md"] {
        let err = plan(&root, &index, p, Some("Hijacked"), true, Some("dev-a")).unwrap_err();
        assert!(
            matches!(err, VaultOpError::Invalid(ref m) if m.contains("link")),
            "{p}: {err:?}"
        );
    }
    assert_eq!(read(&root, "RealChats/foreign.md"), foreign);
    assert_eq!(read(&root, "RealChats/own.md"), own);
}

#[cfg(unix)]
#[test]
fn a_non_chat_note_behind_a_symlinked_folder_still_retitles_as_before() {
    let (_v, _d, root, index) = vault(&[("Real/Plain.md", "---\ntitle: Old\n---\n\nBody.\n")]);
    std::os::unix::fs::symlink(root.join("Real"), root.join("LinkDir")).unwrap();
    let r = plan(
        &root,
        &index,
        "LinkDir/Plain.md",
        Some("New"),
        true,
        Some("dev-a"),
    )
    .unwrap();
    apply(&r.plan).unwrap();
    assert!(read(&root, "Real/Plain.md").contains("title: New"));
}

#[cfg(unix)]
#[test]
fn retitling_a_foreign_chat_note_through_an_alias_is_refused_and_writes_nothing() {
    let foreign = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\nBody.\n";
    let (_v, _d, root, index) = vault(&[(".writer/chats/foreign.md", foreign)]);
    std::os::unix::fs::symlink(root.join(".writer/chats"), root.join("Alias")).unwrap();
    std::os::unix::fs::symlink(root.join(".writer/chats/foreign.md"), root.join("Leaf.md"))
        .unwrap();
    for p in ["Alias/foreign.md", "Leaf.md"] {
        let err = plan(&root, &index, p, Some("Hijacked"), true, Some("dev-a")).unwrap_err();
        assert!(
            matches!(err, VaultOpError::Refused(ref m) if m == crate::agent::chat_store::ownership_refused_message()),
            "{p}: {err:?}"
        );
    }
    assert_eq!(read(&root, ".writer/chats/foreign.md"), foreign);
}

#[cfg(unix)]
#[test]
fn retitling_an_own_chat_note_through_a_leaf_alias_is_refused_for_the_link() {
    let own = "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\nBody.\n";
    let (_v, _d, root, index) = vault(&[(".writer/chats/own.md", own)]);
    std::os::unix::fs::symlink(root.join(".writer/chats/own.md"), root.join("Alias.md")).unwrap();
    let err = plan(
        &root,
        &index,
        "Alias.md",
        Some("Hijacked"),
        true,
        Some("dev-a"),
    )
    .unwrap_err();
    assert!(
        matches!(err, VaultOpError::Invalid(ref m) if m.contains("link")),
        "{err:?}"
    );
    assert_eq!(read(&root, ".writer/chats/own.md"), own);
}
