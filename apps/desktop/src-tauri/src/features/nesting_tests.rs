//! ADR 2026-12-02 "Nest a feature under its parent": liveness, start and stop on a parent switch,
//! held skills and the plan, over fake features (no real feature is started).
#![allow(deprecated)]

use super::lifecycle_tests::{app_keeping, write_switch};
use super::tests::settings_with;
use super::*;
use crate::managed_skills::BundledSkill;
use parking_lot::Mutex;
use tauri::test::MockRuntime;

struct Mother;
impl Feature for Mother {
    fn manifest_source(&self) -> &'static str {
        r#"{"id":"nest-mother","name":"Mother"}"#
    }
}

struct Daughter;
impl Feature for Daughter {
    fn manifest_source(&self) -> &'static str {
        r#"{"id":"nest-daughter","name":"Daughter","parent":"nest-mother"}"#
    }
    fn skills(&self) -> &'static [BundledSkill] {
        &[BundledSkill {
            name: "nest-skill",
            query: false,
            cli_route: false,
            files: &[],
        }]
    }
}

static MOTHER: Mother = Mother;
static DAUGHTER: Daughter = Daughter;

fn pair() -> Vec<&'static dyn Feature> {
    vec![&MOTHER, &DAUGHTER]
}

fn live(app: &AppHandle<MockRuntime>) -> (bool, bool) {
    (is_live(app, "nest-mother"), is_live(app, "nest-daughter"))
}

#[test]
fn the_plan_holds_a_child_whose_parent_or_own_switch_is_off() {
    let ids = |settings: &[(&str, bool)]| -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        plan(
            &pair(),
            &settings_with(dir.path(), settings),
            HostKind::Desktop,
        )
        .into_iter()
        .map(id_of)
        .collect()
    };
    assert_eq!(ids(&[]), ["nest-mother", "nest-daughter"]);
    assert_eq!(
        ids(&[("features.nest-daughter.enabled", false)]),
        ["nest-mother"]
    );
    // the child's own switch is on, its parent's is off: neither runs
    assert!(ids(&[("features.nest-mother.enabled", false)]).is_empty());
}

#[test]
fn a_child_is_live_only_while_its_parent_is_and_comes_back_with_it() {
    let (app, _dir) = app_keeping(pair());
    let h = app.handle();
    assert_eq!(live(h), (true, true));

    write_switch(h, "nest-mother", false);
    assert!(
        !is_started(h, "nest-daughter"),
        "the parent's switch stops the child"
    );
    assert_eq!(live(h), (false, false));

    write_switch(h, "nest-mother", true);
    assert!(is_started(h, "nest-daughter"), "its own switch is still on");
    assert_eq!(live(h), (true, true));
}

#[test]
fn turning_the_parent_on_does_not_start_a_child_whose_own_switch_is_off() {
    let (app, _dir) = app_keeping(pair());
    let h = app.handle();
    write_switch(h, "nest-daughter", false);
    assert_eq!(live(h), (true, false));
    write_switch(h, "nest-mother", false);
    write_switch(h, "nest-mother", true);
    assert_eq!(live(h), (true, false));
    write_switch(h, "nest-daughter", true);
    assert_eq!(live(h), (true, true));
}

#[test]
fn a_parent_that_failed_takes_the_child_down_without_failing_it() {
    let (app, _dir) = app_keeping(pair());
    let h = app.handle();
    fail_for_test(h, "nest-mother");
    // live at once: the rule reads the parent's failure, whatever the release thread has done
    assert!(!is_live(h, "nest-daughter"));
    let started = h.clone();
    super::lifecycle_tests::wait_for("the child follows the failed parent", move || {
        !is_started(&started, "nest-daughter")
    });
    assert!(!containment(h).unwrap().is_failed("nest-daughter"));
    // turning the parent back on starts the child again
    write_switch(h, "nest-mother", false);
    write_switch(h, "nest-mother", true);
    assert_eq!(live(h), (true, true));
}

#[test]
fn a_child_of_a_parent_that_is_off_holds_its_skills() {
    let skills = |on: &[&str]| -> Vec<&'static str> {
        let on: Vec<String> = on.iter().map(|s| s.to_string()).collect();
        held_skills_of(&pair(), |m| on.contains(&m.id))
    };
    assert!(skills(&["nest-mother", "nest-daughter"]).is_empty());
    assert_eq!(skills(&["nest-mother"]), ["nest-skill"]);
    // the child's own switch is on, the parent's is not
    assert_eq!(skills(&["nest-daughter"]), ["nest-skill"]);
}

#[test]
fn off_reason_names_the_parent_from_its_manifest() {
    let all = manifests_of(&pair());
    let child = all.iter().find(|m| m.id == "nest-daughter").unwrap();
    assert_eq!(off_reason(child, &all, |_| true), None);
    assert_eq!(
        off_reason(child, &all, |m| m.id != "nest-mother"),
        Some(Off::WithParent("Mother".into()))
    );
    assert_eq!(
        off_reason(child, &all, |m| m.id != "nest-daughter"),
        Some(Off::Itself)
    );
}

#[test]
fn with_the_agent_off_the_python_skill_is_held_whatever_its_own_switch() {
    assert!(held_skills(|_| true).is_empty());
    let held = held_skills(|m| m.id != "agent");
    assert!(held.contains(&"writer-python"), "{held:?}");
    let own_off = held_skills(|m| m.id != "python");
    assert_eq!(own_off, ["writer-python"]);
}

static STOPS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

struct Recording(&'static str, &'static str);
impl Feature for Recording {
    fn manifest_source(&self) -> &'static str {
        self.1
    }
    fn off(&self) {
        STOPS.lock().push(self.0);
    }
}
static REC_MOTHER: Recording = Recording("mother", r#"{"id":"nest-mother","name":"Mother"}"#);
static REC_DAUGHTER: Recording = Recording(
    "daughter",
    r#"{"id":"nest-daughter","name":"Daughter","parent":"nest-mother"}"#,
);

#[test]
fn turning_the_parent_off_stops_the_child_first() {
    let (app, _dir) = app_keeping(vec![&REC_MOTHER, &REC_DAUGHTER]);
    STOPS.lock().clear();
    write_switch(app.handle(), "nest-mother", false);
    assert_eq!(*STOPS.lock(), ["daughter", "mother"]);
}

#[test]
fn a_childs_own_failure_survives_the_parent_toggle_and_only_its_switch_clears_it() {
    let (app, _dir) = app_keeping(pair());
    let h = app.handle();
    fail_for_test(h, "nest-daughter");
    let started = h.clone();
    super::lifecycle_tests::wait_for("the failed child is released", move || {
        !is_started(&started, "nest-daughter")
    });
    write_switch(h, "nest-mother", false);
    write_switch(h, "nest-mother", true);
    assert!(containment(h).unwrap().is_failed("nest-daughter"));
    assert_eq!(live(h), (true, false));
    write_switch(h, "nest-daughter", true);
    assert_eq!(live(h), (true, true));
}

#[test]
fn the_manifests_are_parsed_once_and_liveness_never_parses_again() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PARSED: AtomicUsize = AtomicUsize::new(0);
    struct Counting;
    impl Feature for Counting {
        fn manifest_source(&self) -> &'static str {
            PARSED.fetch_add(1, Ordering::SeqCst);
            r#"{"id":"nest-daughter","name":"Daughter","parent":"nest-mother"}"#
        }
    }
    static COUNTING: Counting = Counting;
    let (app, _dir) = app_keeping(vec![&MOTHER, &COUNTING]);
    let h = app.handle();
    let features = h.state::<Arc<Features>>();
    assert_eq!(
        lifecycle::parent_of(&features, "nest-daughter").as_deref(),
        Some("nest-mother")
    );
    let before = PARSED.load(Ordering::SeqCst);
    for _ in 0..50 {
        assert!(is_live(h, "nest-daughter"));
    }
    assert_eq!(PARSED.load(Ordering::SeqCst), before);
}
