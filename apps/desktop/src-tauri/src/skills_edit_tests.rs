use super::*;
use crate::skills_store::{plan_update, Place, Update};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

fn edit(file: &str, old: &str, new: &str, all: bool) -> Edit {
    Edit {
        file: file.into(),
        old: old.into(),
        new: new.into(),
        all,
    }
}

fn one(e: &Edit) -> Vec<(usize, &Edit)> {
    vec![(1, e)]
}

#[test]
fn a_unique_match_is_replaced_and_none_or_several_say_what_to_do() {
    let e = edit("SKILL.md", "cat", "dog", false);
    assert_eq!(apply("a cat sat", &one(&e)).unwrap(), "a dog sat");
    let none = apply("a bird", &one(&e)).unwrap_err();
    assert!(
        none.contains("not found") && none.contains("read the file again"),
        "{none}"
    );
    let two = apply("cat and cat", &one(&e)).unwrap_err();
    assert!(
        two.contains("found 2 times") && two.contains("set all"),
        "{two}"
    );
    let all = edit("SKILL.md", "cat", "dog", true);
    assert_eq!(apply("cat and cat", &one(&all)).unwrap(), "dog and dog");
    assert!(apply("bird", &one(&all)).is_err(), "all still needs one");
    assert!(apply("x", &one(&edit("SKILL.md", "", "y", false))).is_err());
    assert!(apply("x", &one(&edit("SKILL.md", "x", "x", false))).is_err());
}

#[test]
fn edits_apply_in_order_and_all_or_none() {
    let a = edit("SKILL.md", "one", "two", false);
    let b = edit("SKILL.md", "two", "three", false);
    assert_eq!(apply("one", &[(1, &a), (2, &b)]).unwrap(), "three");
    let missing = edit("SKILL.md", "nowhere", "x", false);
    let e = apply("one", &[(1, &a), (2, &missing)]).unwrap_err();
    assert!(e.starts_with("edit 2"), "{e}");
}

#[test]
fn matching_is_byte_exact() {
    let crlf = "line one\r\nline two  \r\nnaïve\r\n";
    let e = edit("SKILL.md", "line two\r\n", "x", false);
    assert!(
        apply(crlf, &one(&e)).is_err(),
        "trailing spaces are part of the text"
    );
    let e = edit("SKILL.md", "line two  \r\n", "2\r\n", false);
    assert_eq!(apply(crlf, &one(&e)).unwrap(), "line one\r\n2\r\nnaïve\r\n");
    let e = edit("SKILL.md", "naive", "x", false);
    assert!(apply(crlf, &one(&e)).is_err(), "no folding of accents");
    let e = edit("SKILL.md", "LINE ONE", "x", false);
    assert!(apply(crlf, &one(&e)).is_err(), "no case folding");
    let e = edit("SKILL.md", "naïve", "naïf", false);
    assert!(apply(crlf, &one(&e)).unwrap().contains("naïf"));
}

#[test]
fn the_json_has_one_shape_and_file_and_all_default() {
    let e = parse(r#"[{"old":"a","new":"b"}]"#).unwrap();
    assert_eq!(e, [edit("SKILL.md", "a", "b", false)]);
    assert!(parse("[]").is_err());
    assert!(parse(r#"[{"old":"a","new":"b","regex":true}]"#).is_err());
    assert!(parse(r#"{"old":"a"}"#).is_err());
    assert_eq!(carried(&e), 2);
}

struct Vault {
    _t: tempfile::TempDir,
    root: PathBuf,
    dir: PathBuf,
}

const SKILL: &str = "---\nname: tool\ndescription: Does the tool thing\nmetadata:\n  writer-created-by: agent\n---\n\n\nFirst line.\nSecond line.\n\n\n";

fn vault() -> Vault {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let dir = root.join(".agents/skills/tool");
    fs::create_dir_all(dir.join("scripts")).unwrap();
    fs::write(dir.join("SKILL.md"), SKILL).unwrap();
    fs::write(dir.join("scripts/run.py"), "print('old')\n").unwrap();
    Vault { _t: t, root, dir }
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

#[test]
fn an_edit_of_skill_md_changes_its_body_byte_for_byte_and_nothing_else() {
    let v = vault();
    let u = resolve(
        &v.root,
        update(),
        &[edit("SKILL.md", "Second line.", "Changed line.", false)],
    )
    .unwrap();
    let want = SKILL.replace("Second line.", "Changed line.");
    assert_eq!(u.skill_md.as_deref(), Some(want.as_str()));
    let plan = plan_update(&v.root, &u).unwrap();
    // the odd blank lines around the body stay: only the sentence changed
    assert_eq!(plan.skill_md, want);
}

#[test]
fn the_plan_of_edits_equals_the_plan_of_the_same_change_given_whole() {
    let v = vault();
    let edits = [edit("scripts/run.py", "'old'", "'new'", false)];
    let by_edits = plan_update(&v.root, &resolve(&v.root, update(), &edits).unwrap()).unwrap();
    let whole = Update {
        files: BTreeMap::from([("scripts/run.py".into(), "print('new')\n".into())]),
        ..update()
    };
    let by_whole = plan_update(&v.root, &whole).unwrap();
    assert_eq!(by_edits.digest(), by_whole.digest());
}

#[test]
fn an_old_only_in_the_front_matter_names_the_parameters() {
    let v = vault();
    let e = resolve(
        &v.root,
        update(),
        &[edit("SKILL.md", "Does the tool thing", "x", false)],
    )
    .unwrap_err();
    assert!(
        e.contains("front matter") && e.contains("description"),
        "{e}"
    );
    // the list is the one table the guard's hints come from: every parameter, the run time too
    assert!(
        e.ends_with("use the description, secrets, paths, network or run_timeout parameter"),
        "{e}"
    );
    for (_, param) in crate::skills_store::FRONT_MATTER_PARAMS {
        assert!(e.contains(param), "{param}: {e}");
    }
}

#[test]
fn a_file_given_whole_too_a_missing_file_and_a_bad_path_are_refused() {
    let v = vault();
    let whole = Update {
        body: Some("b".into()),
        ..update()
    };
    let e = resolve(&v.root, whole, &[edit("SKILL.md", "First", "x", false)]).unwrap_err();
    assert!(e.contains("given whole and by edits"), "{e}");
    let whole = Update {
        files: BTreeMap::from([("scripts/run.py".into(), "x".into())]),
        ..update()
    };
    assert!(resolve(&v.root, whole, &[edit("scripts/run.py", "old", "x", false)]).is_err());
    let e = resolve(
        &v.root,
        update(),
        &[edit("references/none.md", "a", "b", false)],
    )
    .unwrap_err();
    assert!(e.contains("does not exist") && e.contains("files"), "{e}");
    for bad in [
        "../outside.md",
        "scripts/../../x",
        ".hidden/x",
        "/etc/passwd",
    ] {
        assert!(
            resolve(&v.root, update(), &[edit(bad, "a", "b", false)]).is_err(),
            "{bad}"
        );
    }
    // a failed set writes and plans nothing
    assert_eq!(fs::read_to_string(v.dir.join("SKILL.md")).unwrap(), SKILL);
}

/// The one-call limit counts what the call carried, not the whole files it resolves to.
#[test]
fn the_call_limit_counts_the_edits_not_the_files_they_change() {
    let v = vault();
    let big = format!("print('old')\n{}\n", "#".repeat(200 * 1024));
    fs::write(v.dir.join("scripts/run.py"), &big).unwrap();
    fs::write(v.dir.join("scripts/two.py"), &big).unwrap();
    let edits = [
        edit("scripts/run.py", "'old'", "'new'", false),
        edit("scripts/two.py", "'old'", "'new'", false),
    ];
    let u = resolve(&v.root, update(), &edits).unwrap();
    assert!(u.carried.unwrap() < 64);
    assert!(plan_update(&v.root, &u).is_ok());
    // and edits that carry more than the limit together are refused like any call (each file
    // stays under its own limit, so the call limit is what refuses)
    fs::write(v.dir.join("scripts/a.py"), "print('old')\n").unwrap();
    fs::write(v.dir.join("scripts/b.py"), "print('old')\n").unwrap();
    let half = "x".repeat(crate::skills_store::MAX_WRITE_CALL_BYTES / 2 + 1);
    let u = resolve(
        &v.root,
        update(),
        &[
            edit("scripts/a.py", "'old'", &half, false),
            edit("scripts/b.py", "'old'", &half, false),
        ],
    )
    .unwrap();
    assert!(plan_update(&v.root, &u)
        .unwrap_err()
        .to_string()
        .contains("one-call limit"));
}

/// Edits are of the text they were resolved against: a file changed before the plan (the user
/// saved it meanwhile) refuses the result, and the user's text stays.
#[test]
fn a_file_changed_after_its_edits_were_resolved_refuses_the_plan() {
    let v = vault();
    let u = resolve(
        &v.root,
        update(),
        &[edit("scripts/run.py", "old", "new", false)],
    )
    .unwrap();
    fs::write(v.dir.join("scripts/run.py"), "print('the user')\n").unwrap();
    let e = plan_update(&v.root, &u).unwrap_err().to_string();
    assert!(e.contains("scripts/run.py changed while"), "{e}");
    assert_eq!(
        fs::read_to_string(v.dir.join("scripts/run.py")).unwrap(),
        "print('the user')\n"
    );
}

/// One front matter boundary for every reader: a column-0 `...` line inside the YAML does not end
/// it (the validator reads on to `---`), so an edit of what follows it is a front matter edit,
/// refused like any, and a script's change there shows the card.
#[test]
fn a_dots_line_inside_the_front_matter_does_not_end_it() {
    let v = vault();
    let text = "---\nname: tool\ndescription: d\nmetadata:\n  writer-created-by: agent\n...\ncompatibility: old\n---\nBody\n";
    fs::write(v.dir.join("SKILL.md"), text).unwrap();
    let e = resolve(
        &v.root,
        update(),
        &[edit(
            "SKILL.md",
            "compatibility: old",
            "compatibility: new",
            false,
        )],
    )
    .unwrap_err();
    assert!(e.contains("front matter"), "{e}");
    let by_script = Update {
        skill_md: Some(text.replace("compatibility: old", "compatibility: new")),
        ..update()
    };
    let plan = plan_update(&v.root, &by_script).unwrap();
    assert!(plan.front_matter_by_producer);
    assert_eq!(
        crate::skills_spec::body_start(text),
        Some(text.find("Body").unwrap())
    );
}

/// Edits that grow a text are judged from the lengths before the new text is built: past a skill
/// file's limit (or SKILL.md's own) they are refused at the edit that would cross it, so 13
/// doubling `all` edits never build gigabytes.
#[test]
fn edits_that_grow_a_file_past_its_limit_are_refused_before_it_is_built() {
    let grow = edit("references/a.md", "x", "xx", true);
    let text = "x".repeat(200 * 1024);
    // two doublings cross the 256 KiB limit at the first
    let e = apply(&text, &[(1, &grow), (2, &grow)]).unwrap_err();
    assert!(
        e.starts_with("edit 1 ") && e.contains("over 256 KiB"),
        "{e}"
    );
    let thirteen: Vec<(usize, &Edit)> = (1..=13).map(|n| (n, &grow)).collect();
    let e = apply(&text, &thirteen).unwrap_err();
    assert!(e.starts_with("edit 1 "), "{e}");
    // SKILL.md: the whole file is held to its 64 KiB
    let v = vault();
    let big = SKILL.replace("Second line.", &"y".repeat(40 * 1024));
    fs::write(v.dir.join("SKILL.md"), &big).unwrap();
    let e = resolve(&v.root, update(), &[edit("SKILL.md", "y", "yy", true)]).unwrap_err();
    assert!(e.contains("over 64 KiB"), "{e}");
    // a front matter alone over the cap: the refusal names the file's cap, never "0 KiB"
    let fat = format!(
        "---\nname: tool\ndescription: d\nx: {}\n---\nBody\n",
        "z".repeat(70 * 1024)
    );
    let e =
        apply_to_skill_md(&fat, &[(1, &edit("SKILL.md", "Body", "Body two", false))]).unwrap_err();
    assert!(
        e.contains("over 64 KiB") && !e.contains("over 0 KiB"),
        "{e}"
    );
}

/// A save between the plan and the write is not replaced: the write compares each file with what
/// the plan read first, and writes nothing on a difference.
#[test]
fn a_save_after_the_plan_is_not_replaced_by_the_write() {
    let v = vault();
    let u = Update {
        files: BTreeMap::from([("scripts/run.py".to_string(), "print('new')\n".to_string())]),
        ..update()
    };
    let plan = plan_update(&v.root, &u).unwrap();
    fs::write(v.dir.join("scripts/run.py"), "print('the user')\n").unwrap();
    let e = crate::skills_store::apply(&plan).unwrap_err().to_string();
    assert!(e.contains("scripts/run.py changed since"), "{e}");
    assert_eq!(
        fs::read_to_string(v.dir.join("scripts/run.py")).unwrap(),
        "print('the user')\n"
    );
    assert_eq!(fs::read_to_string(v.dir.join("SKILL.md")).unwrap(), SKILL);
}

/// A skill's run time is a guarded key: a script's whole `SKILL.md` that changes
/// `metadata.writer-timeout` is refused with the parameter to use (`run_timeout`), like the
/// network; exact edits never reach the front matter.
#[test]
fn a_script_cannot_change_the_skills_run_time() {
    let v = vault();
    let text =
        "---\nname: tool\ndescription: d\nmetadata:\n  writer-created-by: agent\n---\nBody\n";
    fs::write(v.dir.join("SKILL.md"), text).unwrap();
    let by_script = Update {
        skill_md: Some(text.replace(
            "  writer-created-by: agent\n",
            "  writer-created-by: agent\n  writer-timeout: \"600\"\n",
        )),
        ..update()
    };
    let e = plan_update(&v.root, &by_script).unwrap_err().to_string();
    assert!(
        e.contains("metadata.writer-timeout") && e.contains("run_timeout"),
        "{e}"
    );
}
