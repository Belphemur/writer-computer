use super::*;
use crate::index::Index;
use std::fs;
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

#[test]
fn file_name_validation() {
    for ok in [
        "Note",
        "Note.md",
        "my note 2",
        "日本語.md",
        "a-b_c.d",
        "v1.2",
    ] {
        assert!(validate_file_name(ok).is_ok(), "{ok}");
    }
    for bad in [
        "", " ", "a/b", "a\\b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a|b", "a#b", "a^b", "a[b",
        "a]b", ".hidden", "..", "x.", " x", "x ", "CON", "nul.md", "a\u{0}b", "a\nb",
    ] {
        assert!(validate_file_name(bad).is_err(), "{bad:?}");
    }
    assert!(validate_file_name(&"a".repeat(256)).is_err());
}

#[test]
fn plan_lists_referrers_without_writing_and_apply_matches() {
    let (_v, _d, root, index) = vault(&[
        ("a/Old.md", "# Old\n"),
        ("Home.md", "[[Old]] [[a/Old|x]]\n"),
        ("Other.md", "[[Home]]\n"),
        ("q.base", "x: link(\"Old\")\n"),
    ]);
    let p = plan(&root, &index, "a/Old.md", "a/New.md", true).unwrap();
    assert_eq!(p.edits.len(), 2);
    assert_eq!(p.links(), 3);
    assert!(root.join("a/Old.md").exists());
    apply(&p).unwrap();
    assert!(root.join("a/New.md").exists() && !root.join("a/Old.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("Home.md")).unwrap(),
        "[[New]] [[a/New|x]]\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("q.base")).unwrap(),
        "x: link(\"New\")\n"
    );
    // no stray temp files
    let strays: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".~"))
        .collect();
    assert!(strays.is_empty());
}

#[test]
fn move_path_filtered_except_chat_notes_skips_chat_referrers_and_edits_notes() {
    let (_v, _d, root, index) = vault(&[
        ("Old.md", "# Old\n"),
        ("Home.md", "[[Old]]\n"),
        (
            ".writer/chats/2026-01-01-parent.md",
            "---\nwriter-chat-id: 5328964b-5fe4-4e06-8843-5cf92bdc9e7c\n---\n\n[[Old]]\n",
        ),
        (
            ".writer/chats/2026-01-01-foreign.md",
            "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n[[Old]]\n",
        ),
    ]);
    // non-chat callers still rewrite a legacy/unowned chat-note referrer, but never a foreign-owned
    // chat note (the default link policy is ownership-aware)
    let full = plan(&root, &index, "Old.md", "New.md", true).unwrap();
    assert_eq!(full.edits.len(), 2);
    assert!(full
        .edits
        .iter()
        .any(|e| e.rel == ".writer/chats/2026-01-01-parent.md"));
    assert!(!full
        .edits
        .iter()
        .any(|e| e.rel == ".writer/chats/2026-01-01-foreign.md"));
    let moved = move_path_filtered(
        &root,
        Some(&index),
        MoveScope::Authorized,
        "Old.md",
        "New.md",
        LinkEdits::ExceptChatNotes,
    )
    .unwrap();
    assert!(moved.links_updated);
    assert_eq!(moved.files, 1, "only the markdown referrer is edited");
    assert_eq!(
        fs::read_to_string(root.join("Home.md")).unwrap(),
        "[[New]]\n"
    );
    assert_eq!(
        fs::read_to_string(root.join(".writer/chats/2026-01-01-parent.md")).unwrap(),
        "---\nwriter-chat-id: 5328964b-5fe4-4e06-8843-5cf92bdc9e7c\n---\n\n[[Old]]\n",
        "the chat-note referrer is skipped"
    );
    assert_eq!(
        fs::read_to_string(root.join(".writer/chats/2026-01-01-foreign.md")).unwrap(),
        "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n[[Old]]\n",
        "the foreign-owned chat note is never rewritten"
    );
}

#[test]
fn plan_rejects_collisions_escapes_and_obsidian() {
    let (_v, _d, root, index) = vault(&[("A.md", "a"), ("B.md", "b"), (".obsidian/x.json", "{}")]);
    assert!(plan(&root, &index, "A.md", "B.md", true).is_err());
    assert!(plan(&root, &index, "A.md", "A.md", true).is_err());
    assert!(plan(&root, &index, "A.md", "../out.md", true).is_err());
    assert!(plan(&root, &index, "A.md", ".obsidian/A.md", true).is_err());
    assert!(plan(&root, &index, ".obsidian/x.json", "y.json", true).is_err());
    assert!(plan(&root, &index, "missing.md", "z.md", true).is_err());
    assert!(plan(&root, &index, "A.md", "bad:name.md", true).is_err());
}

#[test]
fn apply_refuses_when_a_referrer_changed_since_planning() {
    let (_v, _d, root, index) = vault(&[("Old.md", "o"), ("H.md", "[[Old]]\n")]);
    let p = plan(&root, &index, "Old.md", "New.md", true).unwrap();
    fs::write(root.join("H.md"), "[[Old]] edited meanwhile\n").unwrap();
    let e = apply(&p).unwrap_err();
    assert!(e.changed.is_empty() && !e.moved, "{e}");
    assert!(root.join("Old.md").exists() && !root.join("New.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("H.md")).unwrap(),
        "[[Old]] edited meanwhile\n"
    );
}

#[cfg(unix)]
#[test]
fn staging_failure_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let (_v, _d, root, index) = vault(&[
        ("Old.md", "o"),
        ("ok/A.md", "[[Old]]\n"),
        ("locked/B.md", "[[Old]]\n"),
    ]);
    let p = plan(&root, &index, "Old.md", "New.md", true).unwrap();
    assert_eq!(p.edits.len(), 2);
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o555)).unwrap();
    // root can write anywhere; only assert when the lock is effective
    let effective = fs::write(root.join("locked/.probe"), "x").is_err();
    let r = apply(&p);
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    if effective {
        let e = r.unwrap_err();
        assert!(e.changed.is_empty() && !e.moved, "{e}");
        assert!(root.join("Old.md").exists() && !root.join("New.md").exists());
        assert_eq!(
            fs::read_to_string(root.join("ok/A.md")).unwrap(),
            "[[Old]]\n"
        );
        let strays = fs::read_dir(root.join("ok")).unwrap().flatten().count();
        assert_eq!(strays, 1, "staged temp files are cleaned up");
    }
}

#[test]
fn moved_note_gets_its_own_relative_links_fixed_and_dir_created() {
    let (_v, _d, root, index) = vault(&[
        ("n/Src.md", "[s](../docs/spec.md) [[./Side]]\n"),
        ("docs/spec.md", "s"),
        ("n/Side.md", "s"),
    ]);
    let p = plan(&root, &index, "n/Src.md", "deep/er/Src.md", true).unwrap();
    apply(&p).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("deep/er/Src.md")).unwrap(),
        "[s](../../docs/spec.md) [[../../n/Side]]\n"
    );
}

#[test]
fn update_links_false_only_moves() {
    let (_v, _d, root, index) = vault(&[("Old.md", "o"), ("H.md", "[[Old]]\n")]);
    let p = plan(&root, &index, "Old.md", "New.md", false).unwrap();
    assert!(p.edits.is_empty());
    apply(&p).unwrap();
    assert_eq!(fs::read_to_string(root.join("H.md")).unwrap(), "[[Old]]\n");
}

#[test]
fn a_chat_note_that_links_to_a_moved_note_is_a_referrer_and_its_links_follow() {
    let chat = "---\nwriter-chat-id: aaaaaaaa-0000-4000-8000-000000000001\n---\n\n## user\n\nsee [[Old]] and [[a/Old|x]]\n";
    let chat_rel = "Projects/.chats/2026-12-01-0912-plan-aaaaaaaa.md";
    let (_v, _d, root, index) = vault(&[
        ("a/Old.md", "# Old\n"),
        ("Home.md", "[[Old]]\n"),
        (chat_rel, chat),
    ]);
    let p = plan(&root, &index, "a/Old.md", "a/New.md", true).unwrap();
    let mut edited: Vec<_> = p.edits.iter().map(|e| e.rel.as_str()).collect();
    edited.sort();
    assert_eq!(edited, ["Home.md", chat_rel]);
    apply(&p).unwrap();
    assert_eq!(
        fs::read_to_string(root.join(chat_rel)).unwrap(),
        chat.replace("[[Old]]", "[[New]]")
            .replace("[[a/Old|x]]", "[[a/New|x]]")
    );
}

#[test]
fn a_chat_note_that_links_to_itself_follows_its_own_move() {
    let body = "---\nwriter-chat-id: x\n---\nSee [[2026-01-01-0000-old-abcd1234]] and [[Home]].\n";
    let (_v, _d, root, index) = vault(&[
        (".writer/chats/2026-01-01-0000-old-abcd1234.md", body),
        ("Home.md", "[[2026-01-01-0000-old-abcd1234]]\n"),
    ]);
    let p = plan(
        &root,
        &index,
        ".writer/chats/2026-01-01-0000-old-abcd1234.md",
        ".writer/chats/2026-01-01-0000-new-abcd1234.md",
        true,
    )
    .unwrap();
    apply(&p).unwrap();
    assert_eq!(
        fs::read_to_string(root.join(".writer/chats/2026-01-01-0000-new-abcd1234.md")).unwrap(),
        body.replace("old-abcd1234", "new-abcd1234")
    );
    assert_eq!(
        fs::read_to_string(root.join("Home.md")).unwrap(),
        "[[2026-01-01-0000-new-abcd1234]]\n"
    );
}

#[test]
fn a_folder_move_rewrites_path_links_and_follows_relative_links_of_what_moves() {
    let (_v, _d, root, index) = vault(&[
        ("Proj/a.md", "[[b]] [x](../Other.md) [[Proj/b]]\n"),
        ("Proj/b.md", "# b\n"),
        ("Proj/sub/c.md", "# c\n"),
        ("Other.md", "[[Proj/sub/c]] [[a]] [rel](Proj/b.md)\n"),
    ]);
    let p = plan(&root, &index, "Proj", "Archive/Proj", true).unwrap();
    assert!(p.is_dir);
    assert_eq!(p.moved.len(), 3);
    apply(&p).unwrap();
    assert!(!root.join("Proj").exists() && root.join("Archive/Proj/sub/c.md").is_file());
    // a path link follows the folder; a bare name still resolves and stays bare
    assert_eq!(
        fs::read_to_string(root.join("Other.md")).unwrap(),
        "[[Archive/Proj/sub/c]] [[a]] [rel](Archive/Proj/b.md)\n"
    );
    // a moved note's link to a file that stays follows it, one to a file that moved with it does
    assert_eq!(
        fs::read_to_string(root.join("Archive/Proj/a.md")).unwrap(),
        "[[b]] [x](../../Other.md) [[Archive/Proj/b]]\n"
    );
}

#[test]
fn a_folder_cannot_move_into_itself() {
    let (_v, _d, root, index) = vault(&[("Proj/a.md", "x\n")]);
    assert!(plan(&root, &index, "Proj", "Proj/inner", true).is_err());
}

#[cfg(unix)]
#[test]
fn a_folder_move_that_cannot_stage_its_notes_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    // both notes link to a note that moves with the folder through a path link: both need a
    // rewrite of their own, the second cannot be staged
    let (_v, _d, root, index) = vault(&[
        ("Proj/a.md", "[[Proj/c]] [[../Other]]\n"),
        ("Proj/locked/b.md", "[[Proj/c]] [[../../Other]]\n"),
        ("Proj/c.md", "c\n"),
        ("Other.md", "o\n"),
    ]);
    let p = plan(&root, &index, "Proj", "Archive/Proj", true).unwrap();
    assert!(
        p.edits.len() >= 2,
        "{:?}",
        p.edits.iter().map(|e| &e.rel).collect::<Vec<_>>()
    );
    fs::set_permissions(root.join("Proj/locked"), fs::Permissions::from_mode(0o555)).unwrap();
    let effective = fs::write(root.join("Proj/locked/.probe"), "x").is_err();
    let r = apply(&p);
    fs::set_permissions(root.join("Proj/locked"), fs::Permissions::from_mode(0o755)).unwrap();
    if effective {
        let e = r.unwrap_err();
        assert!(e.changed.is_empty() && !e.moved, "{e}");
        assert!(root.join("Proj").is_dir() && !root.join("Archive").exists());
        assert_eq!(
            fs::read_to_string(root.join("Proj/a.md")).unwrap(),
            "[[Proj/c]] [[../Other]]\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("Proj/locked/b.md")).unwrap(),
            "[[Proj/c]] [[../../Other]]\n"
        );
        let strays: Vec<_> = fs::read_dir(root.join("Proj"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(strays.len(), 3, "no temp files left: {strays:?}");
    }
}

#[test]
fn an_authorized_move_of_a_protected_or_hidden_file_has_no_link_pass_and_no_name_rule() {
    let (_v, _d, root, index) = vault(&[
        (".obsidian/plugins/x/data.tmp", "{}"),
        ("img/a.png", "png"),
        ("Home.md", "![[a.png]] [[other]]\n"),
        ("other.md", "o\n"),
    ]);
    // a plugin's own data file: moved, nothing scanned
    let m = move_path(
        &root,
        Some(&index),
        MoveScope::Authorized,
        ".obsidian/plugins/x/data.tmp",
        ".obsidian/plugins/x/data.json",
    )
    .unwrap();
    assert!(!m.links_updated && m.files == 0);
    assert!(root.join(".obsidian/plugins/x/data.json").is_file());
    // the vault's rules still refuse it for the CLI and the archive
    assert!(move_path(
        &root,
        Some(&index),
        MoveScope::Strict,
        ".obsidian/plugins/x/data.json",
        ".obsidian/plugins/x/data.tmp"
    )
    .is_err());
    // a name with `#` is fine for an image (no note rule); links to it follow
    let m = move_path(
        &root,
        Some(&index),
        MoveScope::Authorized,
        "img/a.png",
        "img/a#b.png",
    )
    .unwrap();
    assert!(m.links_updated);
    // a note with `#` is refused while its links are rewritten
    assert!(move_path(
        &root,
        Some(&index),
        MoveScope::Authorized,
        "other.md",
        "o#x.md"
    )
    .is_err());
    // without a ready index the same note moves alone, with no rule to apply
    let m = move_path(&root, None, MoveScope::Authorized, "other.md", "o-x.md").unwrap();
    assert!(!m.links_updated);
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_itself_is_never_moved() {
    let (_v, _d, root, index) = vault(&[("real.md", "r\n"), ("Home.md", "[[real]]\n")]);
    std::os::unix::fs::symlink(root.join("real.md"), root.join("link.md")).unwrap();
    let r = move_path(
        &root,
        Some(&index),
        MoveScope::Strict,
        "link.md",
        "moved.md",
    );
    assert!(r.is_err());
    assert!(fs::symlink_metadata(root.join("link.md")).is_ok());
    assert_eq!(fs::read_to_string(root.join("real.md")).unwrap(), "r\n");
    assert_eq!(
        fs::read_to_string(root.join("Home.md")).unwrap(),
        "[[real]]\n"
    );
}

#[test]
fn a_base_naming_a_file_in_another_case_or_normalization_is_still_rewritten() {
    // the link is typed lowercase, the other base spells the name precomposed (NFC) while the
    // file name on disk is decomposed (NFD): both resolve to the file, so both are rewritten
    let nfd = "Cafe\u{301}.md";
    let (_v, _d, root, index) = vault(&[
        ("Old.md", "o\n"),
        (nfd, "c\n"),
        ("lower.base", "x: link(\"old\")\n"),
        ("nfc.base", "x: link(\"caf\u{e9}\")\n"),
        ("unrelated.base", "x: link(\"zzz\")\n"),
    ]);
    let p = plan(&root, &index, "Old.md", "Newer.md", true).unwrap();
    apply(&p).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("lower.base")).unwrap(),
        "x: link(\"Newer\")\n"
    );
    let p = plan(&root, &index, nfd, "Tea.md", true).unwrap();
    apply(&p).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("nfc.base")).unwrap(),
        "x: link(\"Tea\")\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("unrelated.base")).unwrap(),
        "x: link(\"zzz\")\n"
    );
}

#[test]
fn a_folder_move_whose_second_commit_fails_restores_every_note_at_the_old_path() {
    use std::cell::Cell;
    let (_v, _d, root, index) = vault(&[
        ("Proj/a.md", "[[Proj/c]] [[../Other]]\n"),
        ("Proj/b.md", "[[Proj/c]] [[../Other]]\n"),
        ("Proj/c.md", "c\n"),
        ("Other.md", "[[Proj/c]]\n"),
    ]);
    let p = plan(&root, &index, "Proj", "Archive/Proj", true).unwrap();
    assert!(p.edits.len() >= 3);
    let calls = Cell::new(0);
    let r = apply_with(&p, &|temp, target| {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            Err(std::io::Error::other("injected"))
        } else {
            fs::rename(temp, target)
        }
    });
    let e = r.unwrap_err();
    assert!(e.changed.is_empty() && !e.moved, "{e}");
    assert!(root.join("Proj").is_dir() && !root.join("Archive/Proj").exists());
    for (rel, text) in [
        ("Proj/a.md", "[[Proj/c]] [[../Other]]\n"),
        ("Proj/b.md", "[[Proj/c]] [[../Other]]\n"),
        ("Other.md", "[[Proj/c]]\n"),
    ] {
        assert_eq!(fs::read_to_string(root.join(rel)).unwrap(), text, "{rel}");
    }
    let names: Vec<_> = fs::read_dir(root.join("Proj"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 3, "no temp files left: {names:?}");
}

#[test]
fn an_authorized_move_still_refuses_git_and_paths_outside_the_vault() {
    let (_v, _d, root, index) = vault(&[(".git/config", "c"), ("a.md", "a\n")]);
    let outside = tempfile::TempDir::new().unwrap();
    fs::write(outside.path().join("o.md"), "o").unwrap();
    let go = |from: &str, to: &str| move_path(&root, Some(&index), MoveScope::Authorized, from, to);
    assert!(go(".git/config", ".git/config2").is_err());
    assert!(go("a.md", ".git/a.md").is_err());
    assert!(go("../escape.md", "x.md").is_err());
    assert!(go("a.md", "../escape.md").is_err());
    assert!(go(&outside.path().join("o.md").to_string_lossy(), "o.md").is_err());
    assert!(root.join(".git/config").is_file() && root.join("a.md").is_file());
    assert!(outside.path().join("o.md").is_file());
}

/// The agent of a host can swap a planned file, or a folder above it, for a link while a move
/// runs: nothing outside the vault is read, moved or written, and the vault stays as it was.
#[cfg(unix)]
#[test]
fn a_link_swapped_in_after_the_plan_is_not_followed() {
    use std::os::unix::fs::symlink;
    let outside = TempDir::new().unwrap();
    let private = outside.path().canonicalize().unwrap();
    let secret = |name: &str, text: &str| fs::write(private.join(name), text).unwrap();
    let kept = |name: &str| fs::read_to_string(private.join(name)).unwrap();
    // the same bytes behind the link: only the refusal to follow it tells the two apart
    secret("Ref.md", "[[Old]]\n");
    secret("Old.md", "o\n");
    for swapped in ["refs", "a"] {
        let (_v, _d, root, index) = vault(&[("a/Old.md", "o\n"), ("refs/Ref.md", "[[Old]]\n")]);
        let p = plan(&root, &index, "a/Old.md", "a/New.md", true).unwrap();
        assert_eq!(p.edits.len(), 1);
        fs::rename(root.join(swapped), root.join("was")).unwrap();
        symlink(&private, root.join(swapped)).unwrap();
        apply(&p).unwrap_err();
        assert_eq!(kept("Ref.md"), "[[Old]]\n", "{swapped}");
        assert_eq!(kept("Old.md"), "o\n", "{swapped}");
        assert_eq!(fs::read_dir(&private).unwrap().count(), 2, "{swapped}");
    }
}

#[test]
fn the_staged_commit_and_the_rollback_run_under_the_note_write_lock() {
    let (_v, _d, root, index) = vault(&[("Proj/a.md", "[[Proj/c]]\n"), ("Proj/c.md", "c\n")]);
    fs::create_dir_all(root.join(".writer")).unwrap();
    fs::write(
        root.join(".writer/config"),
        "workspace.note-timestamps = true\n",
    )
    .unwrap();
    crate::note_stamp::forget_switch(&root);
    let p = plan(&root, &index, "Proj/c.md", "Proj/d.md", true).unwrap();
    assert!(!p.edits.is_empty());
    let during = std::cell::RefCell::new(Vec::new());
    apply_with(&p, &|temp, target| {
        during
            .borrow_mut()
            .push(crate::vault_ops::note_writes_free());
        fs::rename(temp, target)
    })
    .unwrap();
    assert_eq!(
        *during.borrow(),
        vec![false],
        "a stamper cannot rename in between"
    );
}

/// A plain drawing whose elements link `[[Old]]` and `[[Old#H|a]]`: the drawing kind's own contract
/// fixture (a file that is not Markdown, for the tests below that need one).
fn drawing() -> &'static str {
    crate::index::kinds::by_id("drawing")
        .and_then(|k| k.links)
        .and_then(|l| l.fixture)
        .expect("the drawing kind has a fixture")
        .1
}

#[test]
fn a_drawing_whose_commit_fails_is_restored_with_everything_else() {
    use std::cell::Cell;
    let (_v, _d, root, index) = vault(&[
        ("Old.md", "o\n"),
        ("Home.md", "[[Old]]\n"),
        ("Arch.excalidraw", drawing()),
    ]);
    let p = plan(&root, &index, "Old.md", "New.md", true).unwrap();
    assert_eq!(p.edits.len(), 2, "the drawing and the note");
    let calls = Cell::new(0);
    let e = apply_with(&p, &|temp, target| {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            Err(std::io::Error::other("injected"))
        } else {
            fs::rename(temp, target)
        }
    })
    .unwrap_err();
    assert!(e.changed.is_empty() && !e.moved, "{e}");
    assert!(root.join("Old.md").exists() && !root.join("New.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("Home.md")).unwrap(),
        "[[Old]]\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("Arch.excalidraw")).unwrap(),
        drawing()
    );
    let strays = fs::read_dir(&root)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".~"))
        .count();
    assert_eq!(strays, 0);
}

#[test]
fn a_rename_with_a_feature_off_rewrites_the_same_files_as_with_it_on() {
    let files = [
        ("Old.md", "o\n"),
        ("Home.md", "[[Old]]\n"),
        ("q.base", "x: link(\"Old\")\n"),
        ("Arch.excalidraw", drawing()),
    ];
    let edits = |off: &[&str]| {
        let policy = crate::code_files::Policy {
            features_off: off.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        crate::code_files::with_policy_for_test(policy, || {
            let (_v, _d, root, index) = vault(&files);
            let p = plan(&root, &index, "Old.md", "New.md", true).unwrap();
            let mut e: Vec<_> = p
                .edits
                .iter()
                .map(|e| (e.rel.clone(), e.after.clone(), e.links))
                .collect();
            e.sort();
            e
        })
    };
    let on = edits(&[]);
    assert_eq!(on.len(), 3, "{on:?}");
    assert_eq!(edits(&["bases"]), on);
    assert_eq!(edits(&["excalidraw"]), on);
    assert_eq!(edits(&["bases", "excalidraw"]), on);
}

#[test]
fn what_a_kind_reads_as_a_link_its_entry_rewrites() {
    use crate::index::kinds::registry;
    use crate::index::link_rewrite::LinkSource;
    use crate::index::resolve::PathIndex;
    let mut tested = 0;
    for kind in registry() {
        let (Some(extract), Some(links)) = (&kind.extract, &kind.links) else {
            continue;
        };
        let (path, text) = links.fixture.unwrap_or_else(|| {
            panic!(
                "kind {} reads and rewrites links: give its entry a fixture",
                kind.id
            )
        });
        let read = |text: &str| {
            (extract.run)(Path::new(path), text.as_bytes())
                .unwrap()
                .links
        };
        // the fixture links `Old` in one or both forms (`[[Old]]`, `[[Old#H|a]]`): a kind with a
        // single link (a chart's `source`) has one
        let found = read(text);
        assert!(
            !found.is_empty()
                && found
                    .iter()
                    .all(|l| ["[[Old]]", "[[Old#H|a]]"].contains(&l.as_str())),
            "{}: {found:?}",
            kind.id
        );
        let before = PathIndex::from_paths(["Old.md".to_string(), path.to_string()]);
        let after = PathIndex::from_paths(["New.md".to_string(), path.to_string()]);
        let moves = Moves::from([("Old.md".to_string(), "New.md".to_string())]);
        let rw = (links.rewrite)(&LinkSource {
            text,
            src: path,
            src_after: path,
            moves: &moves,
            before: &before,
            after: &after,
        })
        .unwrap();
        assert_eq!(rw.changed, found.len(), "{}", kind.id);
        let renamed: Vec<String> = found.iter().map(|l| l.replace("[[Old", "[[New")).collect();
        assert_eq!(read(&rw.text), renamed, "{}", kind.id);
        tested += 1;
    }
    assert!(tested >= 2, "the drawing and the chart");
}

#[test]
fn relocate_names_no_file_format() {
    // the dispatcher knows no suffix and no kind id: the registry says what rewrites a file
    let source = include_str!("mod.rs");
    let code = source.split("#[cfg(test)]").next().unwrap();
    let mut words: Vec<String> = Vec::new();
    for kind in crate::index::kinds::registry() {
        words.push(format!("\"{}\"", kind.id));
        words.extend(kind.matches.iter().map(|m| format!("\"{m}\"")));
    }
    // nor a test of one: the registry answers "which kind is this file"
    words.push("is_markdown_rel".into());
    words.push("ends_with(\"".into());
    for line in code.lines().filter(|l| !l.trim_start().starts_with("//")) {
        for w in &words {
            assert!(
                !line.contains(w.as_str()),
                "relocate/mod.rs names {w}: {line}"
            );
        }
    }
}

/// A folder move with a feature off: the files of the switched-off kind are moved and rewritten at
/// their new place, like the ones the index lists.
#[test]
fn a_folder_move_with_a_feature_off_rewrites_its_unlisted_files_at_their_new_place() {
    let policy = |off: &str| crate::code_files::Policy {
        features_off: [off.to_string()].into(),
        ..Default::default()
    };
    let drawing_text = drawing().replace("[[Old", "[[docs/Old");
    for (off, file, text, want) in [
        (
            "excalidraw",
            "docs/Arch.excalidraw",
            drawing_text.as_str(),
            drawing_text
                .replace("[[docs/Old", "[[notes/Old")
                .replace("\"version\":1", "\"version\":2"),
        ),
        (
            "bases",
            "docs/q.base",
            "x: link(\"docs/Old\")\n",
            "x: link(\"notes/Old\")\n".to_string(),
        ),
    ] {
        crate::code_files::with_policy_for_test(policy(off), || {
            let (_v, _d, root, index) = vault(&[("docs/Old.md", "o\n"), (file, text)]);
            let p = plan(&root, &index, "docs", "notes", true).unwrap();
            apply(&p).unwrap_or_else(|e| panic!("{off}: {e}"));
            let moved = file.replace("docs/", "notes/");
            assert_eq!(
                fs::read_to_string(root.join(&moved)).unwrap(),
                want,
                "{off}"
            );
            assert!(!root.join("docs").exists());
        });
    }
}

#[test]
fn a_markdown_file_that_is_no_listed_kind_is_still_a_note_to_a_rename() {
    let (_v, _d, root, index) = vault(&[("n/Src.markdown", "[[./Side]]\n"), ("n/Side.md", "s\n")]);
    let p = plan(&root, &index, "n/Src.markdown", "deep/Src.markdown", true).unwrap();
    apply(&p).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("deep/Src.markdown")).unwrap(),
        "[[../n/Side]]\n"
    );
}

#[test]
fn a_drawing_above_the_read_guard_is_never_read_with_the_feature_on_or_off() {
    let big = format!(
        "{}{}",
        drawing()
            .replacen("\"link\":\"[[Old]]\"", "\"link\":\"[[Old]]\",\"pad\":\"", 1)
            .trim_end_matches("}")
            .trim_end_matches("]"),
        "x".repeat(usize::try_from(crate::code_files::max_read_bytes()).unwrap() + 1)
    );
    let edits = |off: &[&str]| {
        let policy = crate::code_files::Policy {
            features_off: off.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        crate::code_files::with_policy_for_test(policy, || {
            let (_v, _d, root, index) = vault(&[("Old.md", "o\n"), ("Big.excalidraw", &big)]);
            let p = plan(&root, &index, "Old.md", "New.md", true).unwrap();
            (p.edits.len(), p.unreadable.len())
        })
    };
    assert_eq!(edits(&[]), (0, 0));
    assert_eq!(edits(&["excalidraw"]), (0, 0));
}

#[test]
fn move_path_counts_the_files_it_could_not_read() {
    let (_v, _d, root, index) = vault(&[
        ("Old.md", "o\n"),
        ("Home.md", "[[Old]]\n"),
        ("Arch.excalidraw", drawing()),
    ]);
    fs::write(root.join("Arch.excalidraw"), "{ broken [[Old]]").unwrap();
    let m = move_path(&root, Some(&index), MoveScope::Strict, "Old.md", "New.md").unwrap();
    assert_eq!((m.files, m.unreadable), (1, 1));
}

#[test]
fn a_link_between_two_unlisted_files_follows_a_folder_move() {
    let policy = crate::code_files::Policy {
        features_off: ["excalidraw".to_string()].into(),
        ..Default::default()
    };
    crate::code_files::with_policy_for_test(policy, || {
        let target = drawing().replace("[[Old", "[[x");
        let ref_ = drawing().replace("[[Old", "[[docs/Target.excalidraw");
        let (_v, _d, root, index) = vault(&[
            ("docs/Target.excalidraw", target.as_str()),
            ("docs/Ref.excalidraw", ref_.as_str()),
        ]);
        let p = plan(&root, &index, "docs", "notes", true).unwrap();
        apply(&p).unwrap();
        let text = fs::read_to_string(root.join("notes/Ref.excalidraw")).unwrap();
        assert!(text.contains("[[notes/Target.excalidraw]]"), "{text}");
    });
}

#[test]
fn an_authorized_rename_of_a_drawing_note_still_validates_its_name() {
    let (_v, _d, root, index) = vault(&[
        ("S.excalidraw.md", "x\n"),
        ("Home.md", "[[S.excalidraw]]\n"),
    ]);
    let go = |to: &str| {
        move_path(
            &root,
            Some(&index),
            MoveScope::Authorized,
            "S.excalidraw.md",
            to,
        )
    };
    assert!(go("a#b.excalidraw.md").is_err());
    assert!(go("fine.excalidraw.md").is_ok());
}

const FOREIGN_CHAT: &str = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n[[Old]]\n";
const OWN_CHAT: &str = "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\nOwn body.\n";
const LEGACY_CHAT: &str =
    "---\nwriter-chat-id: 33333333-3333-4333-8333-333333333333\n---\n\nLegacy body.\n";

#[test]
fn moving_a_foreign_owned_chat_note_is_refused_and_changes_nothing() {
    let foreign = ".writer/chats/2026-01-01-foreign-11111111.md";
    let (_v, _d, root, index) = vault(&[("Old.md", "o\n"), (foreign, FOREIGN_CHAT)]);
    let message = crate::agent::chat_store::ownership_refused_message();
    let target = ".writer/chats/2026-01-01-moved-11111111.md";
    let err = plan_for_device(&root, &index, foreign, target, true, Some("dev-a")).unwrap_err();
    assert!(
        matches!(err, VaultOpError::Refused(ref m) if m == message),
        "{err:?}"
    );
    let err = move_path_filtered(
        &root,
        Some(&index),
        MoveScope::Strict,
        foreign,
        target,
        LinkEdits::All(Some("dev-a")),
    )
    .unwrap_err();
    assert!(
        matches!(err, VaultOpError::Refused(ref m) if m == message),
        "{err:?}"
    );
    assert!(root.join(foreign).is_file() && !root.join(target).exists());
    assert_eq!(
        fs::read_to_string(root.join(foreign)).unwrap(),
        FOREIGN_CHAT
    );
    assert_eq!(fs::read_to_string(root.join("Old.md")).unwrap(), "o\n");
}

#[test]
fn moving_an_own_or_legacy_chat_note_succeeds_and_relinks_own_and_legacy_referrers() {
    let own = ".writer/chats/2026-01-01-own-22222222.md";
    let own_ref = ".writer/chats/2026-01-02-own-ref-44444444.md";
    let legacy_ref = ".writer/chats/2026-01-03-legacy-ref-55555555.md";
    let foreign_ref = ".writer/chats/2026-01-04-foreign-ref-66666666.md";
    let own_referrer = "---\nwriter-chat-id: 44444444-4444-4444-8444-444444444444\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\n[[2026-01-01-own-22222222]]\n";
    let legacy_referrer = "---\nwriter-chat-id: 55555555-5555-4555-8555-555555555555\n---\n\n[[2026-01-01-own-22222222]]\n";
    let foreign_referrer = "---\nwriter-chat-id: 66666666-6666-4666-8666-666666666666\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n[[2026-01-01-own-22222222]]\n";
    let (_v, _d, root, index) = vault(&[
        (own, OWN_CHAT),
        (own_ref, own_referrer),
        (legacy_ref, legacy_referrer),
        (foreign_ref, foreign_referrer),
        ("Home.md", "[[2026-01-01-own-22222222]]\n"),
    ]);
    let target = ".writer/chats/2026-01-05-renamed-22222222.md";
    let moved = move_path_filtered(
        &root,
        Some(&index),
        MoveScope::Strict,
        own,
        target,
        LinkEdits::All(Some("dev-a")),
    )
    .unwrap();
    assert!(moved.links_updated);
    assert!(root.join(target).is_file() && !root.join(own).exists());
    let new_stem = "2026-01-05-renamed-22222222";
    assert_eq!(
        fs::read_to_string(root.join("Home.md")).unwrap(),
        format!("[[{new_stem}]]\n")
    );
    assert_eq!(
        fs::read_to_string(root.join(own_ref)).unwrap(),
        own_referrer.replace("2026-01-01-own-22222222", new_stem),
        "this device's own chat-note referrer is rewritten"
    );
    assert_eq!(
        fs::read_to_string(root.join(legacy_ref)).unwrap(),
        legacy_referrer.replace("2026-01-01-own-22222222", new_stem),
        "a legacy chat-note referrer is rewritten"
    );
    assert_eq!(
        fs::read_to_string(root.join(foreign_ref)).unwrap(),
        foreign_referrer,
        "a foreign chat-note referrer is untouched"
    );
    assert_eq!(
        moved.foreign, 1,
        "the foreign chat-note referrer is reported, not silently clean"
    );

    // a legacy/unowned chat note may be moved too
    let legacy = ".writer/chats/2026-01-01-legacy-33333333.md";
    let (_v2, _d2, root2, index2) = vault(&[(legacy, LEGACY_CHAT)]);
    let target2 = ".writer/chats/2026-01-06-moved-33333333.md";
    move_path_filtered(
        &root2,
        Some(&index2),
        MoveScope::Strict,
        legacy,
        target2,
        LinkEdits::All(Some("dev-a")),
    )
    .unwrap();
    assert!(root2.join(target2).is_file() && !root2.join(legacy).exists());
}

#[test]
fn except_chat_notes_refuses_an_owned_target_and_allows_a_legacy_one() {
    let owned = ".writer/chats/2026-01-01-own-22222222.md";
    let legacy = ".writer/chats/2026-01-01-legacy-33333333.md";
    let (_v, _d, root, index) = vault(&[(owned, OWN_CHAT), (legacy, LEGACY_CHAT)]);
    let message = crate::agent::chat_store::ownership_refused_message();
    let err = move_path_filtered(
        &root,
        Some(&index),
        MoveScope::Strict,
        owned,
        ".writer/chats/2026-01-02-moved-22222222.md",
        LinkEdits::ExceptChatNotes,
    )
    .unwrap_err();
    assert!(
        matches!(err, VaultOpError::Refused(ref m) if m == message),
        "an owned note fails closed without a device id: {err:?}"
    );
    assert!(root.join(owned).is_file());
    let target = ".writer/chats/2026-01-02-moved-33333333.md";
    move_path_filtered(
        &root,
        Some(&index),
        MoveScope::Strict,
        legacy,
        target,
        LinkEdits::ExceptChatNotes,
    )
    .unwrap();
    assert!(root.join(target).is_file() && !root.join(legacy).exists());
}

#[test]
fn a_folder_move_containing_a_foreign_child_chat_note_still_succeeds() {
    let child = "Project/.chats/2026-01-01-foreign-11111111.md";
    let (_v, _d, root, index) = vault(&[
        ("Project/project.md", "---\ncopilot-project-id: x\n---\n"),
        (child, FOREIGN_CHAT),
    ]);
    move_path_filtered(
        &root,
        Some(&index),
        MoveScope::Strict,
        "Project",
        "Moved",
        LinkEdits::All(Some("dev-a")),
    )
    .unwrap();
    assert!(!root.join("Project").exists());
    assert_eq!(
        fs::read_to_string(root.join("Moved/.chats/2026-01-01-foreign-11111111.md")).unwrap(),
        FOREIGN_CHAT
    );
}

#[cfg(unix)]
#[test]
fn a_chat_shaped_move_through_a_symlink_is_refused() {
    let (_v, _d, root, index) = vault(&[
        ("RealChats/note.md", OWN_CHAT),
        ("RealChats/foreign.md", FOREIGN_CHAT),
    ]);
    fs::create_dir_all(root.join("Project")).unwrap();
    std::os::unix::fs::symlink(root.join("RealChats"), root.join("Project/.chats")).unwrap();
    for (from, to) in [
        ("Project/.chats/note.md", ".writer/chats/out.md"),
        ("Project/.chats/foreign.md", ".writer/chats/out.md"),
        (".writer/chats/missing.md", "Project/.chats/out.md"),
    ] {
        if from == ".writer/chats/missing.md" {
            // a symlinked destination is refused before the source is even checked
            fs::create_dir_all(root.join(".writer/chats")).unwrap();
            fs::write(root.join(".writer/chats/missing.md"), LEGACY_CHAT).unwrap();
        }
        let err = move_path_filtered(
            &root,
            Some(&index),
            MoveScope::Authorized,
            from,
            to,
            LinkEdits::All(Some("dev-a")),
        )
        .unwrap_err();
        assert!(
            matches!(err, VaultOpError::Invalid(ref m) if m.contains("link")),
            "{from} -> {to}: {err:?}"
        );
    }
    assert_eq!(
        fs::read_to_string(root.join("RealChats/note.md")).unwrap(),
        OWN_CHAT
    );
    assert_eq!(
        fs::read_to_string(root.join("RealChats/foreign.md")).unwrap(),
        FOREIGN_CHAT
    );
    assert!(!root.join(".writer/chats/out.md").exists());
    assert!(root.join("Project/.chats").is_symlink());
}

#[cfg(unix)]
#[test]
fn moving_a_project_folder_through_a_symlink_is_refused() {
    let (_v, _d, root, index) =
        vault(&[("Real/Demo/project.md", "---\ncopilot-project-id: x\n---\n")]);
    fs::create_dir_all(root.join("Projects")).unwrap();
    std::os::unix::fs::symlink(root.join("Real/Demo"), root.join("Projects/Demo")).unwrap();
    let err = move_path_filtered(
        &root,
        Some(&index),
        MoveScope::Authorized,
        "Projects/Demo",
        "Archive/Projects/Demo",
        LinkEdits::All(Some("dev-a")),
    )
    .unwrap_err();
    assert!(
        matches!(err, VaultOpError::Invalid(ref m) if m.contains("link")),
        "{err:?}"
    );
    assert!(root.join("Real/Demo/project.md").is_file());
    assert!(root.join("Projects/Demo").is_symlink());
    assert!(!root.join("Archive/Projects/Demo").exists());
}

#[cfg(unix)]
#[test]
fn moving_a_foreign_owned_chat_note_reached_through_a_folder_alias_is_refused() {
    let foreign = ".writer/chats/x.md";
    let (_v, _d, root, index) = vault(&[("Old.md", "o\n"), (foreign, FOREIGN_CHAT)]);
    std::os::unix::fs::symlink(root.join(".writer/chats"), root.join("Link")).unwrap();
    let message = crate::agent::chat_store::ownership_refused_message();
    let err =
        plan_for_device(&root, &index, "Link/x.md", "moved.md", true, Some("dev-a")).unwrap_err();
    assert!(
        matches!(err, VaultOpError::Refused(ref m) if m == message),
        "{err:?}"
    );
    let err = move_path_filtered(
        &root,
        Some(&index),
        MoveScope::Strict,
        "Link/x.md",
        "moved.md",
        LinkEdits::All(Some("dev-a")),
    )
    .unwrap_err();
    assert!(
        matches!(err, VaultOpError::Refused(ref m) if m == message),
        "{err:?}"
    );
    assert!(root.join(foreign).is_file() && !root.join("moved.md").exists());
    assert_eq!(
        fs::read_to_string(root.join(foreign)).unwrap(),
        FOREIGN_CHAT
    );
}

#[cfg(unix)]
#[test]
fn moving_an_own_or_legacy_chat_note_through_a_folder_alias_is_refused_for_the_link() {
    let own = ".writer/chats/own.md";
    let legacy = ".writer/chats/legacy.md";
    let (_v, _d, root, index) = vault(&[(own, OWN_CHAT), (legacy, LEGACY_CHAT)]);
    std::os::unix::fs::symlink(root.join(".writer/chats"), root.join("Link")).unwrap();
    for from in ["Link/own.md", "Link/legacy.md"] {
        let err = move_path_filtered(
            &root,
            Some(&index),
            MoveScope::Strict,
            from,
            "moved.md",
            LinkEdits::All(Some("dev-a")),
        )
        .unwrap_err();
        assert!(
            matches!(err, VaultOpError::Invalid(ref m) if m.contains("link")),
            "{from}: {err:?}"
        );
    }
    assert!(root.join(own).is_file() && root.join(legacy).is_file());
    assert!(!root.join("moved.md").exists());
}

#[cfg(unix)]
#[test]
fn moving_a_note_to_a_chat_destination_through_a_folder_alias_is_refused() {
    let (_v, _d, root, index) = vault(&[("Plain.md", "plain\n")]);
    std::os::unix::fs::symlink(root.join(".writer/chats"), root.join("Link")).unwrap();
    fs::create_dir_all(root.join(".writer/chats")).unwrap();
    let err = plan_for_device(
        &root,
        &index,
        "Plain.md",
        "Link/out.md",
        true,
        Some("dev-a"),
    )
    .unwrap_err();
    assert!(
        matches!(err, VaultOpError::Invalid(ref m) if m.contains("link")),
        "{err:?}"
    );
    assert!(root.join("Plain.md").is_file());
    assert!(!root.join(".writer/chats/out.md").exists());
}

#[cfg(unix)]
#[test]
fn moving_a_folder_alias_to_a_chats_folder_is_refused() {
    let (_v, _d, root, index) = vault(&[(".writer/chats/x.md", OWN_CHAT), ("Plain.md", "plain\n")]);
    std::os::unix::fs::symlink(root.join(".writer/chats"), root.join("ChatsAlias")).unwrap();
    let err = move_path_filtered(
        &root,
        Some(&index),
        MoveScope::Strict,
        "ChatsAlias",
        "MovedChats",
        LinkEdits::All(Some("dev-a")),
    )
    .unwrap_err();
    assert!(
        matches!(err, VaultOpError::Invalid(ref m) if m.contains("link")),
        "{err:?}"
    );
    assert!(root.join(".writer/chats/x.md").is_file());
    assert!(!root.join("MovedChats").exists());
}
