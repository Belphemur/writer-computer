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
    // and one edit that carries more than the limit is refused like any call
    let huge = "x".repeat(crate::skills_store::MAX_WRITE_CALL_BYTES + 1);
    let u = resolve(
        &v.root,
        update(),
        &[edit("scripts/run.py", "'old'", &huge, false)],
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
