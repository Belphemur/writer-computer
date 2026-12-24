//! The feature as a whole: its manifest against what it contributes, the CLI help against the
//! model's keys, the skill against the commands, the model and its own examples, the `writer
//! chart:*` commands through the real argument parser on a synthetic vault (a note's table and a
//! base's view), the image commands against a fake window, "New chart", the kill switch, and a rename of a chart's
//! source through `relocate` with the feature on and off.

use super::*;
use crate::cli::{execute, Env, Outcome, EXIT_FAIL, EXIT_NOT_RUNNING, EXIT_OK, EXIT_USAGE};
use crate::code_files::{with_policy_for_test, Policy};
use crate::features::Manifest;
use crate::index::{Index, OpenParams};
use crate::ipc::{render_testkit, ErrorCode, IpcError};
use crate::relocate::{apply, plan};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::PathBuf;
use tempfile::TempDir;

const BUDGET: &str = "# Budget\n\n| month | unit_price | **Revenue** | cost |\n| --- | --- | --- | --- |\n| 2026-01-01 | 3 | 1,200 | $400 |\n| 2026-02-01 | 4 | 900 | n/a |\n| 2026-03-01 | 5 | 1,500 | $500 |\n\n^sales-q3\n\nA paragraph ^para\n";

const BASE: &str = "filters:\n  and:\n    - file.inFolder(\"Projects\")\nviews:\n  - type: table\n    name: Open\n    order:\n      - file.name\n      - status\n      - hours\n";

const OVER_TABLE: &str = r#"{"type":"line","source":"[[Budget#^sales-q3]]","x":"month","y":[{"field":"Revenue"},{"field":"unit_price","label":"Price","axis":"right"}]}"#;

const OVER_BASE: &str = r#"{"type":"bar","source":"[[Projects.base#Open]]","x":"status","y":[{"field":"hours","aggregate":"sum"}]}"#;

struct Vault {
    vault: TempDir,
    data: TempDir,
}

impl Vault {
    fn new() -> Vault {
        let v = Vault {
            vault: TempDir::new().unwrap(),
            data: TempDir::new().unwrap(),
        };
        std::fs::create_dir_all(v.vault.path().join(".obsidian")).unwrap();
        for (rel, text) in [
            ("Budget.md", BUDGET),
            ("Projects.base", BASE),
            ("Projects/A.md", "---\nstatus: open\nhours: 3\n---\n"),
            ("Projects/B.md", "---\nstatus: done\nhours: 2\n---\n"),
            ("Projects/C.md", "---\nstatus: open\nhours: 5\n---\n"),
        ] {
            v.write(rel, text);
        }
        v
    }

    fn write(&self, rel: &str, text: &str) {
        let abs = self.path(rel);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(abs, text).unwrap();
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.vault.path().join(rel)
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap()
    }

    fn run(&self, line: &[&str]) -> Outcome {
        let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
        execute(
            &argv,
            self.vault.path(),
            &Env::for_tests(Some(self.data.path().to_path_buf())),
        )
    }

    fn ok(&self, line: &[&str]) -> String {
        let o = self.run(line);
        assert_eq!(o.code, EXIT_OK, "{line:?}: {}", o.stderr);
        o.stdout
    }

    fn fail(&self, line: &[&str]) -> String {
        let o = self.run(line);
        assert_eq!(o.code, EXIT_FAIL, "{line:?}: {}", o.stdout);
        o.stderr
    }

    fn json(&self, line: &[&str]) -> Value {
        serde_json::from_str(&self.ok(line)).unwrap()
    }

    fn index(&self) -> Index {
        Index::open_for_cli(self.vault.path(), Some(self.data.path())).unwrap()
    }

    /// An index with `policy` in force: from its first scan, or (`switched`) after one with every
    /// feature on.
    fn index_under(&self, policy: Policy, switched: bool) -> Index {
        let data = self.data.path().join("under-policy");
        let _ = std::fs::remove_dir_all(&data);
        let index = Index::open(OpenParams {
            root: self.vault.path().to_path_buf(),
            app_data_dir: data,
            cancel: Default::default(),
            on_change: None,
        })
        .unwrap();
        if switched {
            index.set_policy_for_test(Some(Policy::default()));
            index.refresh_blocking().unwrap();
        }
        index.set_policy_for_test(Some(policy));
        index.refresh_blocking().unwrap();
        index
    }
}

fn spec(json: &str) -> String {
    format!("spec={json}")
}

fn clock() -> crate::bases::context::FixedClock {
    crate::bases::context::FixedClock::at_in(
        "2026-12-21T10:00:00",
        crate::local_time::Zone::Fixed(0),
    )
}

// ---------- the manifest and the model ----------

#[test]
fn the_manifest_names_exactly_what_the_feature_contributes() {
    let raw: Value = serde_json::from_str(include_str!("../feature.json")).unwrap();
    let strings = |v: &Value| -> BTreeSet<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    };
    let commands: BTreeSet<String> = cli::COMMANDS.iter().map(|c| c.name.to_string()).collect();
    assert_eq!(strings(&raw["rust"]["cliCommands"]), commands);
    assert!(cli::COMMANDS
        .iter()
        .all(|c| c.feature == Some("charts") && c.group == "Charts"));
    let ipc: BTreeSet<String> = super::ipc::COMMANDS
        .iter()
        .map(|c| c.name().to_string())
        .collect();
    assert_eq!(strings(&raw["rust"]["ipcCommands"]), ipc);
    let skills: BTreeSet<String> = SKILLS.iter().map(|s| s.name.to_string()).collect();
    assert_eq!(strings(&raw["rust"]["skills"]), skills);
    let m: Manifest = serde_json::from_value(raw).unwrap();
    assert_eq!(m.id, "charts");
    assert_eq!(
        crate::index::kinds::kind_id_of(&Policy::default(), "Rev.chart"),
        "chart"
    );
}

#[test]
fn the_help_and_the_messages_name_every_key_and_word_of_the_model() {
    use chart_file::{Aggregate, Axis, ChartType, KEYS, SERIES_KEYS};
    for k in KEYS.iter().chain(SERIES_KEYS) {
        assert!(
            cli::SPEC_HELP.contains(&format!("\"{}\"", k.name)),
            "the spec help lacks {}",
            k.name
        );
    }
    let all = [
        ChartType::words(),
        Aggregate::words(),
        Axis::words(),
        table::ColumnType::words(),
    ]
    .join(", ");
    for w in all.split(", ") {
        assert!(cli::SPEC_HELP.contains(w), "the spec help lacks {w}");
    }
    let doc = KEYS.iter().find(|k| k.name == "source").unwrap().doc;
    assert!(doc.contains(&source::forms()), "{doc}");
    for s in source::SOURCES {
        assert!(cli::SPEC_HELP.contains(s.form), "{}", s.form);
    }
}

/// The spec's section "The file" names every key the model reads, in its example or its list.
#[test]
fn the_spec_document_names_every_key_of_the_model() {
    use chart_file::{KEYS, SERIES_KEYS};
    let doc = include_str!("../../../../../SPECs/charts-spec.md");
    let section = doc
        .split("\n## ")
        .find(|s| s.starts_with("The file\n"))
        .unwrap();
    for k in KEYS.iter().chain(SERIES_KEYS) {
        assert!(
            section.contains(&format!("`{}`", k.name))
                || section.contains(&format!("`{}: ", k.name)),
            "SPECs/charts-spec.md \"The file\" lacks {}",
            k.name
        );
    }
}

// ---------- the skill ----------

const SKILL: &str = include_str!("../skills/writer-charts/SKILL.md");

/// The fenced blocks of the skill in `lang`.
fn blocks(lang: &str) -> Vec<&'static str> {
    SKILL
        .split(&format!("\n```{lang}\n"))
        .skip(1)
        .map(|b| b.split("\n```").next().unwrap())
        .collect()
}

#[test]
fn the_skill_folder_and_the_bundled_files_are_the_same_set() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../features/charts/skills");
    let mut on_disk = BTreeSet::new();
    for skill in std::fs::read_dir(dir).unwrap().flatten() {
        for file in std::fs::read_dir(skill.path()).unwrap().flatten() {
            on_disk.insert(format!(
                "{}/{}",
                skill.file_name().to_string_lossy(),
                file.file_name().to_string_lossy()
            ));
        }
    }
    let bundled: BTreeSet<String> = SKILLS
        .iter()
        .flat_map(|s| s.files.iter().map(move |f| format!("{}/{}", s.name, f.rel)))
        .collect();
    assert_eq!(on_disk, bundled);
}

/// Every command, key, word and limit of the code is in the skill, and every `chart:` command,
/// parameter and flag its examples use exists.
#[test]
fn the_skill_is_true_to_the_commands_the_model_and_the_limits() {
    use crate::ipc::render::{MAX_SCALE, MIN_SCALE};
    use chart_file::{Aggregate, ChartType, KEYS, SERIES_KEYS};
    for c in cli::COMMANDS {
        assert!(SKILL.contains(&format!("`{}`", c.name)), "{}", c.name);
    }
    for k in KEYS.iter().chain(SERIES_KEYS) {
        assert!(SKILL.contains(&format!("`{}`", k.name)), "{}", k.name);
    }
    for words in [
        ChartType::words(),
        Aggregate::words(),
        table::ColumnType::words(),
    ] {
        let quoted: Vec<String> = words.split(", ").map(|w| format!("`{w}`")).collect();
        assert!(SKILL.contains(&quoted.join(", ")), "{words}");
    }
    assert_eq!((series::MAX_SERIES, series::MAX_ROWS), (50, 10_000));
    assert!(SKILL.contains("at most 50 series and 10,000 rows"));
    assert!(SKILL.contains(&format!("({MIN_SCALE} to {MAX_SCALE}, PNG only)")));

    // what it says when the app cannot draw: the CLI's words and its exit codes
    let closed = format!(
        "(exit {EXIT_NOT_RUNNING}, `{}`, otherwise)",
        crate::cli::NOT_RUNNING
    );
    let elsewhere = format!(
        "(exit {EXIT_FAIL}, `{}`, otherwise)",
        crate::ipc::server::VAULT_NOT_OPEN
    );
    assert!(SKILL.contains(&closed) && SKILL.contains(&elsewhere));

    let lines: Vec<&str> = SKILL.lines().filter(|l| l.starts_with("writer ")).collect();
    assert_eq!(lines.len(), cli::COMMANDS.len());
    for line in lines {
        let mut words = line.strip_prefix("writer ").unwrap().split(' ');
        let name = words.next().unwrap();
        let c = cli::COMMANDS.iter().find(|c| c.name == name).unwrap();
        for word in words.map(|w| w.trim_matches(['[', ']'])) {
            match word.split_once('=') {
                Some((param, _)) => assert!(c.params.iter().any(|p| p.name == param), "{line}"),
                None => assert!(c.flags.iter().any(|(f, _)| *f == word), "{line}"),
            }
        }
    }
}

/// The table, the file and the spec the skill shows are one working example.
#[test]
fn the_examples_of_the_skill_draw() {
    let v = Vault::new();
    let [note] = blocks("markdown")[..] else {
        panic!("one table")
    };
    v.write("Budget.md", &format!("# Budget\n\n{note}\n"));
    let [file] = blocks("yaml")[..] else {
        panic!("one file")
    };
    v.write("Sales.chart", file);
    let data = v.json(&["chart:data", "path=Sales", "format=json"]);
    assert_eq!(
        data["rows"],
        json!([["2026-01-31", 2100, 750], ["2026-02-28", 2600, 870]])
    );
    assert_eq!(data["warnings"], json!([]));
    let specs = blocks("json");
    assert_eq!(specs.len(), 1);
    let out = v.ok(&["chart:create", "path=Regions", &spec(specs[0])]);
    assert_eq!(
        out,
        "Created Regions.chart: bar chart, 2 series, 2 points from [[Budget#^sales-2026]]\n"
    );

    // the skill's word on a cell that is no number: refused, then left out with a warning
    v.write(
        "Budget.md",
        &format!("{}\n", note.replace("1,500  ", "n/a    ")),
    );
    let err = v.fail(&["chart:data", "path=Sales"]);
    assert!(err.contains("\"revenue\" is text"), "{err}");
    let fix = spec(r#"{"columns":{"revenue":"number"}}"#);
    let out = v.ok(&["chart:update", "path=Sales", &fix]);
    assert!(out.contains("\"n/a\" is not a number; left out"), "{out}");
}

// ---------- the commands ----------

#[test]
fn create_writes_a_chart_over_a_note_table_and_never_overwrites() {
    let v = Vault::new();
    let out = v.ok(&["chart:create", "path=Charts/Revenue", &spec(OVER_TABLE)]);
    assert_eq!(
        out,
        "Created Charts/Revenue.chart: line chart, 2 series, 3 points from [[Budget#^sales-q3]]\n"
    );
    assert_eq!(
        v.read("Charts/Revenue.chart"),
        "type: line\nsource: \"[[Budget#^sales-q3]]\"\nx: month\ny:\n  - field: Revenue\n  - field: unit_price\n    label: Price\n    axis: right\n"
    );
    let err = v.fail(&[
        "chart:create",
        "path=Charts/Revenue.chart",
        &spec(OVER_TABLE),
    ]);
    assert!(
        err.contains("path: Charts/Revenue.chart already exists; chart:update changes it"),
        "{err}"
    );
}

#[test]
fn check_lists_every_problem_of_the_file_and_the_source_and_writes_nothing() {
    let v = Vault::new();
    let bad = r#"{"type":"donut","source":"[[Budget#^sales-q3]]","x":"mont","y":[{"field":"cots"},{"field":"Revenue","aggregate":"mean"}],"colour":"red"}"#;
    let err = v.fail(&["chart:create", "path=Bad", &spec(bad), "check"]);
    assert_eq!(
        err,
        "writer: Bad.chart: 4 problems:\n  type: \"donut\" is not one of bar, line, area, pie, scatter\n  y[1].aggregate: \"mean\" is not one of count, sum, avg, min, max\n  x: no column \"mont\" in the source; columns: month, unit_price, Revenue, cost\n  y[0].field: no column \"cots\" in the source; columns: month, unit_price, Revenue, cost\n"
    );
    assert!(!v.path("Bad.chart").exists());
    let out = v.ok(&["chart:create", "path=Good", &spec(OVER_TABLE), "check"]);
    assert!(
        out.starts_with("OK: would create Good.chart: line chart"),
        "{out}"
    );
    assert!(!v.path("Good.chart").exists(), "check writes nothing");
    // a spec that is not JSON is a usage error
    assert_eq!(
        v.run(&["chart:create", "path=X", "spec={"]).code,
        EXIT_USAGE
    );
    assert_eq!(
        v.run(&["chart:create", "path=X", "spec=[1]"]).code,
        EXIT_USAGE
    );
}

#[test]
fn a_source_that_does_not_resolve_says_what_it_looked_for() {
    let v = Vault::new();
    let with = |source: &str| OVER_TABLE.replace("[[Budget#^sales-q3]]", source);
    for (source, want) in [
        ("[[Budget#^nope]]", "source: No table `^nope` in Budget"),
        (
            "[[Budget#^para]]",
            "source: `^para` in Budget is not on a table",
        ),
        (
            "[[Missing#^sales-q3]]",
            "source: no note \"Missing\" in the vault",
        ),
        (
            "[[Gone.base#V]]",
            "source: no base \"Gone.base\" in the vault",
        ),
        ("[[Projects.base#Nope]]", "source: Projects.base:"),
        (
            "[[Budget#Heading]]",
            "source: [[Budget#Heading]] names neither",
        ),
    ] {
        let err = v.fail(&["chart:create", "path=X", &spec(&with(source)), "check"]);
        assert!(err.contains(want), "{source}: {err}");
    }
}

#[test]
fn create_reads_a_base_view_through_the_engine() {
    let v = Vault::new();
    let out = v.ok(&["chart:create", "path=Hours", &spec(OVER_BASE)]);
    assert_eq!(
        out,
        "Created Hours.chart: bar chart, 1 series, 2 points from [[Projects.base#Open]]\n"
    );
    let d = v.json(&["chart:data", "path=Hours", "format=json"]);
    assert_eq!(
        d["source"],
        json!({"link": "[[Projects.base#Open]]", "kind": "base", "path": "Projects.base"})
    );
    assert_eq!(
        d["columns"],
        json!([
            {"name": "file.name", "type": "text"},
            {"name": "status", "type": "text"},
            {"name": "hours", "type": "number"}
        ])
    );
    assert_eq!(d["header"], json!(["status", "hours"]));
    assert_eq!(d["rows"], json!([["open", 8], ["done", 2]]));
    assert_eq!(d["series"][0]["aggregate"], "sum");
}

#[test]
fn a_base_gives_its_first_view_with_its_filter_sort_and_limit_and_property_ids_as_columns() {
    let v = Vault::new();
    v.write(
        "Orders.base",
        "filters:\n  and:\n    - file.inFolder(\"Projects\")\nformulas:\n  double: hours * 2\n  me: this.file.name\nviews:\n  - type: table\n    name: Top\n    groupBy:\n      property: status\n      direction: ASC\n    order:\n      - file.name\n      - note.hours\n      - formula.double\n      - formula.me\n    sort:\n      - property: note.hours\n        direction: DESC\n    limit: 2\n  - type: table\n    name: Other\n    order:\n      - file.name\n",
    );
    v.ok(&[
        "chart:create",
        "path=O",
        &spec(r#"{"type":"bar","source":"[[Orders.base]]","x":"file.name","y":[{"field":"formula.double"}],"sort":"-formula.double"}"#),
    ]);
    let raw = v.json(&["chart:data", "path=O", "format=json", "raw"]);
    assert_eq!(
        raw["header"],
        json!(["file.name", "hours", "formula.double", "formula.me"])
    );
    assert_eq!(raw["total"], 2, "the view's limit applies: {raw}");
    for row in raw["rows"].as_array().unwrap() {
        assert_eq!(row[3], "Orders.base", "`this` is the base");
    }
    let d = v.json(&["chart:data", "path=O", "format=json"]);
    assert_eq!(d["rows"][0][1], 10);
}

#[test]
fn a_base_view_that_matches_nothing_is_a_chart_without_data() {
    let v = Vault::new();
    v.write("None.base", &BASE.replace("Projects", "Nowhere"));
    let out = v.ok(&[
        "chart:create",
        "path=N",
        &spec(&OVER_BASE.replace("Projects.base", "None.base")),
    ]);
    assert_eq!(
        out,
        "Created N.chart: bar chart, 1 series, 0 points from [[None.base#Open]]\n"
    );
}

#[test]
fn a_formula_that_fails_is_a_warning_and_no_value() {
    let v = Vault::new();
    v.write(
        "F.base",
        "filters:\n  and:\n    - file.inFolder(\"Projects\")\nformulas:\n  bad: nope(1)\nviews:\n  - type: table\n    name: V\n    order:\n      - status\n      - formula.bad\n",
    );
    let out = v.ok(&[
        "chart:create",
        "path=F",
        &spec(
            r#"{"type":"bar","source":"[[F.base#V]]","x":"status","y":[{"field":"formula.bad"}]}"#,
        ),
        "check",
    ]);
    assert!(
        out.contains("\nwarning: Projects/A.md, formula.bad: ") && out.contains("; left out\n"),
        "{out}"
    );
}

#[test]
fn a_spec_is_read_from_a_vault_file() {
    let v = Vault::new();
    v.write("spec.json", OVER_TABLE);
    v.ok(&["chart:create", "path=R", "spec=@spec.json"]);
    assert!(v.read("R.chart").starts_with("type: line\n"));
}

/// The index holds a row for a base even when `bases` was off from the first scan, so the link finds
/// it, wherever it is, by the rules every link follows.
#[test]
fn a_base_is_found_by_name_or_path_in_an_index_built_with_bases_off() {
    let v = Vault::new();
    v.write("Work/Deep.base", BASE);
    let policy = off(&["bases"]);
    with_policy_for_test(policy.clone(), || {
        let index = std::sync::Arc::new(v.index_under(policy, false));
        for base in ["Projects.base", "Work/Deep.base"] {
            let kind: String = index
                .read(|c| {
                    Ok(
                        c.query_row("SELECT kind FROM files WHERE path = ?1", [base], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .unwrap();
            assert_eq!(kind, "", "{base} is listed as no kind: bases was off");
        }
        let clock = clock();
        let root = v.vault.path().canonicalize().unwrap();
        let env = source::SourceEnv {
            root: &root,
            index: &index,
            clock: &clock,
            from: "Charts/X.chart",
        };
        for (link, path) in [
            ("[[Projects.base#Open]]", "Projects.base"),
            ("[[Deep.base#Open]]", "Work/Deep.base"),
            ("[[Work/Deep.base]]", "Work/Deep.base"),
        ] {
            let r = source::resolve(&env, link, &[]).unwrap_or_else(|e| panic!("{link}: {e}"));
            assert_eq!((r.path.as_str(), r.table.rows.len()), (path, 3), "{link}");
        }
        assert_eq!(
            source::resolve(&env, "[[Gone.base]]", &[]).err().unwrap(),
            "no base \"Gone.base\" in the vault"
        );
    });
}

#[test]
fn a_base_view_is_read_with_the_bases_feature_off() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=Charts/Hours", &spec(OVER_BASE)]);
    let policy = off(&["bases"]);
    with_policy_for_test(policy.clone(), || {
        let index = std::sync::Arc::new(v.index_under(policy, false));
        let file = chart_file::ChartFile::parse(&v.read("Charts/Hours.chart")).unwrap();
        let clock = clock();
        let root = v.vault.path().canonicalize().unwrap();
        let env = source::SourceEnv {
            root: &root,
            index: &index,
            clock: &clock,
            from: "Charts/Hours.chart",
        };
        let v = pipeline::validate(&env, &file, Vec::new()).unwrap();
        assert_eq!(v.chart.source.path, "Projects.base");
        let rows: Vec<Vec<Value>> = v.drawn.rows.iter().map(series::Drawn::row_json).collect();
        assert_eq!(
            rows,
            [vec![json!("open"), json!(8)], vec![json!("done"), json!(2)]]
        );
    });
}

#[test]
fn update_changes_the_keys_given_and_null_removes_one() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=R", &spec(OVER_TABLE)]);
    let before = v.read("R.chart");
    let out = v.ok(&[
        "chart:update",
        "path=R.chart",
        &spec(r#"{"type":"bar"}"#),
        "check",
    ]);
    assert_eq!(
        out,
        "OK: would update type in R.chart: bar chart, 2 series, 3 points from [[Budget#^sales-q3]] (nothing written)\n"
    );
    assert_eq!(v.read("R.chart"), before, "check writes nothing");
    for flags in [&["check"][..], &[]] {
        let mut line = vec![
            "chart:update",
            "path=R.chart",
            r#"spec={"type":"bar","title":"Revenue","x":null}"#,
        ];
        line.extend(flags);
        let err = v.fail(&line);
        assert!(err.contains("x: missing"), "{err}");
    }
    assert_eq!(v.read("R.chart"), before, "a refused update writes nothing");
    let out = v.ok(&[
        "chart:update",
        "path=R",
        &spec(r#"{"type":"bar","title":"Revenue","y":[{"field":"Revenue"}]}"#),
    ]);
    assert_eq!(
        out,
        "Updated type, title, y in R.chart: bar chart, 1 series, 3 points from [[Budget#^sales-q3]]\n"
    );
    assert_eq!(
        v.read("R.chart"),
        "type: bar\nsource: \"[[Budget#^sales-q3]]\"\nx: month\ny:\n  - field: Revenue\ntitle: Revenue\n"
    );
    // refused for its source too, and an update of nothing is a usage error
    let before = v.read("R.chart");
    let err = v.fail(&[
        "chart:update",
        "path=R",
        &spec(r#"{"source":"[[Budget#^nope]]"}"#),
    ]);
    assert!(err.contains("No table `^nope` in Budget"), "{err}");
    assert_eq!(
        v.run(&["chart:update", "path=R", &spec("{}")]).code,
        EXIT_USAGE
    );
    assert_eq!(v.read("R.chart"), before);
    let out = v.ok(&["chart:update", "path=R", &spec(r#"{"title":null}"#)]);
    assert!(out.starts_with("Updated title in R.chart"), "{out}");
    assert!(!v.read("R.chart").contains("title"));
    assert!(v
        .fail(&["chart:update", "path=Nope", &spec("{}")])
        .contains("file not found: Nope.chart"));
}

#[test]
fn read_prints_the_spec_and_with_json_its_path_and_source() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=R", &spec(OVER_TABLE)]);
    v.write("R.chart", &format!("{}colour: red\n", v.read("R.chart")));
    let text: Value = serde_json::from_str(&v.ok(&["chart:read", "path=R"])).unwrap();
    assert_eq!(text["type"], "line");
    assert_eq!(
        text["colour"], "red",
        "unknown keys are printed as they are"
    );
    let j = v.json(&["chart:read", "path=R", "format=json"]);
    assert_eq!(j["path"], "R.chart");
    assert_eq!(j["spec"], text);
    assert_eq!(
        j["source"],
        json!({"link": "[[Budget#^sales-q3]]", "kind": "table", "path": "Budget.md"})
    );
    // read takes the file as it is, problems included
    v.write("Broken.chart", "type: donut\nsource: \"[[Nowhere#^x]]\"\n");
    let j = v.json(&["chart:read", "path=Broken", "format=json"]);
    assert_eq!(
        j["source"],
        json!({"link": "[[Nowhere#^x]]", "kind": "table", "path": null})
    );
    v.write("NotYaml.chart", "- a\n");
    assert!(v.fail(&["chart:read", "path=NotYaml"]).contains("mapping"));
}

#[test]
fn data_prints_the_drawn_table_the_source_rows_and_the_warnings() {
    let v = Vault::new();
    let created = v.ok(&[
        "chart:create",
        "path=C",
        &spec(r#"{"type":"bar","source":"[[Budget#^sales-q3]]","x":"month","y":[{"field":"cost"}],"columns":{"cost":"number"}}"#),
    ]);
    assert_eq!(
        created,
        "Created C.chart: bar chart, 1 series, 3 points from [[Budget#^sales-q3]]\nwarning: row 2, cost: \"n/a\" is not a number; left out\n"
    );
    let out = v.ok(&["chart:data", "path=C"]);
    assert_eq!(
        out,
        "C.chart: bar chart, 1 series, 3 points from [[Budget#^sales-q3]]\nsource: a note's table in Budget.md\ncolumns: month (date), unit_price (number), Revenue (number), cost (number)\n\nmonth       cost\n2026-01-01  400\n2026-02-01\n2026-03-01  500\n\nwarning: row 2, cost: \"n/a\" is not a number; left out\n"
    );
    let j = v.json(&["chart:data", "path=C", "format=json", "limit=1"]);
    assert_eq!(j["rows"], json!([["2026-01-01", 400]]));
    assert_eq!(j["total"], 3);
    assert_eq!(
        j["warnings"],
        json!(["row 2, cost: \"n/a\" is not a number; left out"])
    );
    assert_eq!(j["x"], json!({"name": "month", "type": "date"}));
    let raw = v.json(&["chart:data", "path=C", "format=json", "raw"]);
    assert_eq!(
        raw["header"],
        json!(["month", "unit_price", "Revenue", "cost"])
    );
    assert_eq!(raw["rows"][1], json!(["2026-02-01", 4, 900, null]));
    assert!(raw.get("series").is_none());
    let text = v.ok(&["chart:data", "path=C", "limit=2"]);
    assert!(text.contains("(2 of 3 rows)"), "{text}");
    assert_eq!(v.run(&["chart:data", "path=C", "limit=0"]).code, EXIT_USAGE);
}

#[test]
fn a_column_named_with_an_underscore_is_named_as_written() {
    let v = Vault::new();
    v.ok(&[
        "chart:create",
        "path=P",
        &spec(r#"{"type":"scatter","source":"[[Budget#^sales-q3]]","x":"unit_price","y":[{"field":"Revenue"}]}"#),
    ]);
    let j = v.json(&["chart:data", "path=P", "format=json"]);
    assert_eq!(j["header"], json!(["unit_price", "Revenue"]));
    assert_eq!(
        j["columns"][1],
        json!({"name": "unit_price", "type": "number"})
    );
    assert_eq!(j["rows"][0], json!([3, 1200]));
    // the name the message lists is the one a key takes
    let err = v.fail(&[
        "chart:create",
        "path=Q",
        &spec(r#"{"type":"bar","source":"[[Budget#^sales-q3]]","x":"unitprice","y":[{"field":"Revenue"}]}"#),
    ]);
    assert!(
        err.contains("columns: month, unit_price, Revenue, cost"),
        "{err}"
    );
}

#[test]
fn switched_off_every_command_says_so_and_writes_nothing() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=R", &spec(OVER_TABLE)]);
    std::fs::write(
        v.data.path().join("config"),
        "features.charts.enabled = false\n",
    )
    .unwrap();
    for line in [
        &["chart:create", "path=Z", &spec(OVER_TABLE)][..],
        &["chart:update", "path=R", &spec(r#"{"title":"T"}"#)],
        &["chart:read", "path=R"],
        &["chart:data", "path=R"],
        &["chart:preview", "path=R"],
        &["chart:export", "path=R"],
    ] {
        let err = v.fail(line);
        assert!(err.contains("the charts feature is turned off"), "{err}");
    }
    assert!(!v.path("Z.chart").exists());
}

// ---------- the writes ----------

/// Runs `line` while another program saves `text` at `rel`, after the command validated and right
/// before it commits its write.
fn run_while_saving(v: &Vault, rel: &str, text: &'static str, line: &[&str]) -> Outcome {
    let path = v.vault.path().canonicalize().unwrap().join(rel);
    let out = crate::cli::testkit::while_another_program_saves(path, text, || v.run(line));
    let left = std::fs::read_dir(v.vault.path()).unwrap();
    assert!(
        !left
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".~")),
        "no temporary file is left"
    );
    out
}

#[test]
fn create_never_replaces_a_file_that_appears_while_it_validates() {
    let v = Vault::new();
    let line = ["chart:create", "path=R", &spec(OVER_TABLE)];
    let o = run_while_saving(&v, "R.chart", "theirs\n", &line);
    assert_eq!(o.code, EXIT_FAIL, "{}", o.stdout);
    assert!(
        o.stderr
            .contains("R.chart already exists; chart:update changes it"),
        "{}",
        o.stderr
    );
    assert_eq!(v.read("R.chart"), "theirs\n");
}

#[test]
fn update_never_replaces_an_edit_saved_while_it_validates() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=R", &spec(OVER_TABLE)]);
    let line = ["chart:update", "path=R", &spec(r#"{"title":"T"}"#)];
    let o = run_while_saving(&v, "R.chart", "type: bar\n", &line);
    assert_eq!(o.code, EXIT_FAIL, "{}", o.stdout);
    assert!(
        o.stderr
            .contains("R.chart changed on disk while the command ran; run it again"),
        "{}",
        o.stderr
    );
    assert_eq!(v.read("R.chart"), "type: bar\n");
}

#[test]
fn update_says_what_a_rewrite_does_not_keep() {
    let v = Vault::new();
    let plain = "type: bar\nsource: \"[[Budget#^sales-q3]]\"\nx: month\ny:\n  - field: Revenue\ntitle: \"a # b\"\n";
    v.write("P.chart", plain);
    v.write("C.chart", &format!("# by hand\n{plain}"));
    v.write("D.chart", &format!("{plain}---\nmore: 1\n"));
    for (chart, warning) in [
        ("P", None),
        ("C", Some("warning: the comments of the file are not kept")),
        (
            "D",
            Some("warning: the second YAML document of the file is not kept"),
        ),
    ] {
        for flags in [&["check"][..], &[]] {
            let path = format!("path={chart}");
            let mut line = vec!["chart:update", &path, r#"spec={"stack":true}"#];
            line.extend(flags);
            let out = v.ok(&line);
            assert_eq!(
                out.lines().find(|l| l.starts_with("warning")),
                warning,
                "{chart} {flags:?}"
            );
        }
    }
}

#[test]
fn a_chart_or_base_above_the_read_limit_is_refused_unread() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=B", &spec(OVER_BASE)]);
    for big in ["Big.chart", "Projects.base"] {
        std::fs::File::create(v.path(big))
            .unwrap()
            .set_len(crate::code_files::max_read_bytes() + 1)
            .unwrap();
    }
    for chart in ["path=Big", "path=B"] {
        let err = v.fail(&["chart:data", chart]);
        assert!(err.contains("too large"), "{chart}: {err}");
    }
}

// ---------- the rules of the data ----------

/// A vault with the note `T.md` whose table `^t` is `table`, and a chart over it.
fn over(table: &str, chart: &str) -> Vault {
    let v = Vault::new();
    v.write("T.md", &format!("{table}\n\n^t\n"));
    v.write("C.chart", &format!("source: \"[[T#^t]]\"\n{chart}"));
    v
}

#[test]
fn a_cell_with_a_lone_mark_is_never_another_number() {
    let v = over(
        "| m | unit\\_price | w |\n| --- | --- | --- |\n| a | 10~20 | **12** |\n| b | 2*3 | 1 |\n| c | 5* | 2 |\n| d | ~8 | 3 |",
        "type: bar\nx: m\ny:\n  - field: w\n",
    );
    let raw = v.json(&["chart:data", "path=C", "format=json", "raw"]);
    assert_eq!(
        raw["columns"][1],
        json!({"name": "unit_price", "type": "text"})
    );
    assert_eq!(
        raw["rows"],
        json!([
            ["a", "10~20", 12],
            ["b", "2*3", 1],
            ["c", "5*", 2],
            ["d", "~8", 3]
        ])
    );
    v.ok(&[
        "chart:update",
        "path=C",
        r#"spec={"y":[{"field":"unit_price"}],"columns":{"unit_price":"number"}}"#,
    ]);
    let out = v.ok(&["chart:data", "path=C"]);
    assert!(
        out.contains("warning: row 1, unit_price: \"10~20\" is not a number; left out"),
        "{out}"
    );
}

const REGIONS: &str = "| month | region | revenue | cost |\n| --- | --- | --- | --- |\n| Jan | north | 10 | |\n| Jan | south | 5 | 1 |\n| Feb | north | 7 | 2 |\n| Feb | south | 3 | 1 |";

#[test]
fn a_group_without_an_aggregate_shares_the_rows_of_an_x() {
    let chart = "type: bar\nx: month\ngroup: region\nstack: true\ny:\n  - field: revenue\n";
    let rows = |table: &str| {
        let v = over(table, chart);
        v.json(&["chart:data", "path=C", "format=json"])["rows"].clone()
    };
    assert_eq!(rows(REGIONS), json!([["Jan", 10, 5], ["Feb", 7, 3]]));
    // the same x and the same group twice are two rows; the other group fills the first
    assert_eq!(
        rows(&REGIONS.replace("| Jan | south |", "| Jan | north | 4 | |\n| Jan | south |")),
        json!([["Jan", 10, 5], ["Jan", 4, null], ["Feb", 7, 3]])
    );
}

/// The values of one source row stay in one drawn row: a blank cell is not filled by a later row.
#[test]
fn a_blank_cell_of_a_group_is_not_filled_by_the_next_row() {
    let v = over(
        &REGIONS.replace(
            "| Jan | south |",
            "| Jan | north | 4 | 9 |\n| Jan | south |",
        ),
        "type: bar\nx: month\ngroup: region\ny:\n  - field: revenue\n  - field: cost\nlimit: 2\n",
    );
    assert_eq!(
        v.json(&["chart:data", "path=C", "format=json"])["rows"],
        json!([["Jan", 10, 5, null, 1], ["Jan", 4, null, 9, null]])
    );
}

#[test]
fn a_group_with_too_many_values_is_a_problem_of_the_group() {
    let table = |n: usize| {
        let rows: Vec<String> = (0..n).map(|i| format!("| a | k{i} | 1 |")).collect();
        format!("| m | k | v |\n| --- | --- | --- |\n{}", rows.join("\n"))
    };
    let chart = "type: bar\nx: m\ngroup: k\ny:\n  - field: v\n";
    let v = over(&table(50), chart);
    v.ok(&["chart:data", "path=C"]);
    let v = over(&table(51), chart);
    let err = v.fail(&["chart:data", "path=C"]);
    assert!(
        err.contains("group: \"k\" has 51 values, so 51 series; a chart draws at most 50"),
        "{err}"
    );
    // with other problems in the file it is listed too, and two series per value count twice
    let v = over(
        &table(26),
        "type: bar\nx: m\ngroup: k\nlimit: 0\ny:\n  - field: v\n    aggregate: sum\n  - field: v\n    aggregate: max\n",
    );
    let err = v.fail(&["chart:data", "path=C"]);
    assert!(
        err.contains("limit: 0") && err.contains("group: \"k\" has 26 values, so 52 series"),
        "{err}"
    );
}

#[test]
fn two_series_of_one_field_have_two_names() {
    let v = over(
        REGIONS,
        "type: bar\nx: month\ny:\n  - field: revenue\n    aggregate: sum\n  - field: revenue\n    aggregate: count\n  - field: revenue\n    aggregate: sum\n",
    );
    let d = v.json(&["chart:data", "path=C", "format=json"]);
    assert_eq!(
        d["header"],
        json!([
            "month",
            "revenue (sum)",
            "revenue (count)",
            "revenue (sum) 2"
        ])
    );
    assert_eq!(
        d["warnings"],
        json!([
            "two series are named \"revenue (sum)\"; the one at 3 is named \"revenue (sum) 2\""
        ])
    );
    let err = v.fail(&[
        "chart:update",
        "path=C",
        &spec(r#"{"sort":"-revenue"}"#),
        "check",
    ]);
    assert!(
        err.contains("sort: \"revenue\" is the field of 3 series, so it names no one order; give x or -x, or draw the field once"),
        "{err}"
    );
}

#[test]
fn one_moment_written_two_ways_is_one_bucket() {
    let v = over(
        "| d | v |\n| --- | --- |\n| 2026-01-01 | 1 |\n| 2026-01-01 00:00 | 2 |\n| 2026-01-01 00:01 | 4 |",
        "type: line\nx: d\ny:\n  - field: v\n    aggregate: sum\n",
    );
    assert_eq!(
        v.json(&["chart:data", "path=C", "format=json"])["rows"],
        json!([["2026-01-01", 3], ["2026-01-01T00:01:00", 4]])
    );
}

#[test]
fn a_generated_name_never_takes_a_written_one() {
    let v = over(
        "| | column 1 | b |\n| --- | --- | --- |\n| 1 | 2 | 3 |",
        "type: bar\nx: b\ny:\n  - field: column 1\n",
    );
    let d = v.json(&["chart:data", "path=C", "format=json", "raw"]);
    assert_eq!(d["header"], json!(["column 1 2", "column 1", "b"]));
    assert_eq!(
        v.json(&["chart:data", "path=C", "format=json"])["rows"],
        json!([[3, 2]])
    );
}

#[test]
fn an_id_in_code_is_no_block() {
    let v = Vault::new();
    v.write(
        "Code.md",
        "```\nx ^t\n```\n\n%%\ny ^t\n%%\n\n- item ^Item\n",
    );
    let message = |id: &str| {
        let s = OVER_TABLE.replace("Budget#^sales-q3", &format!("Code#^{id}"));
        v.fail(&["chart:create", "path=X", &spec(&s), "check"])
    };
    assert!(message("t").contains("No table `^t` in Code"));
    assert!(message("item").contains("`^item` in Code is not on a table"));
}

#[test]
fn only_the_warnings_of_the_columns_a_chart_names_are_printed() {
    let v = Vault::new();
    v.write(
        "F.base",
        "filters:\n  and:\n    - file.inFolder(\"Projects\")\nformulas:\n  bad: nope(1)\nviews:\n  - type: table\n    name: V\n    order:\n      - status\n      - hours\n      - formula.bad\n",
    );
    let s = spec(r#"{"type":"bar","source":"[[F.base#V]]","x":"status","y":[{"field":"hours"}]}"#);
    let created = v.ok(&["chart:create", "path=F", &s]);
    assert!(!created.contains("warning"), "{created}");
    assert!(!v.ok(&["chart:data", "path=F"]).contains("warning"));
    assert!(v
        .ok(&["chart:data", "path=F", "raw"])
        .contains("warning: Projects/A.md, formula.bad: "));
}

/// A text property of a base stays text unless `columns:` says it is a number.
#[test]
fn a_column_type_override_reads_the_text_of_a_base() {
    let v = Vault::new();
    v.write(
        "Projects/A.md",
        "---\nstatus: open\nhours: \"1,200\"\n---\n",
    );
    v.write("Projects/B.md", "---\nstatus: done\nhours: \"soon\"\n---\n");
    let s = OVER_BASE.replace("\"x\"", "\"columns\":{\"hours\":\"number\"},\"x\"");
    let out = v.ok(&["chart:create", "path=H", &spec(&s)]);
    assert!(
        out.contains("warning: Projects/B.md, hours: \"soon\" is not a number; left out"),
        "{out}"
    );
    assert_eq!(
        v.json(&["chart:data", "path=H", "format=json"])["rows"],
        json!([["open", 1205], ["done", null]])
    );
}

#[test]
fn a_scatter_takes_a_date_x() {
    let v = Vault::new();
    let s = OVER_TABLE.replace("line", "scatter");
    v.ok(&["chart:create", "path=S", &spec(&s)]);
    let d = v.json(&["chart:data", "path=S", "format=json"]);
    assert_eq!(d["x"], json!({"name": "month", "type": "date"}));
    assert_eq!(d["total"], 3);
}

#[test]
fn text_sorts_without_regard_to_case_and_false_before_true() {
    let xs = |cells: &str| {
        let rows: Vec<String> = cells.split(' ').map(|c| format!("| {c} | 1 |")).collect();
        let v = over(
            &format!("| m | v |\n| --- | --- |\n{}", rows.join("\n")),
            "type: bar\nx: m\nsort: x\ny:\n  - field: v\n",
        );
        let d = v.json(&["chart:data", "path=C", "format=json"]);
        let rows = d["rows"].as_array().unwrap().clone();
        json!(rows.iter().map(|r| r[0].clone()).collect::<Vec<_>>())
    };
    assert_eq!(xs("b Zoe a Bob B"), json!(["a", "B", "b", "Bob", "Zoe"]));
    assert_eq!(xs("true false true"), json!([false, true, true]));
}

// ---------- links and the rename ----------

#[test]
fn a_chart_is_in_the_backlinks_of_its_note_and_its_base() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=T", &spec(OVER_TABLE)]);
    v.ok(&["chart:create", "path=B", &spec(OVER_BASE)]);
    let index = v.index();
    let sources = |p: &str| -> Vec<String> {
        index
            .backlinks(p)
            .unwrap()
            .into_iter()
            .map(|b| b.source)
            .collect()
    };
    assert_eq!(sources("Budget.md"), ["T.chart"]);
    assert_eq!(sources("Projects.base"), ["B.chart"]);
}

/// A chart is not read as a note: a comment is no heading, a link in the title is no edge, a
/// `tags` key is no tag.
#[test]
fn only_the_source_of_a_chart_is_a_link() {
    let v = Vault::new();
    v.write("Other.md", "x\n");
    v.write(
        "T.chart",
        "# Heading\ntitle: see [[Other]] #tagged\ntags: [money]\nsource: \"[[Budget#^sales-q3]]\"\n",
    );
    let index = v.index();
    assert!(index.backlinks("Other.md").unwrap().is_empty());
    assert_eq!(index.backlinks("Budget.md").unwrap().len(), 1);
    let tags = v.ok(&["tags"]);
    assert!(
        !tags.contains("money") && !tags.contains("tagged"),
        "{tags}"
    );
}

/// A chart saved with a byte order mark (a Windows editor) keeps its first key, its backlink and its
/// place in a rename, which leaves the mark.
#[test]
fn a_chart_with_a_byte_order_mark_is_read_linked_and_renamed() {
    let v = Vault::new();
    v.write(
        "T.chart",
        "\u{feff}source: \"[[Budget#^sales-q3]]\"\ntype: bar\nx: month\ny:\n  - field: Revenue\n",
    );
    assert!(v
        .ok(&["chart:data", "path=T"])
        .contains("1 series, 3 points"));
    assert_eq!(v.index().backlinks("Budget.md").unwrap().len(), 1);
    rename(&v, Policy::default(), false, "Budget.md", "Plan.md");
    assert!(v
        .read("T.chart")
        .starts_with("\u{feff}source: \"[[Plan#^sales-q3]]\"\ntype: bar\n"));
}

/// A hand-written chart (an unquoted source) follows a rename after an update rewrote it.
#[test]
fn a_chart_rewritten_from_an_unquoted_source_still_follows_a_rename() {
    let v = Vault::new();
    v.write(
        "H.chart",
        "type: bar\nsource: [[Budget#^sales-q3]]\nx: month\ny:\n  - field: Revenue\n",
    );
    v.ok(&["chart:update", "path=H", &spec(r#"{"title":"T"}"#)]);
    rename(&v, Policy::default(), false, "Budget.md", "Plan.md");
    assert!(v
        .read("H.chart")
        .contains("source: \"[[Plan#^sales-q3]]\"\n"));
}

/// Renames `from` to `to` in the vault through `relocate`, under `policy` (the index too).
fn rename(v: &Vault, policy: Policy, switched: bool, from: &str, to: &str) {
    with_policy_for_test(policy.clone(), || {
        let index = v.index_under(policy, switched);
        let root = v.vault.path().canonicalize().unwrap();
        let p = plan(&root, &index, from, to, true).unwrap();
        apply(&p).unwrap();
    });
}

fn off(ids: &[&str]) -> Policy {
    Policy {
        features_off: ids.iter().map(|s| s.to_string()).collect(),
        ..Policy::default()
    }
}

#[test]
fn renaming_the_note_or_the_base_rewrites_the_source_with_the_feature_on_or_off() {
    for switched in [false, true] {
        for features_off in [&[][..], &["charts"], &["bases"], &["charts", "bases"]] {
            let v = Vault::new();
            v.ok(&["chart:create", "path=Charts/T", &spec(OVER_TABLE)]);
            v.ok(&["chart:create", "path=Charts/B", &spec(OVER_BASE)]);
            let table_before = v.read("Charts/T.chart");
            rename(
                &v,
                off(features_off),
                switched,
                "Budget.md",
                "Money/Budget 2026.md",
            );
            rename(
                &v,
                off(features_off),
                switched,
                "Projects.base",
                "Work/Projects list.base",
            );
            assert_eq!(
                v.read("Charts/T.chart"),
                table_before.replace("[[Budget#^sales-q3]]", "[[Budget 2026#^sales-q3]]"),
                "off: {features_off:?}"
            );
            assert!(
                v.read("Charts/B.chart")
                    .contains("source: \"[[Projects list.base#Open]]\""),
                "off: {features_off:?}: {}",
                v.read("Charts/B.chart")
            );
            // and the charts still draw
            v.ok(&["chart:data", "path=Charts/T"]);
            v.ok(&["chart:data", "path=Charts/B"]);
        }
    }
}

#[test]
fn a_moved_chart_keeps_reading_its_source() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=T", &spec(OVER_TABLE)]);
    let before = v.read("T.chart");
    rename(&v, Policy::default(), false, "T.chart", "Deep/Down/T.chart");
    assert_eq!(v.read("Deep/Down/T.chart"), before);
    let out = v.ok(&["chart:data", "path=Deep/Down/T"]);
    assert!(out.contains("3 points"), "{out}");
}

// ---------- chart_table, what the view asks ----------

/// `chart_table`'s answer for `path`, as it crosses to the web.
fn asked(v: &Vault, path: &str) -> Result<Value, String> {
    let index = std::sync::Arc::new(v.index());
    commands::table_of(&index, &clock(), path)
        .map(|t| serde_json::to_value(t).unwrap())
        .map_err(|e| e.to_string())
}

#[test]
fn chart_table_answers_the_drawn_table_the_look_and_the_warnings() {
    let v = Vault::new();
    let chart = json!({
        "type": "line", "source": "[[Budget#^sales-q3]]", "x": "month", "stack": true,
        "title": "Costs", "columns": {"cost": "number"}, "yLabel": "USD", "legend": false,
        "y": [{"field": "Revenue"}, {"field": "cost", "label": "Cost", "type": "bar", "axis": "right"}],
    });
    v.ok(&["chart:create", "path=R", &spec(&chart.to_string())]);
    assert_eq!(
        asked(&v, "R.chart").unwrap(),
        json!({
            "state": "ready",
            "look": {
                "type": "line", "stack": true, "title": "Costs",
                "xLabel": null, "yLabel": "USD", "legend": false,
            },
            "source": {"link": "[[Budget#^sales-q3]]", "kind": "table", "path": "Budget.md"},
            "columns": [
                {"name": "month", "type": "date"}, {"name": "unit_price", "type": "number"},
                {"name": "Revenue", "type": "number"}, {"name": "cost", "type": "number"},
            ],
            "x": {"name": "month", "type": "date"},
            "series": [
                {
                    "name": "Revenue", "field": "Revenue", "group": null, "aggregate": null,
                    "type": "line", "axis": "left",
                },
                {
                    "name": "Cost", "field": "cost", "group": null, "aggregate": null,
                    "type": "bar", "axis": "right",
                },
            ],
            "rows": [
                {"x": "2026-01-01", "values": [1200.0, 400.0]},
                {"x": "2026-02-01", "values": [900.0, null]},
                {"x": "2026-03-01", "values": [1500.0, 500.0]},
            ],
            "warnings": ["row 2, cost: \"n/a\" is not a number; left out"],
        })
    );
}

#[test]
fn chart_table_and_chart_data_print_the_same_table() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=T", &spec(OVER_TABLE)]);
    v.ok(&["chart:create", "path=B", &spec(OVER_BASE)]);
    for (chart, kind) in [("T.chart", "table"), ("B.chart", "base")] {
        let told = asked(&v, chart).unwrap();
        let printed = v.json(&["chart:data", &format!("path={chart}"), "format=json"]);
        assert_eq!(told["source"]["kind"], kind);
        for key in ["source", "columns", "x", "series"] {
            assert_eq!(told[key], printed[key], "{chart}: {key}");
        }
        let rows: Vec<Value> = told["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let mut row = vec![r["x"].clone()];
                // a wire value is a plain float (`2.0`), a printed one is written as its text (`2`)
                row.extend(
                    r["values"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|n| n.as_f64().map_or(Value::Null, table::number_json)),
                );
                Value::Array(row)
            })
            .collect();
        assert!(!rows.is_empty(), "{chart}");
        assert_eq!(Value::Array(rows), printed["rows"], "{chart}");
    }
}

#[test]
fn chart_table_lists_every_problem_and_a_file_that_does_not_read_is_one() {
    let v = Vault::new();
    v.write(
        "Bad.chart",
        "type: donut\nsource: \"[[Budget#^sales-q3]]\"\nx: when\ny:\n  - field: Revenue\n",
    );
    v.write("Broken.chart", "type: [bar\n");
    v.write("Empty.chart", "");
    v.write(
        "Gone.chart",
        "type: bar\nsource: \"[[Budget#^nope]]\"\nx: a\ny:\n  - field: b\n",
    );
    let keys = |path: &str| -> Vec<String> {
        let told = asked(&v, path).unwrap();
        assert_eq!(told["state"], "problems", "{path}: {told}");
        let list = told["problems"].as_array().unwrap();
        assert!(list
            .iter()
            .all(|p| !p["message"].as_str().unwrap().is_empty()));
        list.iter()
            .map(|p| p["key"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(keys("Bad.chart"), ["type", "x"]);
    assert_eq!(keys("Broken.chart"), ["file"]);
    assert_eq!(keys("Empty.chart"), ["file"]);
    assert_eq!(keys("Gone.chart"), ["source"]);
}

#[test]
fn chart_table_refuses_what_is_no_chart_of_the_vault() {
    let v = Vault::new();
    for (path, said) in [
        ("Budget.md", "is not a .chart file"),
        ("None.chart", "Not found: None.chart"),
        ("../R.chart", "Invalid path"),
        (".obsidian/R.chart", "Invalid path"),
    ] {
        let err = asked(&v, path).unwrap_err();
        assert!(err.contains(said), "{path}: {err}");
    }
}

#[test]
fn a_chart_draws_at_most_max_rows_counted_after_its_limit() {
    let v = Vault::new();
    let table = |rows: usize| {
        let body: String = (0..rows)
            .map(|i| format!("| {} | {i} |\n", i % 7))
            .collect();
        format!("| a | n |\n| --- | --- |\n{body}\n^big\n")
    };
    let chart = "type: line\nsource: \"[[Big#^big]]\"\nx: a\ny:\n  - field: n\n";
    v.write("R.chart", chart);
    v.write("Limited.chart", &format!("{chart}limit: 10\n"));
    v.write("Combined.chart", &format!("{chart}    aggregate: sum\n"));
    v.write("Big.md", &table(series::MAX_ROWS));
    let rows = |path: &str| asked(&v, path).unwrap()["rows"].as_array().unwrap().len();
    assert_eq!(rows("R.chart"), series::MAX_ROWS);
    v.write("Big.md", &table(series::MAX_ROWS + 1));
    let told = asked(&v, "R.chart").unwrap();
    assert_eq!(told["problems"][0]["key"], "limit", "{told}");
    let said = "the chart has 10001 points; a chart draws at most 10000: set a limit, or an aggregate to combine the rows of one a";
    assert_eq!(told["problems"][0]["message"], said);
    // the command line says the same
    assert!(v.fail(&["chart:data", "path=R"]).contains(said));
    assert_eq!(rows("Limited.chart"), 10);
    assert_eq!(rows("Combined.chart"), 7);
    // the source's own rows are still read, which is how an aggregate or a limit is chosen
    let raw = v.ok(&["chart:data", "path=R", "raw", "limit=3"]);
    assert!(raw.contains("(3 of 10001 rows)\n"), "{raw}");
    assert!(
        raw.starts_with("R.chart: line chart from [[Big#^big]]\n"),
        "{raw}"
    );
    assert!(raw.contains(&format!("warning: limit: {said}\n")), "{raw}");
    let raw = v.json(&["chart:data", "path=R", "raw", "limit=3", "format=json"]);
    assert_eq!(raw["rows"].as_array().unwrap().len(), 3);
    assert_eq!(raw["total"], json!(10001));
    // a wrong column is still refused
    v.write("Bad.chart", &chart.replace("field: n", "field: m"));
    assert!(v
        .fail(&["chart:data", "path=Bad", "raw"])
        .contains("y[0].field: no column \"m\""));
}

/// The boundary of the spec's "Design rules": only the glue knows Tauri.
#[test]
fn only_the_glue_of_the_feature_names_tauri() {
    let glue = ["mod.rs", "commands.rs", "bindings.rs", "tests.rs"];
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../features/charts/rust");
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if glue.contains(&name.as_str()) {
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).unwrap();
        let code = text.lines().filter(|l| !l.trim_start().starts_with("//"));
        let named: Vec<&str> = code.filter(|l| l.contains("tauri")).collect();
        assert!(named.is_empty(), "{name}: {named:?}");
    }
}

// ---------- the images ----------

const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"/>";

#[test]
fn an_image_needs_a_chart_that_draws_then_the_running_app() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=Rev", &spec(OVER_TABLE)]);
    for line in [
        &["chart:preview", "path=Rev"][..],
        &["chart:preview", "path=Rev", "format=svg"],
        &["chart:preview", "path=Rev", "scale=2"],
        &["chart:export", "path=Rev.chart", "format=png"],
        &["chart:export", "path=Rev", "overwrite"],
    ] {
        let o = v.run(line);
        assert_eq!(o.code, EXIT_NOT_RUNNING, "{line:?}: {}", o.stderr);
        assert!(o.stderr.contains("Writer is not running"), "{}", o.stderr);
    }
    // what is wrong is told before the app is looked for
    for bad in [
        &["chart:preview", "path=Rev", "format=gif"][..],
        &["chart:preview", "path=Rev", "scale=big"],
        &["chart:export", "path=Rev", "scale=2"],
        &["chart:preview", "path=Rev", "overwrite"],
    ] {
        assert_eq!(v.run(bad).code, EXIT_USAGE, "{bad:?}");
    }
    v.write("Bad.chart", "type: bars\nsource: \"[[Budget#^nope]]\"\n");
    for command in ["chart:preview", "chart:export"] {
        let err = v.fail(&[command, "path=Bad"]);
        for problem in ["type: ", "x: missing", "y: missing", "No table `^nope`"] {
            assert!(err.contains(problem), "{command}: {err}");
        }
        assert!(v.fail(&[command, "path=None"]).contains("file not found"));
    }
}

/// Replacing an image asks where the agent's backend asks, as every other `overwrite` does.
#[test]
fn an_export_that_replaces_asks() {
    let export = cli::COMMANDS
        .iter()
        .find(|c| c.name == "chart:export")
        .unwrap();
    assert_eq!(export.asks_when, ["overwrite"]);
}

/// The socket command `name` against a window that answers `answer`.
fn window(
    v: &Vault,
    name: &str,
    answer: Value,
    args: Value,
) -> (Result<Value, IpcError>, Vec<Value>) {
    let root = v.vault.path();
    render_testkit::run(
        super::ipc::COMMANDS,
        name,
        "charts:render",
        root,
        answer,
        args,
    )
}

#[test]
fn export_writes_beside_the_chart_and_replaces_a_file_only_with_overwrite() {
    let v = Vault::new();
    v.write("Charts/Rev.CHART", "type: bar\n");
    let svg = json!({"format": "svg", "data": SVG});
    let args = json!({"path": "Charts/Rev.CHART"});
    let (out, asked) = window(&v, "charts:export", svg.clone(), args.clone());
    assert_eq!(out.unwrap(), json!({"path": "Charts/Rev.svg"}));
    assert_eq!(v.read("Charts/Rev.svg"), SVG);
    assert_eq!(asked[0]["format"], "svg");
    assert!(asked[0]["path"]
        .as_str()
        .unwrap()
        .ends_with("Charts/Rev.CHART"));

    // a drawing of the same name may own the image: it is kept, and the window is not asked
    v.write("Charts/Rev.svg", "mine");
    let (out, asked) = window(&v, "charts:export", svg.clone(), args);
    let err = out.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidPath);
    assert!(
        err.message.contains("Charts/Rev.svg already exists"),
        "{err}"
    );
    assert!(asked.is_empty());
    assert_eq!(v.read("Charts/Rev.svg"), "mine");
    let args = json!({"path": "Charts/Rev.CHART", "overwrite": true});
    let (out, _) = window(&v, "charts:export", svg, args);
    assert_eq!(out.unwrap(), json!({"path": "Charts/Rev.svg"}));
    assert_eq!(v.read("Charts/Rev.svg"), SVG);

    let png = json!({"path": "Charts/Rev.CHART", "format": "png"});
    let (out, _) = window(&v, "charts:export", render_testkit::png_answer(), png);
    assert_eq!(out.unwrap(), json!({"path": "Charts/Rev.png"}));
    assert!(std::fs::read(v.path("Charts/Rev.png"))
        .unwrap()
        .starts_with(b"\x89PNG"));
}

/// The window hands `chart_table` the path it was asked to draw, absolute and with its links
/// resolved, also in a vault opened through a link.
#[cfg(unix)]
#[test]
fn chart_table_takes_the_path_the_window_is_asked_for() {
    let v = Vault::new();
    v.ok(&["chart:create", "path=Rev", &spec(OVER_TABLE)]);
    let args = json!({"path": "Rev.chart"});
    let (_, payloads) = window(&v, "charts:preview", render_testkit::png_answer(), args);
    let path = payloads[0]["path"].as_str().unwrap();
    assert!(path.starts_with('/'));
    assert_eq!(asked(&v, path).unwrap()["state"], "ready");

    let elsewhere = TempDir::new().unwrap();
    let link = elsewhere.path().join("vault");
    std::os::unix::fs::symlink(v.vault.path(), &link).unwrap();
    let index = Index::open_for_cli(&link, Some(v.data.path())).unwrap();
    let table = commands::table_of(&std::sync::Arc::new(index), &clock(), path).unwrap();
    assert_eq!(serde_json::to_value(table).unwrap()["state"], "ready");
}

#[test]
fn preview_writes_a_png_outside_the_vault() {
    let v = Vault::new();
    v.write("Rev.chart", "type: bar\n");
    let args = json!({"path": "Rev.chart", "scale": 2});
    let (out, asked) = window(&v, "charts:preview", render_testkit::png_answer(), args);
    let path = PathBuf::from(out.unwrap()["path"].as_str().unwrap());
    assert!(path.starts_with(std::env::temp_dir().join(crate::previews::FOLDER)));
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("Rev-") && name.ends_with(".png"), "{name}");
    assert_eq!(
        (&asked[0]["format"], &asked[0]["scale"]),
        (&json!("png"), &json!(2.0))
    );
    assert!(!v.path("Rev.png").exists());
    let _ = std::fs::remove_file(path);
}

#[test]
fn an_image_is_only_of_a_chart_of_the_vault_and_only_what_it_claims() {
    let v = Vault::new();
    v.write("Rev.chart", "type: bar\n");
    for name in ["charts:export", "charts:preview"] {
        for bad in [
            json!({"path": "../Rev.chart"}),
            json!({"path": "None.chart"}),
            json!({"path": "Budget.md"}),
            json!({"path": "Rev.chart", "format": "gif"}),
            json!({"path": "Rev.chart", "format": "png", "scale": 9}),
            json!({"path": "Rev.chart", "format": "svg", "scale": 2}),
            json!({"path": "Rev.chart", "extra": 1}),
        ] {
            let (out, asked) = window(&v, name, render_testkit::png_answer(), bad.clone());
            assert!(out.is_err() && asked.is_empty(), "{name} {bad}");
        }
        let html = json!({"data": "<html>"});
        let (out, _) = window(
            &v,
            name,
            html,
            json!({"path": "Rev.chart", "format": "svg"}),
        );
        assert_eq!(out.unwrap_err().code, ErrorCode::Internal);
    }
    assert!(!v.path("Rev.svg").exists());
}

// ---------- the Tauri commands ----------

mod ipc {
    use super::*;
    use crate::features::fail_for_test;
    use crate::features::ipc_tests::request;
    use crate::features::lifecycle_tests::{app_keeping, open_vault, write_switch};
    use tauri::test::{get_ipc_response, MockRuntime};
    use tauri::{App, Manager, WebviewWindowBuilder};

    fn app() -> (App<MockRuntime>, TempDir) {
        app_keeping(vec![&Charts])
    }

    /// `chart_table` called from the window `label`.
    fn ask(app: &App<MockRuntime>, label: &str) -> Result<Value, String> {
        call(app, label, "chart_table", json!({"path": "R.chart"}))
    }

    fn call(
        app: &App<MockRuntime>,
        label: &str,
        command: &str,
        args: Value,
    ) -> Result<Value, String> {
        let w = app.get_webview_window(label).unwrap_or_else(|| {
            WebviewWindowBuilder::new(app, label, Default::default())
                .build()
                .unwrap()
        });
        get_ipc_response(&w, request(&format!("plugin:charts|{command}"), args))
            .map(|b| b.deserialize().unwrap())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn the_command_is_allowed_from_main_and_workspace_windows_and_nowhere_else() {
        let (app, _dir) = app();
        for label in ["main", "w-1"] {
            // it ran: with no vault open it says so instead of answering an empty chart
            let err = ask(&app, label).unwrap_err();
            assert!(err.contains("No workspace is open"), "{label}: {err}");
            let err = call(&app, label, "chart_new", json!({"folder": ""})).unwrap_err();
            assert!(err.contains("No workspace is open"), "{label}: {err}");
        }
        let err = ask(&app, "stranger").unwrap_err();
        assert!(err.contains("not allowed"), "{err}");
    }

    #[test]
    fn a_new_chart_takes_the_first_free_name_and_lists_what_to_give() {
        let (app, _dir) = app();
        let v = Vault::new();
        open_vault(&app, v.vault.path());
        let new = |folder: &str| {
            let made = call(&app, "main", "chart_new", json!({"folder": folder}));
            made.map(|rel| rel.as_str().unwrap().to_string())
        };
        assert_eq!(new("").unwrap(), "Chart.chart");
        assert_eq!(new("").unwrap(), "Chart 2.chart");
        assert_eq!(new("Projects/").unwrap(), "Projects/Chart.chart");
        assert_eq!(v.read("Chart.chart"), "type: bar\n");
        let answer = asked(&v, "Chart.chart").unwrap();
        let problems = answer["problems"].as_array().unwrap();
        let keys: Vec<&str> = problems
            .iter()
            .map(|p| p["key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, ["source", "x", "y"]);
        assert!(new("Nowhere").unwrap_err().contains("Nowhere"));
    }

    #[test]
    fn switched_off_or_failed_the_command_is_unavailable_and_back_on_it_runs() {
        let (app, _dir) = app();
        let unavailable = |why: &str| {
            let err = ask(&app, "main").unwrap_err();
            assert!(err.contains("Feature unavailable: charts"), "{why}: {err}");
        };
        write_switch(app.handle(), "charts", false);
        unavailable("off");
        write_switch(app.handle(), "charts", true);
        let err = ask(&app, "main").unwrap_err();
        assert!(err.contains("No workspace is open"), "{err}");
        fail_for_test(app.handle(), "charts");
        unavailable("failed");
    }
}
