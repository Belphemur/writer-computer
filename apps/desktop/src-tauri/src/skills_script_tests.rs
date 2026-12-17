use super::*;
use crate::skills_store::{plan_update, Place};
use std::collections::BTreeMap;
use std::fs;

/// [`super::resolve`] of a skill that holds nothing it did not stage.
fn resolve(
    u: Update,
    before: &[(String, Vec<u8>)],
    after: &RootChanges,
    carried: usize,
) -> Result<Resolved, String> {
    super::resolve(u, before, after, carried, &|_| false)
}

fn update() -> Update {
    Update {
        place: Place::Vault,
        name: "tool".into(),
        description: None,
        body: None,
        files: BTreeMap::new(),
        secrets: None,
        paths: None,
        network: None,
        timeout: None,
        skill_md: None,
        carried: None,
        based_on: Default::default(),
    }
}

const SKILL: &str =
    "---\nname: tool\ndescription: d\nmetadata:\n  writer-created-by: agent\n---\nBody\n";

fn before() -> Vec<(String, Vec<u8>)> {
    vec![
        ("SKILL.md".into(), SKILL.as_bytes().to_vec()),
        ("scripts/run.py".into(), b"print(1)\n".to_vec()),
    ]
}

fn after(changed: &[(&str, &[u8])], deleted: &[&str]) -> RootChanges {
    RootChanges {
        changed: changed
            .iter()
            .map(|(p, b)| (p.to_string(), b.to_vec()))
            .collect(),
        deleted: deleted.iter().map(|d| d.to_string()).collect(),
        refused: Vec::new(),
        over: None,
    }
}

#[test]
fn changes_become_whole_texts_and_a_rewrite_of_the_same_bytes_is_no_change() {
    let r = resolve(
        update(),
        &before(),
        &after(
            &[
                ("SKILL.md", b"---\nname: tool\ndescription: d\nmetadata:\n  writer-created-by: agent\n---\nNew\n"),
                ("scripts/run.py", b"print(1)\n"),
                ("references/n.md", b"N\n"),
            ],
            &[],
        ),
        10,
    )
    .unwrap();
    assert!(r.update.skill_md.as_deref().unwrap().ends_with("New\n"));
    assert_eq!(
        r.update.files.keys().collect::<Vec<_>>(),
        ["references/n.md"]
    );
    assert_eq!(r.update.carried, Some(10));
    assert!(r.left.is_empty());
}

#[test]
fn a_deletion_is_left_in_place_and_named_and_alone_is_no_change() {
    let r = resolve(
        update(),
        &before(),
        &after(&[("scripts/new.py", b"x\n")], &["scripts/run.py"]),
        1,
    )
    .unwrap();
    assert_eq!(r.left, ["scripts/run.py"]);
    assert!(left_note(&r.left).contains("Left in place"));
    let e = resolve(update(), &before(), &after(&[], &["scripts/run.py"]), 1).unwrap_err();
    assert!(
        e.contains("changed no file") && e.contains("Left in place"),
        "{e}"
    );
    let e = resolve(update(), &before(), &after(&[], &[]), 1).unwrap_err();
    assert!(e.contains("changed no file"), "{e}");
}

#[test]
fn binary_output_and_what_the_read_back_refused_refuse_the_whole_change() {
    let e = resolve(
        update(),
        &before(),
        &after(&[("assets/x.bin", &[0xff, 0xfe])], &[]),
        1,
    )
    .unwrap_err();
    assert!(e.contains("not text"), "{e}");
    let mut a = after(&[("references/n.md", b"N")], &[]);
    a.refused.push(("references/l.md".into(), "a link".into()));
    let e = resolve(update(), &before(), &a, 1).unwrap_err();
    assert!(e.contains("references/l.md is a link"), "{e}");
}

/// The plan refuses a script's SKILL.md that changed a key the parameters own, naming the one to
/// use; another key goes through the validator like any update.
#[test]
fn a_guarded_key_changed_by_a_script_is_refused_by_the_plan() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let dir = root.join(".agents/skills/tool");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), SKILL).unwrap();
    let with = |text: &str| Update {
        skill_md: Some(text.into()),
        ..update()
    };
    for (text, names) in [
        (SKILL.replace("name: tool", "name: other"), "name"),
        (
            SKILL.replace("metadata:\n", "metadata:\n  writer-secrets: JIRA_TOKEN\n"),
            "secrets parameter",
        ),
        (
            SKILL.replace("metadata:\n", "metadata:\n  writer-network: online\n"),
            "network parameter",
        ),
        (
            SKILL.replace("metadata:\n", "metadata:\n  writer-files: \"~/.aws\"\n"),
            "paths parameter",
        ),
        (
            SKILL.replace("  writer-created-by: agent\n", ""),
            "Writer sets it",
        ),
    ] {
        let e = plan_update(&root, &with(&text)).unwrap_err().to_string();
        assert!(e.contains(names), "{names}: {e}");
    }
    let plan = plan_update(
        &root,
        &with(&SKILL.replace("description: d", "description: better")),
    )
    .unwrap();
    assert!(plan.skill_md.contains("description: better"));
    // and the parameters still apply over the script's text
    let u = Update {
        description: Some("from the parameter".into()),
        ..with(&SKILL.replace("Body", "Script body"))
    };
    let plan = plan_update(&root, &u).unwrap();
    assert!(plan.skill_md.contains("from the parameter") && plan.skill_md.contains("Script body"));
}

/// A script's output is held to a whole write's limits by the one plan: a file over 256 KiB, a
/// total over 1 MiB, an oversized SKILL.md. The small code that made it does not lift them.
#[test]
fn an_oversized_script_result_is_refused_by_the_plan() {
    use crate::skills_store::{MAX_FILE_BYTES, MAX_TOTAL_BYTES};
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let dir = root.join(".agents/skills/tool");
    fs::create_dir_all(dir.join("scripts")).unwrap();
    fs::write(dir.join("SKILL.md"), SKILL).unwrap();
    // the disk holds what the script was given (`before`)
    fs::write(dir.join("scripts/run.py"), "print(1)\n").unwrap();
    let plan_of = |changed: Vec<(String, Vec<u8>)>| {
        let after = RootChanges {
            changed,
            deleted: Vec::new(),
            refused: Vec::new(),
            over: None,
        };
        let r = resolve(update(), &before(), &after, 12).unwrap();
        plan_update(&root, &r.update)
            .map(|_| ())
            .unwrap_err()
            .to_string()
    };
    let big = plan_of(vec![(
        "references/big.md".into(),
        vec![b'x'; MAX_FILE_BYTES + 1],
    )]);
    assert!(big.contains("references/big.md"), "{big}");
    let each = MAX_FILE_BYTES - 1;
    let many: Vec<_> = (0..=MAX_TOTAL_BYTES / each)
        .map(|i| (format!("references/p{i}.md"), vec![b'y'; each]))
        .collect();
    let total = plan_of(many);
    assert!(total.contains("together"), "{total}");
    let long_md = format!(
        "{SKILL}{}",
        "z".repeat(crate::skills_spec::MAX_SKILL_FILE_BYTES)
    );
    let md = plan_of(vec![("SKILL.md".into(), long_md.into_bytes())]);
    assert!(md.contains("SKILL.md is over"), "{md}");
}

/// A decoy is no way round the guard: a top-level key spelled `metadata.writer-secrets` (or
/// `-files`, `-network`) holding the old value, next to a changed nested value. The guard reads
/// the validator's parse, the one every consumer reads, and the plan's secrets are the result's.
#[test]
fn a_decoy_top_level_key_does_not_hide_a_changed_guarded_value() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let dir = root.join(".agents/skills/tool");
    fs::create_dir_all(&dir).unwrap();
    let old = "---\nname: tool\ndescription: d\nmetadata:\n  writer-created-by: agent\n  writer-secrets: OLD_TOKEN\n  writer-files: \"~/old\"\n  writer-network: online\n---\nBody\n";
    fs::write(dir.join("SKILL.md"), old).unwrap();
    for (key, was, now, names) in [
        (
            "writer-secrets",
            "OLD_TOKEN",
            "NEW_TOKEN",
            "secrets parameter",
        ),
        ("writer-files", "\"~/old\"", "\"~/.aws\"", "paths parameter"),
        ("writer-network", "online", "\"\"", "network parameter"),
    ] {
        let text = old
            .replace(&format!("  {key}: {was}\n"), &format!("  {key}: {now}\n"))
            .replace(
                "---\nBody",
                &format!("\"metadata.{key}\": {was}\n---\nBody"),
            );
        assert_ne!(text, old);
        let u = Update {
            skill_md: Some(text.clone()),
            ..update()
        };
        let e = plan_update(&root, &u)
            .map(|p| p.secrets)
            .unwrap_err()
            .to_string();
        assert!(e.contains(names), "{key}: {e}\n{text}");
    }
}

/// A script's result is of the copy it was given: SKILL.md changed on disk since refuses the
/// plan even when the script changed only another file.
#[test]
fn a_skill_changed_while_the_script_ran_refuses_the_plan() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let dir = root.join(".agents/skills/tool");
    fs::create_dir_all(dir.join("scripts")).unwrap();
    fs::write(dir.join("SKILL.md"), SKILL).unwrap();
    fs::write(dir.join("scripts/run.py"), "print(1)\n").unwrap();
    let r = resolve(
        update(),
        &before(),
        &after(&[("scripts/run.py", b"print(2)\n")], &[]),
        5,
    )
    .unwrap();
    assert!(plan_update(&root, &r.update).is_ok());
    let theirs = SKILL.replace("Body", "The user's body");
    fs::write(dir.join("SKILL.md"), &theirs).unwrap();
    let e = plan_update(&root, &r.update).unwrap_err().to_string();
    assert!(e.contains("SKILL.md changed while"), "{e}");
    assert_eq!(fs::read_to_string(dir.join("SKILL.md")).unwrap(), theirs);
}

/// A file the skill holds that was never staged (here code outside `scripts/`), written by the
/// script, is refused by its real cause, never as a change made meanwhile (which a retry repeats).
#[test]
fn a_file_the_copy_was_not_given_is_refused_by_name() {
    let e = super::resolve(
        update(),
        &before(),
        &after(&[("references/x.py", b"print(2)\n")], &[]),
        5,
        &|rel| rel == "references/x.py",
    )
    .unwrap_err();
    assert!(
        e.contains("references/x.py is in the skill but not in the script's copy"),
        "{e}"
    );
    assert!(e.contains("give it whole in files"), "{e}");
    // a new file the skill does not hold is a change as before
    assert!(resolve(
        update(),
        &before(),
        &after(&[("references/new.md", b"N\n")], &[]),
        5
    )
    .is_ok());
}

/// The card's secrets are the written text's, never the parameter's list on its own: a script
/// that shaped `metadata:` as a flow map with a `secrets` parameter patched over it is refused (the
/// patcher cannot write it), and a list the parse reads otherwise (a name twice) plans what the
/// written text declares.
#[test]
fn the_plans_secrets_are_the_final_texts() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let dir = root.join(".agents/skills/tool");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), SKILL).unwrap();
    let written = |plan: &crate::skills_store::Plan| {
        crate::skills_spec::check("tool", &plan.skill_md, true)
            .parsed
            .map(|p| p.secrets())
            .unwrap_or_default()
    };
    let flow = SKILL.replace(
        "metadata:\n  writer-created-by: agent\n",
        "metadata: {writer-created-by: agent}\n",
    );
    let u = Update {
        skill_md: Some(flow),
        secrets: Some(vec!["JIRA_TOKEN".into()]),
        ..update()
    };
    // refused outright: the patcher cannot write a key into a flow map
    let e = plan_update(&root, &u).unwrap_err().to_string();
    assert!(e.contains("flow map"), "{e}");
    let u = Update {
        skill_md: Some(SKILL.replace("Body", "Script body")),
        secrets: Some(vec!["JIRA_TOKEN".into(), "JIRA_TOKEN".into()]),
        ..update()
    };
    let plan = plan_update(&root, &u).unwrap();
    assert_eq!(plan.secrets, written(&plan), "{}", plan.skill_md);
    assert_eq!(plan.secrets, ["JIRA_TOKEN"]);
}

/// What the script made is named without control characters in every refusal, and each says the
/// skill is as it was.
#[test]
fn a_refusal_names_a_made_path_clean_and_says_the_skill_is_as_it_was() {
    let e = resolve(
        update(),
        &before(),
        &after(&[("references/a\u{1b}[2Jb.md", b"\xff")], &[]),
        1,
    )
    .unwrap_err();
    assert!(!e.contains('\u{1b}'), "{e:?}");
    assert!(e.contains("references/a?[2Jb.md is not text"), "{e}");
    assert!(e.contains("the skill is as it was"), "{e}");
}

/// The result is of everything the script was given: a staged file it only read, changed on disk
/// since, refuses the plan, so a result made from old data is never written.
#[test]
fn a_file_the_script_only_read_changed_since_refuses_the_plan() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let dir = root.join(".agents/skills/tool");
    fs::create_dir_all(dir.join("scripts")).unwrap();
    fs::write(dir.join("SKILL.md"), SKILL).unwrap();
    fs::write(dir.join("scripts/run.py"), "print(1)\n").unwrap();
    let r = resolve(
        update(),
        &before(),
        &after(&[("references/n.md", b"from run.py\n")], &[]),
        5,
    )
    .unwrap();
    assert!(plan_update(&root, &r.update).is_ok());
    fs::write(dir.join("scripts/run.py"), "print('the user')\n").unwrap();
    let e = plan_update(&root, &r.update).unwrap_err().to_string();
    assert!(e.contains("scripts/run.py changed while"), "{e}");
}

/// The same result made from other inputs is another review: what the result was made from is
/// part of the plan's identity, so an approval of one is never met as the other's held card. A
/// whole-text update (made from nothing) keeps the identity it always had.
#[test]
fn the_same_result_from_other_inputs_is_another_review() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let dir = root.join(".agents/skills/tool");
    fs::create_dir_all(dir.join("scripts")).unwrap();
    fs::write(dir.join("SKILL.md"), SKILL).unwrap();
    fs::write(dir.join("scripts/run.py"), "print(1)\n").unwrap();
    let made = after(&[("references/n.md", b"same\n")], &[]);
    let one = resolve(update(), &before(), &made, 5).unwrap();
    let first = plan_update(&root, &one.update).unwrap().digest();
    fs::write(dir.join("scripts/run.py"), "print(2)\n").unwrap();
    let mut later = before();
    later[1].1 = b"print(2)\n".to_vec();
    let two = resolve(update(), &later, &made, 5).unwrap();
    let second = plan_update(&root, &two.update).unwrap().digest();
    assert_ne!(first, second, "another review");
    // a whole text: nothing it was made from, nothing folded
    let mut whole = update();
    whole
        .files
        .insert("references/n.md".into(), "same\n".into());
    let plan = plan_update(&root, &whole).unwrap();
    assert!(plan.based_on.is_empty());
}

/// A file the script was given and left, changed after the plan, refuses the write itself: the
/// last comparison covers what the result was made from, not only what it writes.
#[test]
fn a_read_only_input_changed_after_the_plan_refuses_the_write() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let dir = root.join(".agents/skills/tool");
    fs::create_dir_all(dir.join("scripts")).unwrap();
    fs::write(dir.join("SKILL.md"), SKILL).unwrap();
    fs::write(dir.join("scripts/run.py"), "print(1)\n").unwrap();
    let r = resolve(
        update(),
        &before(),
        &after(&[("references/n.md", b"from run.py\n")], &[]),
        5,
    )
    .unwrap();
    let plan = plan_update(&root, &r.update).unwrap();
    fs::write(dir.join("scripts/run.py"), "print('the user')\n").unwrap();
    let e = crate::skills_store::apply(&plan).unwrap_err().to_string();
    assert!(e.contains("scripts/run.py changed since"), "{e}");
    assert!(!dir.join("references/n.md").exists(), "nothing written");
}
