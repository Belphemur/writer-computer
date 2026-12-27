use super::*;
use tempfile::TempDir;

const ID: &str = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";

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

fn legacy(root: &Path) -> String {
    save(root, ID, &fixture("basic.md"), None).unwrap();
    load(root, ID).unwrap().1
}

fn owner_of(text: &str) -> (Option<String>, Option<u32>, Option<i64>) {
    let m = meta_from_text(text).unwrap().unwrap();
    (m.owner, m.owner_epoch, m.owner_at)
}

fn comment(to: &str, summary: &str) -> HandoffComment {
    HandoffComment {
        from: "dev-a".into(),
        from_name: Some("Studio Mac".into()),
        to: to.into(),
        epoch: 0,
        at: 0,
        source: HandoffSource::Agent,
        reason: None,
        summary: summary.into(),
    }
}

#[test]
fn claim_sets_epoch_one_and_is_idempotent() {
    let (_d, root) = vault();
    legacy(&root);
    let s = claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    assert_eq!(s.owner.as_deref(), Some("dev-a"));
    assert_eq!(s.owner_epoch, Some(1));
    let text = load(&root, ID).unwrap().1;
    assert_eq!(owner_of(&text), (Some("dev-a".into()), Some(1), Some(1000)));
    // a second claim by the same device is a no-op (no epoch bump, no rewrite)
    let again = claim_if_unowned(&root, ID, "dev-a", 2000, &Quiet).unwrap();
    assert_eq!(again.owner_epoch, Some(1));
    let after = load(&root, ID).unwrap().1;
    assert_eq!(after, text);
    assert_eq!(
        owner_of(&after),
        (Some("dev-a".into()), Some(1), Some(1000))
    );
}

#[test]
fn claim_by_another_device_reports_ownership_changed() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let before = load(&root, ID).unwrap().1;
    let err = claim_if_unowned(&root, ID, "dev-b", 2000, &Quiet).unwrap_err();
    match err {
        ChatStoreError::OwnershipChanged { owner, epoch } => {
            assert_eq!(owner.as_deref(), Some("dev-a"));
            assert_eq!(epoch, Some(1));
        }
        other => panic!("expected OwnershipChanged, got {other:?}"),
    }
    assert_eq!(load(&root, ID).unwrap().1, before);
}

#[test]
fn stale_save_and_action_return_ownership_changed_and_write_nothing() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let disk = load(&root, ID).unwrap().1;
    let stale = ExpectedWriter::at(None, None);
    let incoming = disk.replace("Plan the Q4 review", "Stale title");
    let err = save_with(&root, ID, &incoming, None, &stale, &Quiet).unwrap_err();
    assert!(matches!(err, ChatStoreError::OwnershipChanged { .. }));
    assert_eq!(load(&root, ID).unwrap().1, disk, "stale save wrote nothing");

    let err = action_with(
        &root,
        ID,
        ChatAction::Rename,
        Some("Stale rename"),
        true,
        &ExpectedWriter::at(Some("dev-b".into()), Some(1)),
        Some("dev-b"),
        &Quiet,
    )
    .unwrap_err();
    assert!(matches!(err, ChatStoreError::OwnershipChanged { .. }));
    assert_eq!(
        load(&root, ID).unwrap().1,
        disk,
        "stale action wrote nothing"
    );

    // the matching expectation writes and keeps the owner keys through the merge
    let expected = ExpectedWriter::at(Some("dev-a".into()), Some(1));
    let ok = save_with(&root, ID, &incoming, None, &expected, &Quiet).unwrap();
    assert_eq!(ok.title, "Stale title");
    let after = load(&root, ID).unwrap().1;
    assert_eq!(
        owner_of(&after),
        (Some("dev-a".into()), Some(1), Some(1000)),
        "generic saves never change owner keys"
    );
}

#[test]
fn handoff_bumps_once_clears_session_and_stores_the_comment() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let md = load(&root, ID).unwrap().1;
    let meta = meta_from_text(&md).unwrap().unwrap();
    assert!(meta.session_id.is_some() && meta.cli_version.is_some());
    let expected = ExpectedWriter::from_meta(&meta);
    let summary = "Goal: finish the review.\n--> not a comment end.\n<tag> & text";
    let (final_md, epoch) = handoff(
        &root,
        ID,
        &expected,
        "dev-b",
        comment("dev-b", summary),
        5000,
        &Quiet,
    )
    .unwrap();
    assert_eq!(epoch, 2);
    assert_eq!(
        load(&root, ID).unwrap().1,
        final_md,
        "returns the final note"
    );
    let props = patch::read_properties(&final_md).unwrap();
    assert_eq!(prop_str(&props, K_OWNER).as_deref(), Some("dev-b"));
    assert_eq!(prop_i64(&props, K_OWNER_EPOCH), Some(2));
    assert_eq!(prop_i64(&props, K_OWNER_AT), Some(5000));
    assert_eq!(prop_i64(&props, K_UPDATED), Some(5000));
    assert_eq!(prop_str(&props, K_SESSION), None);
    assert_eq!(prop_str(&props, K_CLI_VERSION), None);
    // the comment parsed back and is never in a message's text
    let (parsed_meta, body) = parse_note(&final_md).unwrap();
    assert_eq!(parsed_meta.owner.as_deref(), Some("dev-b"));
    let c = body.handoff.clone().expect("handoff comment");
    assert_eq!(c.from, "dev-a");
    assert_eq!(c.from_name.as_deref(), Some("Studio Mac"));
    assert_eq!(c.to, "dev-b");
    assert_eq!(c.epoch, 2);
    assert_eq!(c.at, 5000);
    assert_eq!(c.source, HandoffSource::Agent);
    assert_eq!(c.summary, summary);
    assert!(body
        .turns
        .iter()
        .all(|t| !t.text.contains("writer:handoff") && !t.text.contains("not a comment end")));
    assert!(
        final_md.contains("--> not a comment end")
            || final_md.contains("--\\u003e not a comment end")
    );
    // the comment line itself cannot close early: the arrow is escaped
    let line = final_md
        .lines()
        .find(|l| l.contains("writer:handoff"))
        .unwrap();
    assert!(line.contains("--\\u003e"), "{line}");
    assert!(line.contains("\\u003c"), "{line}");
    assert_eq!(
        line.matches("-->").count(),
        1,
        "only the real close: {line}"
    );

    // a second handoff with the same expectation refuses and changes nothing
    let before = load(&root, ID).unwrap().1;
    let err = handoff(
        &root,
        ID,
        &expected,
        "dev-c",
        comment("dev-c", "again"),
        9000,
        &Quiet,
    )
    .unwrap_err();
    assert!(matches!(err, ChatStoreError::OwnershipChanged { .. }));
    assert_eq!(load(&root, ID).unwrap().1, before);
    assert_eq!(owner_of(&before).1, Some(2), "bumped only once");
}

#[test]
fn two_concurrent_handoffs_bump_the_epoch_once() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let expected = ExpectedWriter::from_meta(&meta);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let results: Vec<_> = (0..2)
        .map(|i| {
            let root = root.clone();
            let expected = expected.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                handoff(
                    &root,
                    ID,
                    &expected,
                    "dev-b",
                    comment("dev-b", &format!("summary {i}")),
                    5000,
                    &Quiet,
                )
            })
        })
        .collect();
    let results: Vec<_> = results.into_iter().map(|t| t.join().unwrap()).collect();
    let ok = results.iter().filter(|r| r.is_ok()).count();
    let changed = results
        .iter()
        .filter(|r| matches!(r, Err(ChatStoreError::OwnershipChanged { .. })))
        .count();
    assert_eq!((ok, changed), (1, 1), "{results:?}");
    let after = load(&root, ID).unwrap().1;
    assert_eq!(owner_of(&after).1, Some(2));
}

/// The note comes back as it was, session id included, owned one epoch above the handoff; one that
/// changed after the handoff is left as it is.
#[test]
fn undo_handoff_restores_the_note_at_a_newer_epoch_and_spares_a_changed_one() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let give = || {
        let before = load(&root, ID).unwrap().1;
        let expected = ExpectedWriter::from_meta(&meta_from_text(&before).unwrap().unwrap());
        let given = handoff(
            &root,
            ID,
            &expected,
            "dev-b",
            comment("dev-b", "summary"),
            5000,
            &Quiet,
        )
        .unwrap()
        .0;
        (before, given)
    };
    let (before, given) = give();
    undo_handoff(&root, ID, &given, &before, "dev-a", 6000, &Quiet).unwrap();
    let back = load(&root, ID).unwrap().1;
    assert_eq!(owner_of(&back), (Some("dev-a".into()), Some(3), Some(6000)));
    // but for the epoch and the time of the change, byte for byte
    assert_eq!(
        back,
        before
            .replace("writer-chat-owner-epoch: 1", "writer-chat-owner-epoch: 3")
            .replace("writer-chat-owner-at: 1000", "writer-chat-owner-at: 6000")
    );

    let (before, given) = give();
    let path = find(&root, ID).unwrap().unwrap();
    let edited = format!("{given}\nadded by hand\n");
    std::fs::write(&path, &edited).unwrap();
    let err = undo_handoff(&root, ID, &given, &before, "dev-a", 6000, &Quiet).unwrap_err();
    assert!(matches!(err, ChatStoreError::OwnershipChanged { .. }));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
}

/// A chat its holder never had comes back with what the agent must know of it; one that went on
/// is not touched.
#[test]
fn take_back_keeps_the_summary_and_refuses_a_chat_that_moved_on() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let expected = ExpectedWriter::at(Some("dev-a".into()), Some(1));
    let note = comment("dev-b", "the summary");
    handoff(&root, ID, &expected, "dev-b", note, 5000, &Quiet).unwrap();
    take_back(&root, ID, "dev-b", 2, "dev-a", 6000, &Quiet).unwrap();
    let back = load(&root, ID).unwrap().1;
    assert_eq!(owner_of(&back), (Some("dev-a".into()), Some(3), Some(6000)));
    let kept = parse_body(&back).handoff.unwrap();
    assert_eq!(
        (kept.to.as_str(), kept.epoch, kept.summary.as_str()),
        ("dev-a", 3, "the summary")
    );
    let err = take_back(&root, ID, "dev-b", 2, "dev-a", 7000, &Quiet).unwrap_err();
    assert!(matches!(err, ChatStoreError::OwnershipChanged { .. }));
    assert_eq!(load(&root, ID).unwrap().1, back);
}

#[test]
fn a_failing_handoff_write_leaves_the_note_intact() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let path = find(&root, ID).unwrap().unwrap();
    let dir = path.parent().unwrap().to_path_buf();
    let before = load(&root, ID).unwrap().1;
    let meta = meta_from_text(&before).unwrap().unwrap();
    let expected = ExpectedWriter::from_meta(&meta);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let old = std::fs::metadata(&dir).unwrap().permissions();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let res = handoff(
            &root,
            ID,
            &expected,
            "dev-b",
            comment("dev-b", "summary"),
            5000,
            &Quiet,
        );
        std::fs::set_permissions(&dir, old).unwrap();
        assert!(res.is_err(), "write into a read-only folder fails");
    }
    assert_eq!(
        load(&root, ID).unwrap().1,
        before,
        "note intact on failed write"
    );
    assert_eq!(
        owner_of(&before),
        (Some("dev-a".into()), Some(1), Some(1000))
    );
}

#[test]
fn adopt_owned_handoff_validates_and_writes_exact_bytes() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let expected = ExpectedWriter::from_meta(&meta);
    let (final_md, epoch) = handoff(
        &root,
        ID,
        &expected,
        "dev-b",
        comment("dev-b", "Goal: carry on."),
        5000,
        &Quiet,
    )
    .unwrap();

    // wrong device or epoch refuses and writes nothing
    let before = load(&root, ID).unwrap().1;
    assert!(adopt_owned_handoff(&root, ID, "dev-a", &final_md, epoch, &Quiet).is_err());
    assert!(adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch + 1, &Quiet).is_err());
    assert_eq!(load(&root, ID).unwrap().1, before);

    // make the local note differ (an older local copy), then adopt the exact bytes
    let local = patch::set_property(
        &before.replace("Plan the Q4 review", "Local title"),
        K_UPDATED,
        &json!(4000),
        None,
    )
    .unwrap();
    save_with(
        &root,
        ID,
        &local,
        None,
        &ExpectedWriter::at(Some("dev-b".into()), Some(2)),
        &Quiet,
    )
    .unwrap();
    let local_disk = load(&root, ID).unwrap().1;
    assert_eq!(
        meta_from_text(&local_disk).unwrap().unwrap().updated_at,
        4000,
        "the local copy is older than the handoff snapshot"
    );
    assert_ne!(local_disk, final_md);
    // same owner/epoch with different bytes refuses even when the local stamp is behind
    let err = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &Quiet).unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "{err:?}"
    );
    assert_eq!(load(&root, ID).unwrap().1, local_disk);

    // a lower disk epoch is the pre-handoff state and is advanced by the adopt
    let path = find(&root, ID).unwrap().unwrap();
    let pre = patch::set_property(&final_md, K_OWNER, &json!("dev-a"), None).unwrap();
    let pre = patch::set_property(&pre, K_OWNER_EPOCH, &json!(1), None).unwrap();
    std::fs::write(&path, &pre).unwrap();
    let seen = std::sync::Mutex::new(Vec::new());
    let adopted = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &|p: &Path| {
        seen.lock().unwrap().push(p.to_path_buf())
    })
    .unwrap();
    assert_eq!(adopted.owner.as_deref(), Some("dev-b"));
    assert_eq!(load(&root, ID).unwrap().1, final_md, "byte exact");
    assert_eq!(
        *seen.lock().unwrap(),
        vec![path],
        "own-write mark saw the path"
    );
}

#[test]
fn adopt_owned_handoff_refuses_a_disk_note_that_moved_on() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let (final_md, epoch) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        comment("dev-b", "Goal: carry on."),
        5000,
        &Quiet,
    )
    .unwrap();
    assert_eq!(epoch, 2);
    // move the disk note to dev-c at epoch 3
    let meta_b = meta_from_text(&final_md).unwrap().unwrap();
    let (_, epoch3) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta_b),
        "dev-c",
        comment("dev-c", "next"),
        6000,
        &Quiet,
    )
    .unwrap();
    assert_eq!(epoch3, 3);
    let at_dev_c = load(&root, ID).unwrap().1;
    let err = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &Quiet).unwrap_err();
    match err {
        ChatStoreError::OwnershipChanged { owner, epoch } => {
            assert_eq!(owner.as_deref(), Some("dev-c"));
            assert_eq!(epoch, Some(3));
        }
        other => panic!("expected OwnershipChanged, got {other:?}"),
    }
    assert_eq!(load(&root, ID).unwrap().1, at_dev_c);

    // move it to dev-b at epoch 4: a newer epoch of the same device also refuses the stale adopt
    let meta_c = meta_from_text(&at_dev_c).unwrap().unwrap();
    let (_, epoch4) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta_c),
        "dev-b",
        comment("dev-b", "back"),
        7000,
        &Quiet,
    )
    .unwrap();
    assert_eq!(epoch4, 4);
    let at_dev_b4 = load(&root, ID).unwrap().1;
    let err = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &Quiet).unwrap_err();
    match err {
        ChatStoreError::OwnershipChanged { owner, epoch } => {
            assert_eq!(owner.as_deref(), Some("dev-b"));
            assert_eq!(epoch, Some(4));
        }
        other => panic!("expected OwnershipChanged, got {other:?}"),
    }
    assert_eq!(load(&root, ID).unwrap().1, at_dev_b4);
}

#[test]
fn adopt_owned_handoff_refuses_markdown_over_max_note_bytes() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let (final_md, epoch) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        comment("dev-b", "Goal: carry on."),
        5000,
        &Quiet,
    )
    .unwrap();
    let mut huge = final_md.clone();
    huge.push_str(&"x".repeat(MAX_NOTE_BYTES));
    assert!(huge.len() > MAX_NOTE_BYTES);
    let err = adopt_owned_handoff(&root, ID, "dev-b", &huge, epoch, &Quiet).unwrap_err();
    assert!(
        matches!(err, ChatStoreError::Invalid(ref m) if m.contains("MAX_NOTE_BYTES") || m.contains("larger than")),
        "{err:?}"
    );
    assert_eq!(load(&root, ID).unwrap().1, final_md, "nothing was written");
}

#[test]
fn bound_note_keeps_the_handoff_comment_byte_for_byte() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let (final_md, _) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        comment("dev-b", "Goal: summary."),
        5000,
        &Quiet,
    )
    .unwrap();
    let line = final_md
        .lines()
        .find(|l| l.contains("writer:handoff"))
        .unwrap();
    // grow the note to ~1 MiB with old messages before the tail
    let body_start = crate::index::frontmatter::split(&final_md).body_start;
    let mut big = String::from(&final_md[..body_start]);
    for i in 0..1600 {
        big.push_str(&format!(
            "\n## assistant · 2026-11-17 09:13\n<!-- writer:msg {{\"id\":\"a{i}\",\"at\":1}} -->\n\n{}\n",
            "x".repeat(700)
        ));
    }
    big.push('\n');
    big.push_str(line);
    big.push('\n');
    assert!(big.len() > MAX_NOTE_BYTES, "{}", big.len());
    let bounded = bound_note(&big, MAX_NOTE_BYTES).unwrap();
    assert!(bounded.len() <= MAX_NOTE_BYTES);
    assert!(bounded.contains(line), "the comment survived byte-for-byte");
    assert!(bounded.contains("writer:trimmed") || bounded.contains("writer:truncated"));
    assert!(parse_note(&bounded).unwrap().1.handoff.is_some());

    // a comment that cannot fit the bound is refused, never truncated
    assert!(bound_note(&big, 200).is_err());
    let huge = comment("dev-b", &"y".repeat(5000));
    let with_huge = with_handoff_comment(&fixture("basic.md"), &huge);
    assert!(bound_note(&with_huge, 1000).is_err());
}

#[test]
fn bound_note_strips_thousands_of_handoff_comments_iteratively() {
    let line = "<!-- writer:handoff {\"from\":\"dev-a\",\"to\":\"dev-b\",\"epoch\":2,\"at\":5,\"source\":\"agent\",\"summary\":\"Goal\"} -->";
    let mut text = format!(
        "---\nwriter-chat-id: {ID}\n---\n\n## user · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"m1\",\"at\":1}} -->\n\n{}\n\n",
        "x".repeat(2000)
    );
    for _ in 0..5000 {
        text.push_str(line);
        text.push('\n');
    }
    assert!(text.len() > 300_000);
    let bounded = bound_note(&text, 1_000).unwrap();
    assert!(bounded.len() <= 1_000, "{} bytes", bounded.len());
    assert!(bounded.ends_with(&format!("{line}\n")));
    let (_, body) = parse_note(&bounded).unwrap();
    assert_eq!(body.handoff.map(|h| h.summary), Some("Goal".into()));
    assert!(!body.turns.is_empty(), "the newest header survived");
}

#[test]
fn handoff_comment_json_escapes_and_omits_an_oversized_from_name() {
    let mut c = comment("dev-b", "a --> b < c > d");
    c.from_name = Some("n".repeat(81));
    let line = c.comment_line();
    assert!(line.starts_with("<!-- writer:handoff {"), "{line}");
    assert!(line.ends_with(" -->"), "{line}");
    assert!(!line.contains("fromName"), "{line}");
    assert!(line.contains("a --\\u003e b \\u003c c \\u003e d"), "{line}");
    assert_eq!(line.matches("-->").count(), 1, "{line}");
    // round trip through parse_body
    let note = format!("---\nwriter-chat-id: {ID}\n---\n\n{line}\n");
    let body = parse_body(&note[crate::index::frontmatter::split(&note).body_start..]);
    let parsed = body.handoff.expect("parsed");
    assert_eq!(parsed.from_name, None);
    assert_eq!(parsed.summary, "a --> b < c > d");
    // a name of exactly the cap is kept
    let mut ok = comment("dev-b", "x");
    ok.from_name = Some("n".repeat(max_handoff_from_name_chars()));
    let line = ok.comment_line();
    assert!(
        line.contains(&format!(
            "\"fromName\":\"{}\"",
            "n".repeat(max_handoff_from_name_chars())
        )),
        "{line}"
    );
}

#[test]
fn handoff_comment_order_follows_the_shared_field_list_one_source() {
    let mut c = comment("dev-b", "Goal");
    c.from_name = Some("Studio Mac".into());
    c.reason = Some("provider".into());
    let shared: Vec<&str> = handoff_field_order().iter().map(|s| s.as_str()).collect();
    // the plain struct serialization matches the shared list order too (catches struct drift)
    let plain: Value = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
    let plain_keys: Vec<&str> = plain
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(plain_keys, shared);
    // the comment line emits every shared field once, in the shared order
    let line = c.comment_line();
    let payload = line
        .strip_prefix("<!-- writer:handoff ")
        .and_then(|s| s.strip_suffix(" -->"))
        .expect("comment shape");
    let parsed: Value = serde_json::from_str(payload).unwrap();
    let keys: Vec<&str> = parsed
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(keys, shared);
    assert_eq!(
        keys,
        ["from", "fromName", "to", "epoch", "at", "source", "reason", "summary"]
    );
}

#[test]
fn handoff_rules_come_from_the_shared_file_and_keep_the_field_order() {
    assert_eq!(max_handoff_device_id_chars(), 120);
    assert_eq!(max_handoff_from_name_chars(), 80);
    assert_eq!(max_handoff_reason_chars(), 120);
    assert_eq!(
        max_handoff_summary_chars(),
        crate::agent::branch::max_summary_chars()
    );
    assert_eq!(
        handoff_field_order(),
        ["from", "fromName", "to", "epoch", "at", "source", "reason", "summary"]
    );
    let mut c = comment("dev-b", "Goal");
    c.from_name = Some("Studio Mac".into());
    c.reason = Some("provider".into());
    let line = c.comment_line();
    let mut at = 0usize;
    for field in handoff_field_order() {
        let needle = format!("\"{field}\":");
        let found = line[at..]
            .find(&needle)
            .unwrap_or_else(|| panic!("{field} missing or out of order in {line}"));
        at += found + needle.len();
    }
}

#[test]
fn handoff_requires_a_complete_current_ownership_pair() {
    let (_d, root) = vault();
    legacy(&root);
    let before = load(&root, ID).unwrap().1;
    // a legacy note has no owner to hand off from: ExpectedWriter::none() is refused
    let err = handoff(
        &root,
        ID,
        &ExpectedWriter::none(),
        "dev-b",
        comment("dev-b", "summary"),
        5000,
        &Quiet,
    )
    .unwrap_err();
    assert!(matches!(err, ChatStoreError::Invalid(_)), "{err:?}");
    assert_eq!(load(&root, ID).unwrap().1, before);

    // an owner without an epoch is malformed: refused by handoff and by a regular save
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let path = find(&root, ID).unwrap().unwrap();
    let claimed = load(&root, ID).unwrap().1;
    let broken = patch::remove_property(&claimed, K_OWNER_EPOCH).unwrap();
    std::fs::write(&path, &broken).unwrap();
    let meta = meta_from_text(&broken).unwrap().unwrap();
    assert_eq!(meta.owner.as_deref(), Some("dev-a"));
    assert_eq!(meta.owner_epoch, None);
    let err = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        comment("dev-b", "summary"),
        5000,
        &Quiet,
    )
    .unwrap_err();
    assert!(matches!(err, ChatStoreError::Invalid(_)), "{err:?}");
    let incoming = broken.replace("Plan the Q4 review", "Other title");
    let err = save_with(
        &root,
        ID,
        &incoming,
        None,
        &ExpectedWriter::at(Some("dev-a".into()), Some(1)),
        &Quiet,
    )
    .unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "{err:?}"
    );
    assert_eq!(load(&root, ID).unwrap().1, broken);
}

#[test]
fn handoff_derives_comment_to_and_from_from_the_ownership_change() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let mut c = comment("dev-x", "Goal: carry on.");
    c.from = "dev-wrong".into();
    let (final_md, _) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        c,
        5000,
        &Quiet,
    )
    .unwrap();
    let (meta, body) = parse_note(&final_md).unwrap();
    assert_eq!(meta.owner.as_deref(), Some("dev-b"));
    let c = body.handoff.expect("handoff comment");
    assert_eq!(c.to, "dev-b", "the comment target is the handoff target");
    assert_eq!(c.from, "dev-a", "the comment source is the current owner");
}

#[test]
fn bound_note_fits_a_handoff_comment_at_an_exact_tight_bound() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let (final_md, _) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        comment("dev-b", "Goal: summary."),
        5000,
        &Quiet,
    )
    .unwrap();
    let line = final_md
        .lines()
        .find(|l| l.contains("writer:handoff"))
        .unwrap();
    // grow the core with a long section so the bound must trim, then trim to the smallest max
    // that still fits the newest section and the comment by binary search
    let body_start = crate::index::frontmatter::split(&final_md).body_start;
    let mut big = final_md[..body_start].to_string();
    for i in 0..40 {
        big.push_str(&format!(
            "\n## assistant · 2026-11-17 09:13\n<!-- writer:msg {{\"id\":\"a{i}\",\"at\":1}} -->\n\n{}\n",
            "x".repeat(200)
        ));
    }
    big.push('\n');
    big.push_str(line);
    big.push('\n');
    let mut lo = 0usize;
    let mut hi = big.len();
    let mut best = None;
    while lo < hi {
        let mid = (lo + hi) / 2;
        match bound_note(&big, mid) {
            Ok(out) if out.len() <= mid && out.contains(line) => {
                best = Some((mid, out));
                hi = mid;
            }
            _ => lo = mid + 1,
        }
    }
    let (max, out) = best.expect("a bound exists");
    assert!(out.len() <= max);
    assert!(out.ends_with(&format!("{line}\n")));
    assert!(parse_note(&out).unwrap().1.handoff.is_some());
    // at that exact max the note still fits without spurious overshoot
    assert!(bound_note(&big, max).unwrap().len() <= max);
}

#[test]
fn a_handoff_comment_is_never_message_text_even_mid_body() {
    let note = format!(
        "---\nwriter-chat-id: {ID}\n---\n\n## user · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"m1\",\"at\":1}} -->\n\n<!-- writer:handoff {{\"from\":\"dev-a\",\"to\":\"dev-b\",\"epoch\":2,\"at\":5,\"source\":\"agent\",\"summary\":\"Goal\"}} -->\n\nAfter the comment.\n"
    );
    // the comment line sits between the message header and its text
    let body = parse_body(&note[crate::index::frontmatter::split(&note).body_start..]);
    assert!(body.handoff.is_some(), "parsed anywhere in the body");
    assert!(
        body.turns
            .iter()
            .all(|t| !t.text.contains("writer:handoff")),
        "never message text: {:?}",
        body.turns.iter().map(|t| &t.text).collect::<Vec<_>>()
    );
    assert_eq!(body.turns[0].text, "After the comment.");
}

fn meta_with_owner(owner: Option<&str>, epoch: Option<u32>) -> ChatMeta {
    let mut text = format!("---\nwriter-chat-id: {ID}\n---\n");
    if let Some(owner) = owner {
        text = set(&text, K_OWNER, &json!(owner)).unwrap();
    }
    if let Some(epoch) = epoch {
        text = set(&text, K_OWNER_EPOCH, &json!(epoch)).unwrap();
    }
    meta_from_text(&text).unwrap().unwrap()
}

#[test]
fn owner_allows_legacy_matches_matching_owner_and_refuses_other_or_half_owned() {
    let legacy = meta_with_owner(None, None);
    assert!(owner_allows(&legacy, None).is_ok());
    assert!(owner_allows(&legacy, Some("dev-a")).is_ok());

    let owned = meta_with_owner(Some("dev-a"), Some(1));
    assert!(owner_allows(&owned, Some("dev-a")).is_ok());
    let err = owner_allows(&owned, Some("dev-b")).unwrap_err();
    assert!(matches!(
        err,
        ChatStoreError::OwnershipChanged {
            owner: Some(_),
            epoch: Some(1)
        }
    ));
    assert!(matches!(
        owner_allows(&owned, None),
        Err(ChatStoreError::OwnershipChanged { .. })
    ));

    for half in [
        meta_with_owner(Some("dev-a"), None),
        meta_with_owner(None, Some(1)),
    ] {
        assert!(matches!(
            owner_allows(&half, Some("dev-a")),
            Err(ChatStoreError::OwnershipChanged { .. })
        ));
        assert!(matches!(
            owner_allows(&half, None),
            Err(ChatStoreError::OwnershipChanged { .. })
        ));
    }
}

fn strip_owner_keys(text: &str) -> String {
    let mut out = text.to_string();
    for key in [K_OWNER, K_OWNER_EPOCH, K_OWNER_AT] {
        match patch::remove_property(&out, key) {
            Ok(t) => out = t,
            Err(PatchError::NotFound(_)) => {}
            Err(e) => panic!("strip {key}: {e:?}"),
        }
    }
    out
}

#[test]
fn a_legacy_disk_refuses_a_stale_owned_expectation_and_a_legacy_writer_still_saves() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let claimed = load(&root, ID).unwrap().1;
    let path = find(&root, ID).unwrap().unwrap();
    // the owner keys vanish from the disk (a sync revert to a pre-claim copy)
    let reverted = strip_owner_keys(&claimed);
    assert!(meta_from_text(&reverted).unwrap().unwrap().owner.is_none());
    std::fs::write(&path, &reverted).unwrap();

    let incoming = reverted.replace("Plan the Q4 review", "Stale save");
    let stale = ExpectedWriter::at(Some("dev-a".into()), Some(1));
    let err = save_with(&root, ID, &incoming, None, &stale, &Quiet).unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "{err:?}"
    );
    assert_eq!(
        load(&root, ID).unwrap().1,
        reverted,
        "stale save wrote nothing"
    );

    // delete through a stale owned expectation refuses too and leaves the note
    let err = action_with(
        &root,
        ID,
        ChatAction::Delete,
        None,
        true,
        &stale,
        None,
        &Quiet,
    )
    .unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "{err:?}"
    );
    assert_eq!(
        load(&root, ID).unwrap().1,
        reverted,
        "stale delete wrote nothing"
    );

    // a writer that loaded the legacy state (no expectation) saves and leaves it legacy
    let ok = save_with(&root, ID, &incoming, None, &ExpectedWriter::none(), &Quiet).unwrap();
    assert_eq!(ok.title, "Stale save");
    let after = load(&root, ID).unwrap().1;
    assert_eq!(owner_of(&after), (None, None, None));
}

#[test]
fn update_session_fields_keeps_a_concurrent_pane_save_and_checks_the_fence() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let expected = ExpectedWriter::at(Some("dev-a".into()), Some(1));
    let before = load(&root, ID).unwrap().1;
    // a pane save carrying a new message, with the session the running turn already knows
    let incoming = format!(
        "{}\n## user · 2026-11-17 09:14\n<!-- writer:msg {{\"id\":\"m-user-2\",\"at\":1794906790000}} -->\n\nA new message.\n",
        before
            .replace(&format!("writer-chat-session-id: {ID}"), "writer-chat-session-id: ses-new")
            .replace("writer-chat-cli-version: \"2.1.325\"", "writer-chat-cli-version: \"2.1.346\"")
    );
    let slot: std::sync::Arc<
        parking_lot::Mutex<Option<std::thread::JoinHandle<Result<ChatSummary>>>>,
    > = std::sync::Arc::new(parking_lot::Mutex::new(None));
    let spawned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let root_for_save = root.clone();
    let incoming_for_save = incoming.clone();
    let expected_for_save = expected.clone();
    let writes = {
        let slot = std::sync::Arc::clone(&slot);
        let spawned = std::sync::Arc::clone(&spawned);
        move |_p: &Path| {
            if spawned.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let root = root_for_save.clone();
            let incoming = incoming_for_save.clone();
            let expected = expected_for_save.clone();
            let handle = std::thread::spawn(move || {
                tx.send(()).unwrap();
                save_with(&root, ID, &incoming, None, &expected, &Quiet)
            });
            *slot.lock() = Some(handle);
            rx.recv().unwrap();
        }
    };
    let updated = update_session_fields(
        &root,
        ID,
        &expected,
        Some("dev-a"),
        "ses-new",
        Some("2.1.346"),
        true,
        &writes,
    )
    .unwrap()
    .expect("the note exists");
    assert_eq!(updated.session_id.as_deref(), Some("ses-new"));
    let handle = slot
        .lock()
        .take()
        .expect("the pane save ran between read and write");
    let saved = handle.join().unwrap().expect("the pane save succeeds");
    assert_eq!(saved.owner.as_deref(), Some("dev-a"));
    let (meta, body) = parse_note(&load(&root, ID).unwrap().1).unwrap();
    assert_eq!(
        meta.session_id.as_deref(),
        Some("ses-new"),
        "the session update survived"
    );
    assert_eq!(meta.cli_version.as_deref(), Some("2.1.346"));
    assert!(
        body.turns.iter().any(|t| t.text.contains("A new message.")),
        "the concurrent pane save's new message survived"
    );

    // a stale expectation and a non-owner device write nothing
    let after = load(&root, ID).unwrap().1;
    let no_write = |_: &Path| panic!("a refused update must not write");
    let stale = ExpectedWriter::at(Some("dev-a".into()), Some(99));
    let err = update_session_fields(
        &root,
        ID,
        &stale,
        Some("dev-a"),
        "ses-stale",
        None,
        true,
        &no_write,
    )
    .unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "{err:?}"
    );
    assert_eq!(load(&root, ID).unwrap().1, after);
    let err = update_session_fields(
        &root,
        ID,
        &expected,
        Some("dev-b"),
        "ses-intruder",
        None,
        true,
        &no_write,
    )
    .unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "{err:?}"
    );
    assert_eq!(load(&root, ID).unwrap().1, after);
}

#[test]
fn session_start_strips_a_mid_body_handoff_comment_once_and_is_idempotent() {
    let (_d, root) = vault();
    let handoff_line = "<!-- writer:handoff {\"from\":\"dev-a\",\"to\":\"dev-b\",\"epoch\":2,\"at\":5000,\"source\":\"agent\",\"summary\":\"Goal\"} -->";
    let mid = fixture("basic.md").replacen(
        "## assistant ·",
        &format!("{handoff_line}\n\n## assistant ·"),
        1,
    );
    save(&root, ID, &mid, None).unwrap();
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let expected = ExpectedWriter::at(Some("dev-a".into()), Some(1));
    let writes = std::sync::atomic::AtomicUsize::new(0);
    let count = |_: &Path| {
        writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    };
    let first = update_session_fields(
        &root,
        ID,
        &expected,
        Some("dev-a"),
        "ses-new",
        Some("2.1.346"),
        true,
        &count,
    )
    .unwrap()
    .unwrap();
    assert_eq!(first.session_id.as_deref(), Some("ses-new"));
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 1);
    let after = load(&root, ID).unwrap().1;
    assert!(
        !after.contains("writer:handoff"),
        "mid-body comment stripped"
    );
    let (meta, body) = parse_note(&after).unwrap();
    assert_eq!(meta.session_id.as_deref(), Some("ses-new"));
    assert_eq!(meta.cli_version.as_deref(), Some("2.1.346"));
    assert!(body.handoff.is_none());
    assert!(body
        .turns
        .iter()
        .all(|t| !t.text.contains("writer:handoff")));
    // a second system/init with the same values writes nothing
    update_session_fields(
        &root,
        ID,
        &expected,
        Some("dev-a"),
        "ses-new",
        Some("2.1.346"),
        true,
        &count,
    )
    .unwrap()
    .unwrap();
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(load(&root, ID).unwrap().1, after);
}

#[test]
fn session_start_strips_a_trailing_handoff_comment_once() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let (final_md, epoch) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        comment("dev-b", "Goal: carry on."),
        5000,
        &Quiet,
    )
    .unwrap();
    assert_eq!(epoch, 2);
    assert_eq!(load(&root, ID).unwrap().1, final_md);
    let expected = ExpectedWriter::at(Some("dev-b".into()), Some(2));
    let writes = std::sync::atomic::AtomicUsize::new(0);
    let count = |_: &Path| {
        writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    };
    update_session_fields(
        &root,
        ID,
        &expected,
        Some("dev-b"),
        "ses-new",
        Some("2.1.346"),
        true,
        &count,
    )
    .unwrap()
    .unwrap();
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 1);
    let after = load(&root, ID).unwrap().1;
    assert!(!after.contains("writer:handoff"));
    assert!(parse_note(&after).unwrap().1.handoff.is_none());
    update_session_fields(
        &root,
        ID,
        &expected,
        Some("dev-b"),
        "ses-new",
        Some("2.1.346"),
        true,
        &count,
    )
    .unwrap()
    .unwrap();
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(load(&root, ID).unwrap().1, after);
}

#[cfg(unix)]
#[test]
fn a_symlinked_chat_note_is_refused_and_the_outside_target_is_untouched() {
    use std::os::unix::fs::symlink;
    let (_d, root) = vault();
    let outside_dir = tempfile::tempdir().unwrap();
    let outside = outside_dir.path().join("note.md");
    let base = fixture("basic.md");
    let owned = patch::set_property(
        &patch::set_property(&base, K_OWNER, &json!("dev-a"), None).unwrap(),
        K_OWNER_EPOCH,
        &json!(1),
        None,
    )
    .unwrap();
    std::fs::write(&outside, &owned).unwrap();
    let chats = root.join("Projects/Demo/.chats");
    std::fs::create_dir_all(&chats).unwrap();
    let link = chats.join(format!("note-{}.md", id8(ID)));
    symlink(&outside, &link).unwrap();
    let before = std::fs::read_to_string(&outside).unwrap();

    let expected = ExpectedWriter::at(Some("dev-a".into()), Some(1));
    let incoming = before.replace("Plan the Q4 review", "Stolen");
    assert!(
        save_with(&root, ID, &incoming, None, &expected, &Quiet).is_err(),
        "save_with refuses a symlinked leaf"
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), before);

    assert!(
        handoff(
            &root,
            ID,
            &expected,
            "dev-b",
            comment("dev-b", "Goal: carry on."),
            5000,
            &Quiet,
        )
        .is_err(),
        "handoff refuses a symlinked leaf"
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), before);

    std::fs::write(&outside, &base).unwrap();
    assert!(
        claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).is_err(),
        "claim_if_unowned skips the symlink and finds no note"
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), base);
    assert!(meta_from_text(&std::fs::read_to_string(&outside).unwrap())
        .unwrap()
        .unwrap()
        .owner
        .is_none());

    // adopt skips the symlinked candidate (no note found) and creates the real note in the vault,
    // never writing through the link
    let adopt_md = patch::set_property(
        &patch::set_property(&base, K_OWNER, &json!("dev-b"), None).unwrap(),
        K_OWNER_EPOCH,
        &json!(2),
        None,
    )
    .unwrap();
    let adopted = adopt_owned_handoff(&root, ID, "dev-b", &adopt_md, 2, &Quiet)
        .expect("adopt creates a real note instead of writing through the symlink");
    assert_eq!(adopted.owner.as_deref(), Some("dev-b"));
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), base);
    assert!(std::fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    let real = find(&root, ID).unwrap().unwrap();
    assert_ne!(real, link);
}

#[test]
fn adopt_owned_handoff_replay_is_idempotent_and_refuses_moved_content() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let (m2, epoch) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        comment("dev-b", "Goal: carry on."),
        5000,
        &Quiet,
    )
    .unwrap();
    assert_eq!(epoch, 2);
    // replaying the exact bytes on an unchanged disk is an idempotent no-op
    let writes = std::sync::atomic::AtomicUsize::new(0);
    let count = |_: &Path| {
        writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    };
    let adopted = adopt_owned_handoff(&root, ID, "dev-b", &m2, epoch, &count).unwrap();
    assert_eq!(adopted.owner.as_deref(), Some("dev-b"));
    assert_eq!(
        writes.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no rewrite"
    );
    assert_eq!(load(&root, ID).unwrap().1, m2);

    // different content at the same updated_at refuses too
    let local = patch::set_property(
        &m2.replace("Plan the Q4 review", "Local title"),
        K_UPDATED,
        &json!(5000),
        None,
    )
    .unwrap();
    let expected = ExpectedWriter::at(Some("dev-b".into()), Some(2));
    save_with(&root, ID, &local, None, &expected, &Quiet).unwrap();
    let same_stamp = load(&root, ID).unwrap().1;
    let err = adopt_owned_handoff(&root, ID, "dev-b", &m2, epoch, &Quiet).unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "{err:?}"
    );
    assert_eq!(load(&root, ID).unwrap().1, same_stamp);

    // a pane save after the handoff moves the note on: the replayed adopt refuses
    let newer = format!(
        "{}\n## user · 2026-11-17 09:14\n<!-- writer:msg {{\"id\":\"m-new\",\"at\":6000}} -->\n\nNewer message.\n",
        patch::set_property(&local, K_UPDATED, &json!(6000), None).unwrap()
    );
    save_with(&root, ID, &newer, None, &expected, &Quiet).unwrap();
    let after_save = load(&root, ID).unwrap().1;
    assert!(after_save.contains("Newer message."));
    let err = adopt_owned_handoff(&root, ID, "dev-b", &m2, epoch, &Quiet).unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "{err:?}"
    );
    assert_eq!(load(&root, ID).unwrap().1, after_save);
    assert!(load(&root, ID).unwrap().1.contains("Newer message."));
}

fn vault_chat_note() -> String {
    let mut t = fixture("basic.md");
    for key in [K_PROJECT, K_PROJECT_PATH] {
        if let Ok(without) = patch::remove_property(&t, key) {
            t = without;
        }
    }
    t
}

#[cfg(unix)]
#[test]
fn a_symlinked_vault_chats_folder_is_refused_and_escapes_nothing() {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_d, root) = vault();
    let outside_dir = tempfile::tempdir().unwrap();
    let outside = outside_dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".writer")).unwrap();
    symlink(&outside, root.join(VAULT_CHATS_DIR)).unwrap();

    let note = vault_chat_note();
    assert!(chats_dir(&root, None).is_err());
    assert!(all_chat_dirs(&root)
        .iter()
        .all(|d| !d.starts_with(&outside)));
    let writes = AtomicUsize::new(0);
    let count = |_: &Path| {
        writes.fetch_add(1, Ordering::SeqCst);
    };
    assert!(
        save_with(&root, ID, &note, None, &ExpectedWriter::none(), &count).is_err(),
        "save refuses a symlinked chats folder"
    );
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    assert!(
        std::fs::read_dir(&outside).unwrap().next().is_none(),
        "nothing was created outside the vault"
    );

    // an owned note planted in the outside target is never seen by find/load
    let planted = patch::set_property(
        &patch::set_property(&note, K_OWNER, &json!("dev-a"), None).unwrap(),
        K_OWNER_EPOCH,
        &json!(1),
        None,
    )
    .unwrap();
    let outside_path = outside.join(format!("2026-11-17-0912-plan-{}.md", id8(ID)));
    std::fs::write(&outside_path, &planted).unwrap();
    assert!(find(&root, ID).unwrap().is_none());
    assert!(matches!(load(&root, ID), Err(ChatStoreError::NotFound(_))));
    let expected = ExpectedWriter::at(Some("dev-a".into()), Some(1));
    assert!(matches!(
        claim_if_unowned(&root, ID, "dev-a", 2000, &Quiet),
        Err(ChatStoreError::NotFound(_))
    ));
    assert!(matches!(
        handoff(
            &root,
            ID,
            &expected,
            "dev-b",
            comment("dev-b", "Goal"),
            5000,
            &Quiet,
        ),
        Err(ChatStoreError::NotFound(_))
    ));
    assert!(adopt_owned_handoff(&root, ID, "dev-a", &planted, 1, &Quiet).is_err());
    assert_eq!(std::fs::read_to_string(&outside_path).unwrap(), planted);
}

/// The three ways a chat gets its first note: a folder on the way that became a link after the path
/// was checked costs nothing behind it, not even an empty chats folder.
#[cfg(unix)]
#[test]
fn a_new_chats_folder_is_never_made_behind_a_link_swapped_in_after_the_check() {
    let owned = patch::set_property(
        &patch::set_property(&vault_chat_note(), K_OWNER, &json!("dev-a"), None).unwrap(),
        K_OWNER_EPOCH,
        &json!(1),
        None,
    )
    .unwrap();
    let swapped = |what: &str, first_note: &dyn Fn(&Path) -> bool| {
        let (_d, root) = vault();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().canonicalize().unwrap();
        let (writer, to) = (root.join(".writer"), outside.clone());
        std::fs::create_dir_all(&writer).unwrap();
        crate::commands::fs::before_rename_hook(Some(Box::new(move |_| {
            if !writer.is_symlink() {
                std::fs::rename(&writer, writer.with_file_name("moved")).unwrap();
                std::os::unix::fs::symlink(&to, &writer).unwrap();
            }
        })));
        let refused = first_note(&root);
        crate::commands::fs::before_rename_hook(None);
        assert!(refused, "{what}");
        assert!(root.join(".writer").is_symlink(), "{what}: swapped");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "{what}");
    };
    swapped("save", &|root| {
        let none = ExpectedWriter::none();
        save_with(root, ID, &vault_chat_note(), None, &none, &Quiet).is_err()
    });
    swapped("create", &|root| {
        create_owned(root, ID, None, None, None, None, "dev-a", 1000, &Quiet).is_err()
    });
    swapped("adopt", &|root| {
        adopt_owned_handoff(root, ID, "dev-a", &owned, 1, &Quiet).is_err()
    });
}

#[cfg(unix)]
#[test]
fn a_symlinked_project_chats_folder_is_refused_and_escapes_nothing() {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_d, root) = vault();
    let outside_dir = tempfile::tempdir().unwrap();
    let outside = outside_dir.path().canonicalize().unwrap();
    symlink(&outside, root.join("Projects/Demo/.chats")).unwrap();

    let note = fixture("basic.md");
    assert!(chats_dir(&root, Some("Projects/Demo")).is_err());
    let writes = AtomicUsize::new(0);
    let count = |_: &Path| {
        writes.fetch_add(1, Ordering::SeqCst);
    };
    assert!(
        save_with(&root, ID, &note, None, &ExpectedWriter::none(), &count).is_err(),
        "save refuses a symlinked project chats folder"
    );
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    assert!(std::fs::read_dir(&outside).unwrap().next().is_none());
    assert!(find(&root, ID).unwrap().is_none());
    assert!(matches!(load(&root, ID), Err(ChatStoreError::NotFound(_))));
    assert!(list(
        &root,
        &ListOptions {
            scope: ListScope::Project(Some("Projects/Demo".into())),
            include_archived: true,
            query: None,
        }
    )
    .is_err());
}

#[cfg(unix)]
#[test]
fn symlinks_inside_the_vault_are_refused_too() {
    use std::os::unix::fs::symlink;
    let (_d, root) = vault();
    let real_writer = root.join("RealWriter");
    std::fs::create_dir_all(real_writer.join("chats")).unwrap();
    symlink(&real_writer, root.join(".writer")).unwrap();
    assert!(
        chats_dir(&root, None).is_err(),
        "a .writer link inside the vault is still a link"
    );
    assert!(save_with(
        &root,
        ID,
        &vault_chat_note(),
        None,
        &ExpectedWriter::none(),
        &Quiet,
    )
    .is_err());

    // a project folder that is itself a symlink to another vault folder is refused
    let (_d2, root2) = vault();
    let real_project = root2.join("RealProject");
    std::fs::create_dir_all(real_project.join(".chats")).unwrap();
    symlink(&real_project, root2.join("Projects/Linked")).unwrap();
    assert!(chats_dir(&root2, Some("Projects/Linked")).is_err());

    // a leaf symlink to another note in the vault is refused (existing test covers outside)
    let (_d3, root3) = vault();
    std::fs::create_dir_all(root3.join("Projects/Demo/.chats")).unwrap();
    let target = root3.join("Other.md");
    let target_text = fixture("basic.md");
    std::fs::write(&target, &target_text).unwrap();
    let leaf = root3.join(format!("Projects/Demo/.chats/x-{}.md", id8(ID)));
    symlink(&target, &leaf).unwrap();
    // a symlinked candidate is skipped, never aborted on: nothing is found and nothing is written
    // through the link
    assert!(find(&root3, ID).unwrap().is_none());
    assert!(save_with(
        &root3,
        ID,
        &target_text,
        None,
        &ExpectedWriter::none(),
        &Quiet,
    )
    .is_ok());
    assert!(std::fs::symlink_metadata(&leaf)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), target_text);

    // a symlinked candidate earlier in walk order does not stop `find` reaching the real note
    let (_d4, root4) = vault();
    std::fs::create_dir_all(root4.join(".writer/chats")).unwrap();
    std::fs::create_dir_all(root4.join("Projects/Demo/.chats")).unwrap();
    let decoy = root4.join("Decoy.md");
    std::fs::write(&decoy, "not a chat\n").unwrap();
    let bad = root4.join(format!(".writer/chats/x-{}.md", id8(ID)));
    symlink(&decoy, &bad).unwrap();
    let real = root4.join(format!("Projects/Demo/.chats/real-{}.md", id8(ID)));
    std::fs::write(&real, fixture("basic.md")).unwrap();
    let found = find(&root4, ID).unwrap().expect("the real note is found");
    assert_eq!(found, real);
    assert_eq!(load(&root4, ID).unwrap().0.chat_id, ID);
}

#[test]
fn a_normal_nested_project_path_still_saves() {
    let (_d, root) = vault();
    std::fs::create_dir_all(root.join("Projects/Demo/Nested")).unwrap();
    let note = fixture("basic.md");
    let nested = note.replace(
        "writer-chat-project-path: Projects/Demo",
        "writer-chat-project-path: Projects/Demo/Nested",
    );
    let s = save(&root, ID, &nested, None).unwrap();
    assert!(s.path.starts_with("Projects/Demo/Nested/.chats/"));
    let path = find(&root, ID).unwrap().unwrap();
    assert!(path.starts_with(root.join("Projects/Demo/Nested/.chats")));
    assert_eq!(load(&root, ID).unwrap().0.chat_id, ID);
}

#[test]
fn claim_refuses_a_half_owned_note_and_leaves_its_bytes_unchanged() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let cases: Vec<Vec<(&str, Value)>> = vec![
        vec![(K_OWNER_EPOCH, json!(7))],
        vec![(K_OWNER, json!("dev-a"))],
        vec![(K_OWNER_AT, json!(900))],
    ];
    for props in cases {
        let (_d, root) = vault();
        legacy(&root);
        let path = find(&root, ID).unwrap().unwrap();
        let mut bad = load(&root, ID).unwrap().1;
        for (key, value) in &props {
            bad = patch::set_property(&bad, key, value, None).unwrap();
        }
        std::fs::write(&path, &bad).unwrap();
        let err = claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap_err();
        assert!(
            matches!(err, ChatStoreError::OwnershipChanged { .. }),
            "{props:?}: {err:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), bad, "{props:?}");
    }

    // a legacy both-absent note is still claimed at epoch 1
    let (_d, root) = vault();
    legacy(&root);
    let claimed = claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    assert_eq!(claimed.owner.as_deref(), Some("dev-a"));
    assert_eq!(claimed.owner_epoch, Some(1));

    // a same-device complete pair is a no-op with no write
    let writes = AtomicUsize::new(0);
    let count = |_: &Path| {
        writes.fetch_add(1, Ordering::SeqCst);
    };
    let again = claim_if_unowned(&root, ID, "dev-a", 2000, &count).unwrap();
    assert_eq!(again.owner_epoch, Some(1));
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}

#[test]
fn save_with_refuses_to_resurrect_a_deleted_note_for_an_owned_expectation() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let owned = load(&root, ID).unwrap().1;
    let path = find(&root, ID).unwrap().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(find(&root, ID).unwrap().is_none());

    let stale = ExpectedWriter::at(Some("dev-a".into()), Some(1));
    let incoming = owned.replace("Plan the Q4 review", "Resurrected");
    let writes = AtomicUsize::new(0);
    let count = |_: &Path| {
        writes.fetch_add(1, Ordering::SeqCst);
    };
    let err = save_with(&root, ID, &incoming, None, &stale, &count).unwrap_err();
    match err {
        ChatStoreError::NotFound(message) => {
            assert_eq!(message, chat_missing_message());
        }
        other => panic!("expected NotFound(missing note), got {other:?}"),
    }
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    assert!(find(&root, ID).unwrap().is_none());
    // a half expectation naming only an epoch is refused too (a missing note, never a handoff)
    let half = ExpectedWriter::at(None, Some(1));
    assert!(matches!(
        save_with(&root, ID, &incoming, None, &half, &Quiet),
        Err(ChatStoreError::NotFound(_))
    ));
    assert!(find(&root, ID).unwrap().is_none());

    // only an unowned expectation creates a note (and claim_if_unowned then claims it)
    save_with(&root, ID, &incoming, None, &ExpectedWriter::none(), &Quiet).unwrap();
    let s = claim_if_unowned(&root, ID, "dev-a", 2000, &Quiet).unwrap();
    assert_eq!(s.owner.as_deref(), Some("dev-a"));
    assert_eq!(s.owner_epoch, Some(1));
}

#[test]
fn an_untrusted_handoff_comment_is_bounded_on_parse() {
    let huge = "x".repeat(50_000);
    let reason = "r".repeat(500);
    let note = format!(
        "---\nwriter-chat-id: {ID}\n---\n\n<!-- writer:handoff {{\"from\":\"dev-a\",\"to\":\"dev-b\",\"epoch\":1,\"at\":5,\"source\":\"agent\",\"reason\":\"{reason}\",\"summary\":\"{huge}\"}} -->\n"
    );
    let parsed = parse_body(&note[crate::index::frontmatter::split(&note).body_start..]);
    let h = parsed.handoff.expect("parsed");
    assert!(h.summary.chars().count() <= crate::agent::branch::max_summary_chars());
    assert!(h.summary.ends_with('…'));
    assert_eq!(
        h.reason.as_deref().map(|r| r.chars().count()),
        Some(max_handoff_reason_chars())
    );
    assert!(h.reason.as_deref().unwrap().ends_with('…'));

    // a multi-byte cut lands on a character boundary and never panics
    let multibyte = "é".repeat(50_000);
    let note = format!(
        "---\nwriter-chat-id: {ID}\n---\n\n<!-- writer:handoff {{\"from\":\"dev-a\",\"to\":\"dev-b\",\"epoch\":1,\"at\":5,\"source\":\"agent\",\"summary\":\"{multibyte}\"}} -->\n"
    );
    let h = parse_body(&note[crate::index::frontmatter::split(&note).body_start..])
        .handoff
        .expect("parsed");
    assert!(h.summary.chars().count() <= crate::agent::branch::max_summary_chars());
    assert!(h.summary.ends_with('…'));
    assert!(h.summary.is_char_boundary(h.summary.len()));

    // a short valid comment is untouched
    let short = comment("dev-b", "Goal");
    let line = short.comment_line();
    let note = format!("---\nwriter-chat-id: {ID}\n---\n\n{line}\n");
    let h = parse_body(&note[crate::index::frontmatter::split(&note).body_start..])
        .handoff
        .expect("parsed");
    assert_eq!(h.summary, "Goal");
    assert_eq!(h.reason, None);
}

#[test]
fn handoff_refuses_to_bump_the_epoch_past_u32_max() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let path = find(&root, ID).unwrap().unwrap();
    let max_epoch = patch::set_property(
        &load(&root, ID).unwrap().1,
        K_OWNER_EPOCH,
        &json!(u32::MAX),
        None,
    )
    .unwrap();
    std::fs::write(&path, &max_epoch).unwrap();
    let expected = ExpectedWriter::at(Some("dev-a".into()), Some(u32::MAX));
    let err = handoff(
        &root,
        ID,
        &expected,
        "dev-b",
        comment("dev-b", "Goal"),
        5000,
        &Quiet,
    )
    .unwrap_err();
    assert!(matches!(err, ChatStoreError::Invalid(_)), "{err:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), max_epoch);
}

#[test]
fn handoff_helpers_only_touch_body_lines_never_frontmatter_scalars() {
    let (_d, root) = vault();
    legacy(&root);
    let base = fixture("basic.md");
    let close = base.find("\n---\n").unwrap() + 1;
    let block = "example: |\n  <!-- writer:handoff {\"from\":\"dev-a\",\"to\":\"dev-b\",\"epoch\":2,\"at\":5000,\"source\":\"agent\",\"summary\":\"Goal\"} -->\n  <!-- writer:handoff is an HTML comment -->\n";
    let mut note = String::new();
    note.push_str(&base[..close]);
    note.push_str(block);
    note.push_str(&base[close..]);
    let path = find(&root, ID).unwrap().unwrap();
    std::fs::write(&path, &note).unwrap();

    // the frontmatter block scalar is never scanned or rewritten by the body helpers
    assert_eq!(strip_handoff_comment(&note), note);
    let c = comment("dev-b", "Goal: carry on.");
    let with = with_handoff_comment(&note, &c);
    assert!(
        with.starts_with(&note[..close + block.len()]),
        "frontmatter byte-identical"
    );
    assert!(with.contains("  <!-- writer:handoff is an HTML comment -->\n"));
    assert!(
        with.ends_with(&format!("{}\n", c.comment_line())),
        "real comment appended at the end of the body"
    );
    let parsed = parse_note(&with).unwrap().1;
    assert_eq!(parsed.handoff, Some(c.sanitized()));
    assert!(
        parsed
            .turns
            .iter()
            .all(|t| !t.text.contains("writer:handoff")),
        "the frontmatter example is not a body comment"
    );
    // a real trailing handoff comment is still stripped, leaving the original bytes
    assert_eq!(strip_handoff_comment(&with), note);

    // update_session_fields writes nothing when the session fields already match
    let writes = std::sync::atomic::AtomicUsize::new(0);
    let count = |_: &Path| {
        writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    };
    update_session_fields(
        &root,
        ID,
        &ExpectedWriter::none(),
        None,
        "5328964b-5fe4-4e06-8843-5cf92bdc9e7c",
        Some("2.1.325"),
        true,
        &count,
    )
    .unwrap()
    .unwrap();
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), note);
}

#[test]
fn handoff_and_claim_refuse_empty_or_whitespace_device_ids() {
    let (_d, root) = vault();
    legacy(&root);
    let before = load(&root, ID).unwrap().1;
    for bad in ["", "   ", "\t"] {
        let err = claim_if_unowned(&root, ID, bad, 1000, &Quiet).unwrap_err();
        assert!(
            matches!(err, ChatStoreError::Invalid(_)),
            "claim {bad:?}: {err:?}"
        );
    }
    assert_eq!(load(&root, ID).unwrap().1, before, "nothing written");

    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let owned = load(&root, ID).unwrap().1;
    let expected = ExpectedWriter::at(Some("dev-a".into()), Some(1));
    for bad in ["", "   "] {
        let err = handoff(
            &root,
            ID,
            &expected,
            bad,
            comment("dev-b", "Goal"),
            5000,
            &Quiet,
        )
        .unwrap_err();
        assert!(
            matches!(err, ChatStoreError::Invalid(_)),
            "handoff {bad:?}: {err:?}"
        );
    }
    assert_eq!(load(&root, ID).unwrap().1, owned, "nothing written");
    let (_, epoch) = handoff(
        &root,
        ID,
        &expected,
        "dev-b",
        comment("dev-b", "Goal"),
        5000,
        &Quiet,
    )
    .unwrap();
    assert_eq!(epoch, 2);
    assert_eq!(
        owner_of(&load(&root, ID).unwrap().1),
        (Some("dev-b".into()), Some(2), Some(5000))
    );
}

#[cfg(unix)]
#[test]
fn chats_dir_refuses_absolute_project_paths_and_relative_symlinks() {
    use std::os::unix::fs::symlink;
    let (_d, root) = vault();
    let real_project = root.join("RealProject");
    std::fs::create_dir_all(real_project.join(".chats")).unwrap();
    symlink(&real_project, root.join("Projects/Linked")).unwrap();
    let abs_link = root.join("Projects/Linked");
    assert!(
        matches!(
            chats_dir(&root, Some(abs_link.to_str().unwrap())),
            Err(ChatStoreError::Invalid(_))
        ),
        "absolute project path is refused even when it stays in the vault"
    );
    // the vault-relative symlink is still refused by the no-links rule
    assert!(chats_dir(&root, Some("Projects/Linked")).is_err());
    // an absolute path to a real project folder is refused too: the format is vault-relative
    let abs_real = root.join("Projects/Demo");
    assert!(matches!(
        chats_dir(&root, Some(abs_real.to_str().unwrap())),
        Err(ChatStoreError::Invalid(_))
    ));
    // a normal vault-relative project still works
    assert_eq!(
        chats_dir(&root, Some("Projects/Demo")).unwrap(),
        root.join("Projects/Demo/.chats")
    );
}

#[test]
fn adopt_refuses_a_disk_note_with_only_owner_at_as_half_owned() {
    let (_d, root) = vault();
    legacy(&root);
    let path = find(&root, ID).unwrap().unwrap();
    let malformed = patch::set_property(
        &patch::set_property(&fixture("basic.md"), K_OWNER_AT, &json!(900), None).unwrap(),
        K_UPDATED,
        &json!(9999),
        None,
    )
    .unwrap();
    std::fs::write(&path, &malformed).unwrap();
    let adopt = patch::set_property(
        &patch::set_property(
            &patch::set_property(&fixture("basic.md"), K_OWNER, &json!("dev-b"), None).unwrap(),
            K_OWNER_EPOCH,
            &json!(2u32),
            None,
        )
        .unwrap(),
        K_UPDATED,
        &json!(5000),
        None,
    )
    .unwrap();
    let err = adopt_owned_handoff(&root, ID, "dev-b", &adopt, 2, &Quiet).unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "expected OwnershipChanged, got {err:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        malformed,
        "the malformed disk note is untouched"
    );
}

fn branched_child_note(id: &str, parent: &str, parent_stem: &str) -> String {
    let mut t = fixture("basic.md").replace(ID, id);
    let close = t.find("\n---\n").unwrap() + 1;
    let extra = format!(
        "branched-from: \"[[{parent_stem}]]\"\nwriter-chat-parent: {parent}\nwriter-chat-branch-message: m-user-1\nwriter-chat-branched-at: 1794907000001\n"
    );
    t.insert_str(close, &extra);
    t
}

fn branched_from_of(text: &str) -> Option<String> {
    let props = patch::read_properties(text).unwrap();
    prop_str(&props, PROP_BRANCHED_FROM)
}

fn file_stem_of(root: &Path, chat_id: &str) -> String {
    find(root, chat_id)
        .unwrap()
        .unwrap()
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string()
}

#[test]
fn a_rename_skips_a_branched_child_owned_by_another_device() {
    let (_d, root) = vault();
    save(&root, ID, &fixture("basic.md"), None).unwrap();
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let old_stem = file_stem_of(&root, ID);
    const CHILD_ID: &str = "bbbbbbbb-0000-4000-8000-0000000000c1";
    save(
        &root,
        CHILD_ID,
        &branched_child_note(CHILD_ID, ID, &old_stem),
        None,
    )
    .unwrap();
    claim_if_unowned(&root, CHILD_ID, "dev-b", 2000, &Quiet).unwrap();
    let child_before = load(&root, CHILD_ID).unwrap().1;

    let renamed = action_with(
        &root,
        ID,
        ChatAction::Rename,
        Some("A better parent name"),
        true,
        &ExpectedWriter::at(Some("dev-a".into()), Some(1)),
        Some("dev-a"),
        &Quiet,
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
        load(&root, CHILD_ID).unwrap().1,
        child_before,
        "another device's child is read-only: its bytes are untouched"
    );
}

#[test]
fn a_rename_relinks_unowned_and_own_children_but_skips_a_half_owned_child() {
    let (_d, root) = vault();
    save(&root, ID, &fixture("basic.md"), None).unwrap();
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let old_stem = file_stem_of(&root, ID);
    const OWN_ID: &str = "cccccccc-0000-4000-8000-0000000000c2";
    const UNOWNED_ID: &str = "dddddddd-0000-4000-8000-0000000000c3";
    const HALF_ID: &str = "eeeeeeee-0000-4000-8000-0000000000c4";
    save(
        &root,
        OWN_ID,
        &branched_child_note(OWN_ID, ID, &old_stem),
        None,
    )
    .unwrap();
    claim_if_unowned(&root, OWN_ID, "dev-a", 2000, &Quiet).unwrap();
    save(
        &root,
        UNOWNED_ID,
        &branched_child_note(UNOWNED_ID, ID, &old_stem),
        None,
    )
    .unwrap();
    save(
        &root,
        HALF_ID,
        &branched_child_note(HALF_ID, ID, &old_stem),
        None,
    )
    .unwrap();
    // a half-owned child (owner key without epoch) is malformed and read-only on every device
    let half_path = find(&root, HALF_ID).unwrap().unwrap();
    let half_text = std::fs::read_to_string(&half_path).unwrap();
    let half_owned = patch::set_property(&half_text, K_OWNER, &json!("dev-a"), None).unwrap();
    std::fs::write(&half_path, &half_owned).unwrap();

    let renamed = action_with(
        &root,
        ID,
        ChatAction::Rename,
        Some("Renamed with children"),
        true,
        &ExpectedWriter::at(Some("dev-a".into()), Some(1)),
        Some("dev-a"),
        &Quiet,
    )
    .unwrap()
    .unwrap();
    let new_stem = renamed
        .path
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".md");
    let link = format!("[[{new_stem}]]");
    assert_eq!(
        branched_from_of(&load(&root, OWN_ID).unwrap().1).as_deref(),
        Some(link.as_str()),
        "this device's own child is relinked"
    );
    assert_eq!(
        branched_from_of(&load(&root, UNOWNED_ID).unwrap().1).as_deref(),
        Some(link.as_str()),
        "an unowned child is relinked"
    );
    assert_eq!(
        std::fs::read_to_string(&half_path).unwrap(),
        half_owned,
        "a half-owned child is skipped"
    );
}

#[test]
fn handoff_sanitization_trims_the_shared_note_whitespace_including_feff() {
    // the shared note whitespace set: JS `String.prototype.trim` strips U+FEFF, Rust `str::trim`
    // does not; U+0085 is a control character on both sides and removed before trimming
    let mut c = comment("dev-b\u{FEFF}", "Goal: carry on.");
    c.from = "\u{FEFF}dev-a\u{FEFF}".into();
    c.from_name = Some("\u{FEFF}".into());
    let clean = c.clone().sanitized();
    assert_eq!(clean.from, "dev-a");
    assert_eq!(clean.to, "dev-b");
    assert_eq!(clean.from_name, None, "a FEFF-only display name is blank");
    // U+0085 still strips as a control character
    let mut nel = comment("dev\u{85}b", "Goal");
    nel.from = "dev\u{85}a".into();
    let nel_clean = nel.sanitized();
    assert_eq!(nel_clean.from, "deva");
    assert_eq!(nel_clean.to, "devb");
    // through a hand-edited note comment: both fields are trimmed exactly like the TS twin
    let line = "<!-- writer:handoff {\"from\":\"\\uFEFFdev-a\\uFEFF\",\"to\":\"dev-b\\uFEFF\",\"epoch\":2,\"at\":5,\"source\":\"agent\",\"fromName\":\"\\uFEFF\",\"summary\":\"Goal\"} -->";
    let note = format!("---\nwriter-chat-id: {ID}\n---\n\n{line}\n");
    let body = parse_body(&note[crate::index::frontmatter::split(&note).body_start..]);
    let parsed = body.handoff.expect("handoff comment");
    assert_eq!(parsed.from, "dev-a");
    assert_eq!(parsed.to, "dev-b");
    assert_eq!(parsed.from_name, None);
}

#[test]
fn handoff_sanitized_bounds_ids_and_strips_control_characters() {
    let mut c = comment("dev-b", "Goal: carry on.");
    c.from = format!("{}\nInjected\r\nline", "a".repeat(30_000));
    c.from_name = Some("Studio\nMac".into());
    c.to = format!("{}\t{}", "t".repeat(500), "x".repeat(20));
    let clean = c.clone().sanitized();
    assert!(clean.from.chars().count() <= max_handoff_device_id_chars());
    assert!(!clean.from.chars().any(char::is_control));
    assert!(clean.from.ends_with('…'));
    assert_eq!(
        clean.from_name, None,
        "a display name with a newline is omitted"
    );
    assert!(clean.to.chars().count() <= max_handoff_device_id_chars());
    assert!(!clean.to.chars().any(char::is_control));
    // a normal comment is unchanged
    let ok = comment("dev-b", "Goal: carry on.");
    assert_eq!(ok.clone().sanitized(), ok);
    // through the comment line it parses back bounded and on one line
    let line = c.comment_line();
    assert_eq!(line.matches('\n').count(), 0);
    let note = format!("---\nwriter-chat-id: {ID}\n---\n\n{line}\n");
    let body = parse_body(&note[crate::index::frontmatter::split(&note).body_start..]);
    let parsed = body.handoff.expect("handoff comment");
    assert_eq!(parsed, clean);
}

#[test]
fn an_indented_handoff_marker_is_message_text_not_a_comment() {
    let indented = "  <!-- writer:handoff {\"from\":\"dev-a\",\"to\":\"dev-b\",\"epoch\":2,\"at\":5,\"source\":\"agent\",\"summary\":\"Goal\"} -->";
    let note = format!(
        "---\nwriter-chat-id: {ID}\n---\n\n## user · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"m1\",\"at\":1}} -->\n\nDiscussing:\n{indented}\n\nDone.\n"
    );
    let body = parse_body(&note[crate::index::frontmatter::split(&note).body_start..]);
    assert!(
        body.handoff.is_none(),
        "an indented marker is not a comment"
    );
    assert_eq!(
        body.turns[0].text,
        format!("Discussing:\n{indented}\n\nDone.")
    );
    // the body helpers leave the indented line alone
    assert_eq!(strip_handoff_comment(&note), note);
    // a column-0 marker is still a comment and is stripped
    let column0 = "<!-- writer:handoff {\"from\":\"dev-a\",\"to\":\"dev-b\",\"epoch\":2,\"at\":5,\"source\":\"agent\",\"summary\":\"Goal\"} -->\n";
    assert!(parse_body(column0).handoff.is_some());
    assert!(!strip_handoff_comment(column0).contains("writer:handoff"));
    // escape_text protects only column-0 structural lines; unescape restores each line
    let text = format!("{indented}\n<!-- writer:handoff x");
    let escaped = escape_text(&text);
    assert!(escaped.starts_with("  <!-- writer:handoff"));
    assert!(escaped.contains(&format!("{ESCAPE}<!-- writer:handoff x")));
    let back: Vec<String> = escaped
        .split('\n')
        .map(|l| unescape_line(l).to_string())
        .collect();
    assert_eq!(back.join("\n"), text);
}

/// The app's indexed chat rename: `commands::fs::relocate_in_filtered` with the acting device's
/// ownership-aware link policy (`LinkEdits::All(device)`).
struct FilteredRelocating<'a> {
    root: &'a Path,
    index: &'a crate::index::Index,
}

impl Writes for FilteredRelocating<'_> {
    fn wrote(&self, _: &Path) {}
    fn rename(
        &self,
        _: &Path,
        from: &Path,
        to: &Path,
        device: Option<&str>,
    ) -> std::io::Result<bool> {
        crate::commands::fs::relocate_in_filtered(
            self.root,
            Some(self.index),
            from.to_str().unwrap(),
            to.to_str().unwrap(),
            crate::relocate::LinkEdits::All(device),
        )
        .map(|r| r.links_updated)
        .map_err(std::io::Error::other)
    }
}

#[test]
fn an_indexed_chat_rename_leaves_another_devices_child_untouched_and_relinks_own() {
    let (_d, root) = vault();
    save(&root, ID, &fixture("basic.md"), None).unwrap();
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let old_stem = file_stem_of(&root, ID);
    const FOREIGN_ID: &str = "a1a1a1a1-0000-4000-8000-0000000000f1";
    const OWN_ID: &str = "b2b2b2b2-0000-4000-8000-0000000000f2";
    save(
        &root,
        FOREIGN_ID,
        &branched_child_note(FOREIGN_ID, ID, &old_stem),
        None,
    )
    .unwrap();
    claim_if_unowned(&root, FOREIGN_ID, "dev-b", 2000, &Quiet).unwrap();
    save(
        &root,
        OWN_ID,
        &branched_child_note(OWN_ID, ID, &old_stem),
        None,
    )
    .unwrap();
    claim_if_unowned(&root, OWN_ID, "dev-a", 2000, &Quiet).unwrap();
    let foreign_before = load(&root, FOREIGN_ID).unwrap().1;
    let ref_path = root.join("Projects/Demo/Ref.md");
    std::fs::write(&ref_path, format!("See [[{old_stem}]].\n")).unwrap();
    let data = tempfile::TempDir::new().unwrap();
    let index = crate::index::Index::open_for_cli(&root, Some(data.path())).unwrap();
    let writes = FilteredRelocating {
        root: &root,
        index: &index,
    };
    let renamed = action_with(
        &root,
        ID,
        ChatAction::Rename,
        Some("Renamed with a foreign child"),
        true,
        &ExpectedWriter::at(Some("dev-a".into()), Some(1)),
        Some("dev-a"),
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
        load(&root, FOREIGN_ID).unwrap().1,
        foreign_before,
        "another device's chat child is never rewritten by the chat rename"
    );
    let new_link = format!("[[{new_stem}]]");
    assert_eq!(
        branched_from_of(&load(&root, OWN_ID).unwrap().1).as_deref(),
        Some(new_link.as_str()),
        "this device's own child is relinked by the store"
    );
    assert_eq!(
        std::fs::read_to_string(&ref_path).unwrap(),
        format!("See [[{new_stem}]].\n"),
        "a non-chat note linking the chat is still rewritten"
    );
}

#[test]
fn renaming_a_legacy_parent_relinks_a_child_owned_by_the_acting_device() {
    let (_d, root) = vault();
    save(&root, ID, &fixture("basic.md"), None).unwrap();
    let old_stem = file_stem_of(&root, ID);
    const CHILD_ID: &str = "c3c3c3c3-0000-4000-8000-0000000000f3";
    save(
        &root,
        CHILD_ID,
        &branched_child_note(CHILD_ID, ID, &old_stem),
        None,
    )
    .unwrap();
    claim_if_unowned(&root, CHILD_ID, "dev-a", 2000, &Quiet).unwrap();
    let renamed = action_with(
        &root,
        ID,
        ChatAction::Rename,
        Some("Legacy parent renamed"),
        true,
        &ExpectedWriter::none(),
        Some("dev-a"),
        &Quiet,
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
    let new_link = format!("[[{new_stem}]]");
    assert_eq!(
        branched_from_of(&load(&root, CHILD_ID).unwrap().1).as_deref(),
        Some(new_link.as_str()),
        "the acting device's own child is relinked even though the parent is legacy"
    );
}

#[test]
fn renaming_a_legacy_parent_without_a_device_identity_skips_an_owned_child() {
    let (_d, root) = vault();
    save(&root, ID, &fixture("basic.md"), None).unwrap();
    let old_stem = file_stem_of(&root, ID);
    const CHILD_ID: &str = "d4d4d4d4-0000-4000-8000-0000000000f4";
    save(
        &root,
        CHILD_ID,
        &branched_child_note(CHILD_ID, ID, &old_stem),
        None,
    )
    .unwrap();
    claim_if_unowned(&root, CHILD_ID, "dev-a", 2000, &Quiet).unwrap();
    let child_before = load(&root, CHILD_ID).unwrap().1;
    let renamed = action_with(
        &root,
        ID,
        ChatAction::Rename,
        Some("Legacy parent renamed by nobody"),
        true,
        &ExpectedWriter::none(),
        None,
        &Quiet,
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
        load(&root, CHILD_ID).unwrap().1,
        child_before,
        "no device identity: an owned child is skipped"
    );
}

#[test]
fn handoff_refuses_an_unclean_target_device_id_without_writing() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let expected = ExpectedWriter::from_meta(&meta);
    let before = load(&root, ID).unwrap().1;
    let huge_newline = format!("{}\nX", "d".repeat(500));
    for bad in [
        huge_newline,
        "dev b".to_string() + "c".repeat(120).as_str(),
        "   ".to_string(),
        String::new(),
        " dev-b".to_string(),
    ] {
        let err = handoff(
            &root,
            ID,
            &expected,
            &bad,
            comment("dev-b", "summary"),
            5000,
            &Quiet,
        )
        .unwrap_err();
        assert!(
            matches!(err, ChatStoreError::Invalid(_)),
            "{bad:?}: {err:?}"
        );
        assert_eq!(
            load(&root, ID).unwrap().1,
            before,
            "nothing written for {bad:?}"
        );
    }
    // a normal id: the owner key, the comment's `to` and the note agree
    let (final_md, _) = handoff(
        &root,
        ID,
        &expected,
        "dev-b",
        comment("dev-b", "summary"),
        5000,
        &Quiet,
    )
    .unwrap();
    let (m, body) = parse_note(&final_md).unwrap();
    assert_eq!(m.owner.as_deref(), Some("dev-b"));
    assert_eq!(body.handoff.unwrap().to, "dev-b");
    let props = patch::read_properties(&final_md).unwrap();
    assert_eq!(prop_str(&props, K_OWNER).as_deref(), Some("dev-b"));
}

#[test]
fn owner_allows_treats_an_empty_or_whitespace_device_id_as_no_identity() {
    let meta = meta_from_text(&fixture("basic.md")).unwrap().unwrap();
    assert!(meta.owner.is_none());
    assert!(owner_allows(&meta, Some("")).is_err());
    assert!(owner_allows(&meta, Some("   ")).is_err());
    assert!(owner_allows(&meta, None).is_ok());
}

#[test]
fn adopt_owned_handoff_advances_a_lower_epoch_fence() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let pre_handoff = load(&root, ID).unwrap().1;
    let meta = meta_from_text(&pre_handoff).unwrap().unwrap();
    let (final_md, epoch) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        comment("dev-b", "Goal: carry on."),
        5000,
        &Quiet,
    )
    .unwrap();
    assert_eq!(epoch, 2);
    let path = find(&root, ID).unwrap().unwrap();

    // the target's local disk still holds the outgoing owner/epoch (the ordinary live handoff)
    std::fs::write(&path, &pre_handoff).unwrap();
    let writes = std::sync::atomic::AtomicUsize::new(0);
    let count = |_: &Path| {
        writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    };
    let adopted = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &count).unwrap();
    assert_eq!(adopted.owner.as_deref(), Some("dev-b"));
    assert_eq!(adopted.owner_epoch, Some(2));
    assert_eq!(load(&root, ID).unwrap().1, final_md, "byte exact");
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 1);

    // a lower-epoch disk stamped NEWER than the handoff still loses to the epoch fence
    let newer_old_epoch = patch::set_property(&pre_handoff, K_UPDATED, &json!(9000), None).unwrap();
    std::fs::write(&path, &newer_old_epoch).unwrap();
    let adopted = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &Quiet).unwrap();
    assert_eq!(adopted.owner.as_deref(), Some("dev-b"));
    assert_eq!(load(&root, ID).unwrap().1, final_md);

    // a legacy/unowned disk is epoch 0 and is overwritten by the handoff
    std::fs::write(&path, fixture("basic.md")).unwrap();
    let adopted = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &Quiet).unwrap();
    assert_eq!(adopted.owner.as_deref(), Some("dev-b"));
    assert_eq!(adopted.owner_epoch, Some(2));
    assert_eq!(
        owner_of(&load(&root, ID).unwrap().1),
        (Some("dev-b".into()), Some(2), Some(5000))
    );
}

#[test]
fn adopt_owned_handoff_same_epoch_requires_the_same_owner_and_no_rewind() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let meta = meta_from_text(&load(&root, ID).unwrap().1)
        .unwrap()
        .unwrap();
    let (final_md, epoch) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        comment("dev-b", "Goal: carry on."),
        5000,
        &Quiet,
    )
    .unwrap();
    let path = find(&root, ID).unwrap().unwrap();

    // identical bytes at the same owner/epoch: idempotent no-op
    let writes = std::sync::atomic::AtomicUsize::new(0);
    let count = |_: &Path| {
        writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    };
    let again = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &count).unwrap();
    assert_eq!(again.owner.as_deref(), Some("dev-b"));
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(load(&root, ID).unwrap().1, final_md);

    // same owner/epoch, different bytes with an equal/newer stamp: refuse the rewind
    let local = patch::set_property(
        &final_md.replace("Plan the Q4 review", "Local title"),
        K_UPDATED,
        &json!(5000),
        None,
    )
    .unwrap();
    std::fs::write(&path, &local).unwrap();
    let err = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &Quiet).unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "{err:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), local);

    // same owner/epoch, different bytes with a LOWER stamp (a clock behind): still refused
    let local_behind = patch::set_property(
        &final_md.replace("Plan the Q4 review", "Local behind"),
        K_UPDATED,
        &json!(4000),
        None,
    )
    .unwrap();
    std::fs::write(&path, &local_behind).unwrap();
    let err = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &Quiet).unwrap_err();
    assert!(
        matches!(err, ChatStoreError::OwnershipChanged { .. }),
        "{err:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), local_behind);

    // same epoch but a different owner: the fence is not ours
    let foreign_same_epoch =
        patch::set_property(&final_md, K_OWNER, &json!("dev-c"), None).unwrap();
    std::fs::write(&path, &foreign_same_epoch).unwrap();
    let err = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &Quiet).unwrap_err();
    match err {
        ChatStoreError::OwnershipChanged { owner, epoch } => {
            assert_eq!(owner.as_deref(), Some("dev-c"));
            assert_eq!(epoch, Some(2));
        }
        other => panic!("expected OwnershipChanged, got {other:?}"),
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), foreign_same_epoch);
}

#[test]
fn a_foreign_device_cannot_action_an_owned_note_even_with_a_matching_expectation() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let before = load(&root, ID).unwrap().1;
    let expected = ExpectedWriter::at(Some("dev-a".into()), Some(1));

    for (action, title) in [
        (ChatAction::Rename, Some("Hijacked")),
        (ChatAction::Pin, None),
        (ChatAction::Archive, None),
        (ChatAction::Delete, None),
    ] {
        let err = action_with(
            &root,
            ID,
            action,
            title,
            true,
            &expected,
            Some("dev-b"),
            &Quiet,
        )
        .unwrap_err();
        assert!(
            matches!(err, ChatStoreError::OwnershipChanged { .. }),
            "{action:?}: {err:?}"
        );
        assert_eq!(
            load(&root, ID).unwrap().1,
            before,
            "{action:?} by dev-b wrote nothing"
        );
    }

    // the owner itself may act with the same expectation
    let renamed = action_with(
        &root,
        ID,
        ChatAction::Rename,
        Some("Own rename"),
        true,
        &expected,
        Some("dev-a"),
        &Quiet,
    )
    .unwrap()
    .unwrap();
    assert_eq!(renamed.title, "Own rename");

    // a device-less caller keeps the expectation-only behaviour
    let pinned = action_with(
        &root,
        ID,
        ChatAction::Pin,
        None,
        true,
        &expected,
        None,
        &Quiet,
    )
    .unwrap()
    .unwrap();
    assert!(pinned.pinned);

    // a legacy/unowned note stays writable for any device id
    let (_d2, root2) = vault();
    save(&root2, ID, &fixture("basic.md"), None).unwrap();
    let legacy_before = load(&root2, ID).unwrap().1;
    assert!(meta_from_text(&legacy_before)
        .unwrap()
        .unwrap()
        .owner
        .is_none());
    let renamed = action_with(
        &root2,
        ID,
        ChatAction::Rename,
        Some("Legacy rename"),
        true,
        &ExpectedWriter::none(),
        Some("dev-a"),
        &Quiet,
    )
    .unwrap()
    .unwrap();
    assert_eq!(renamed.title, "Legacy rename");
}

#[test]
fn protected_folders_are_refused_for_chat_paths() {
    let (_d, root) = vault();
    std::fs::create_dir_all(root.join(".obsidian/sub")).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join(".obsidian/.chats")).unwrap();
    std::fs::create_dir_all(root.join(".git/.chats")).unwrap();

    for project in [".obsidian", ".obsidian/sub", ".git"] {
        let err = chats_dir(&root, Some(project)).unwrap_err();
        assert!(
            matches!(err, ChatStoreError::Invalid(_)),
            "{project}: {err:?}"
        );
    }
    assert!(matches!(
        chats_dir(&root, Some(".obsidian")),
        Err(ChatStoreError::Invalid(ref m)) if m.contains("protected")
    ));
    // a normal project folder still works
    assert_eq!(
        chats_dir(&root, Some("Projects/Demo")).unwrap(),
        root.join("Projects/Demo/.chats")
    );

    // a new chat whose copied note carries writer-chat-project-path: .obsidian is refused and
    // creates nothing under .obsidian
    let note = patch::set_property(
        &fixture("basic.md"),
        K_PROJECT_PATH,
        &json!(".obsidian"),
        None,
    )
    .unwrap();
    let err = save_with(&root, ID, &note, None, &ExpectedWriter::none(), &Quiet).unwrap_err();
    assert!(
        matches!(err, ChatStoreError::Invalid(ref m) if m.contains("protected")),
        "{err:?}"
    );
    assert!(
        std::fs::read_dir(root.join(".obsidian/.chats"))
            .unwrap()
            .next()
            .is_none(),
        "no chat note was created inside .obsidian"
    );

    // summary_of_path refuses a path inside a protected folder too
    let err = summary_of_path(&root, ".obsidian/.chats/x.md").unwrap_err();
    assert!(
        matches!(err, ChatStoreError::Invalid(ref m) if m.contains("protected")),
        "{err:?}"
    );

    // the all-chat-dirs walk never enters .obsidian or .git
    let dirs = all_chat_dirs(&root);
    assert!(
        dirs.iter()
            .all(|d| !d.starts_with(root.join(".obsidian")) && !d.starts_with(root.join(".git"))),
        "{dirs:?}"
    );
}

#[test]
fn ownership_writers_and_checks_require_a_real_device_id_shape() {
    let (_d, root) = vault();
    legacy(&root);
    let oversized = "d".repeat(max_handoff_device_id_chars() + 1);
    let bad_ids = ["dev b", " dev-b ", "dev/b", "dev\tb", oversized.as_str()];
    let legacy_text = load(&root, ID).unwrap().1;
    for bad in bad_ids {
        let err = claim_if_unowned(&root, ID, bad, 1000, &Quiet).unwrap_err();
        assert!(
            matches!(err, ChatStoreError::Invalid(_)),
            "claim {bad:?}: {err:?}"
        );
        assert_eq!(
            load(&root, ID).unwrap().1,
            legacy_text,
            "claim {bad:?} wrote nothing"
        );
    }
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let owned = load(&root, ID).unwrap().1;
    let meta = meta_from_text(&owned).unwrap().unwrap();
    let expected = ExpectedWriter::from_meta(&meta);
    for bad in bad_ids {
        let err = handoff(
            &root,
            ID,
            &expected,
            bad,
            comment("dev-b", "Goal"),
            5000,
            &Quiet,
        )
        .unwrap_err();
        assert!(
            matches!(err, ChatStoreError::Invalid(_)),
            "handoff {bad:?}: {err:?}"
        );
        assert_eq!(
            load(&root, ID).unwrap().1,
            owned,
            "handoff {bad:?} wrote nothing"
        );
        let err = adopt_owned_handoff(&root, ID, bad, &owned, 1, &Quiet).unwrap_err();
        assert!(
            matches!(err, ChatStoreError::Invalid(_)),
            "adopt {bad:?}: {err:?}"
        );
        assert!(
            owner_allows(&meta, Some(bad)).is_err(),
            "owner_allows {bad:?}"
        );
    }
    assert!(owner_allows(&meta, Some("dev-a")).is_ok());
    assert!(owner_allows(&meta, Some("dev-b")).is_err(), "foreign owner");
    assert!(owner_allows(&meta, None).is_err());
    // the valid device ids keep working through the whole handoff/adopt cycle
    let (final_md, epoch) = handoff(
        &root,
        ID,
        &expected,
        "dev-b",
        comment("dev-b", "Goal"),
        5000,
        &Quiet,
    )
    .unwrap();
    assert_eq!(epoch, 2);
    assert_eq!(
        meta_from_text(&final_md).unwrap().unwrap().owner.as_deref(),
        Some("dev-b")
    );
    let adopted = adopt_owned_handoff(&root, ID, "dev-b", &final_md, epoch, &Quiet).unwrap();
    assert_eq!(adopted.owner.as_deref(), Some("dev-b"));
    assert_eq!(max_handoff_device_id_chars(), 120);
    assert!(valid_owner_id("dev-a") && valid_owner_id("dev-b"));
}

#[test]
fn handoff_refuses_a_malformed_expected_owner_without_writing() {
    let (_d, root) = vault();
    legacy(&root);
    claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    // hand-edit the note into a malformed owner that every other writer refuses
    let disk = load(&root, ID).unwrap().1;
    let malformed = patch::set_property(&disk, K_OWNER, &json!("dev a"), None).unwrap();
    let path = find(&root, ID).unwrap().unwrap();
    std::fs::write(&path, &malformed).unwrap();
    let huge = format!("dev-{}", "a".repeat(200));
    for bad in ["dev a", "", "dev/b", huge.as_str()] {
        let expected = ExpectedWriter::at(Some(bad.to_string()), Some(1));
        let err = handoff(
            &root,
            ID,
            &expected,
            "dev-b",
            comment("dev-b", "Goal"),
            5000,
            &Quiet,
        )
        .unwrap_err();
        assert!(
            matches!(err, ChatStoreError::Invalid(_)),
            "{bad:?}: {err:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            malformed,
            "nothing written for {bad:?}"
        );
    }
    // restore a valid owner and confirm the stored comment carries the validated ids
    std::fs::write(&path, &disk).unwrap();
    let meta = meta_from_text(&disk).unwrap().unwrap();
    let (final_md, _) = handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        HandoffComment {
            from: "wrong-from".into(),
            to: "wrong-to".into(),
            ..comment("dev-b", "Goal")
        },
        5000,
        &Quiet,
    )
    .unwrap();
    let (_, body) = parse_note(&final_md).unwrap();
    let c = body.handoff.expect("handoff comment");
    assert_eq!(c.from, "dev-a");
    assert_eq!(c.to, "dev-b");
}

#[test]
fn viewing_an_unowned_note_writes_nothing_and_claiming_keeps_updated_at() {
    let (_d, root) = vault();
    legacy(&root);
    let before = load(&root, ID).unwrap().1;
    let meta_before = meta_from_text(&before).unwrap().unwrap();
    // a read never writes and never advances updated_at
    let _ = load(&root, ID).unwrap();
    assert_eq!(load(&root, ID).unwrap().1, before);
    // the claim on the first save is a mechanical write: owner keys only, updated_at unchanged
    let st = claim_if_unowned(&root, ID, "dev-a", 1234567890, &Quiet).unwrap();
    assert_eq!(st.owner.as_deref(), Some("dev-a"));
    let after = load(&root, ID).unwrap().1;
    let meta_after = meta_from_text(&after).unwrap().unwrap();
    assert_eq!(
        meta_after.updated_at, meta_before.updated_at,
        "a claim never advances updated_at"
    );
}

#[test]
fn a_save_with_the_owner_an_action_answered_is_accepted() {
    let (_d, root) = vault();
    legacy(&root);
    let app = TempDir::new().unwrap();
    let old = crate::device::identity_on(app.path(), "host-a").unwrap().id;
    claim_if_unowned(&root, ID, &old, 1000, &Quiet).unwrap();
    // the host name changed: the action reclaims the chat for the device's new id
    let new = crate::device::identity_on(app.path(), "host-b").unwrap().id;
    let pinned = action_with(
        &root,
        ID,
        ChatAction::Pin,
        None,
        true,
        &ExpectedWriter::at(Some(old), Some(1)),
        Some(&new),
        &Quiet,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        (pinned.owner.as_deref(), pinned.owner_epoch),
        (Some(new.as_str()), Some(2))
    );
    let text = load(&root, ID).unwrap().1;
    let saved = save_with(
        &root,
        ID,
        &text,
        None,
        &ExpectedWriter::at(pinned.owner, pinned.owner_epoch),
        &Quiet,
    )
    .unwrap();
    assert_eq!(saved.owner, Some(new));
}
