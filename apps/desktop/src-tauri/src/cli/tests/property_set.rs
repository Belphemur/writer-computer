//! `property:set` writes every property type Writer has, through the CLI grammar and through the
//! MCP `tools/call` path (string arguments), and `property:read` gives back what was set. Every
//! scenario runs both ways ([`Via`]).

use super::T;
use crate::index::patch;
use crate::property_types::PropertyType;
use serde_json::{json, Value};

/// How a call reaches the command.
#[derive(Clone, Copy, Debug)]
enum Via {
    Cli,
    Mcp,
}

const VIAS: [Via; 2] = [Via::Cli, Via::Mcp];

/// `tools/call` of the agent's MCP server: `(isError, text)`.
fn mcp(t: &T, tool: &str, arguments: Value) -> (bool, String) {
    let r = mcp_request(
        t,
        "tools/call",
        json!({"name": tool, "arguments": arguments}),
    );
    (
        r["isError"] == true,
        r["content"][0]["text"].as_str().unwrap().to_string(),
    )
}

/// One request to the agent's MCP server: its `result`.
fn mcp_request(t: &T, method: &str, params: Value) -> Value {
    let env = t.env(false);
    let vault = t.vault.path().canonicalize().unwrap();
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let mut out = Vec::new();
    crate::cli::mcp::serve(
        &mut std::io::Cursor::new(format!("{msg}\n").into_bytes()),
        &mut out,
        t.vault.path(),
        &env,
        &vault.to_string_lossy(),
        crate::cli::mcp::MAX_MESSAGE_BYTES,
    )
    .unwrap();
    let r: Value = serde_json::from_str(String::from_utf8(out).unwrap().trim()).unwrap();
    assert!(r.get("error").is_none(), "{r}");
    r["result"].clone()
}

/// `property:set` on `path`: the answer, or the error text.
fn set_on(
    t: &T,
    via: Via,
    path: &str,
    name: &str,
    value: &str,
    ty: Option<&str>,
) -> Result<String, String> {
    match via {
        Via::Cli => {
            let (p, n, v) = (
                format!("path={path}"),
                format!("name={name}"),
                format!("value={value}"),
            );
            let ty = ty.map(|ty| format!("type={ty}"));
            let mut line = vec!["property:set", p.as_str(), n.as_str(), v.as_str()];
            line.extend(ty.as_deref());
            let o = t.run(&line);
            if o.code == 0 {
                Ok(o.stdout)
            } else {
                Err(o.stderr)
            }
        }
        Via::Mcp => {
            let mut args = json!({"path": path, "name": name, "value": value});
            if let Some(ty) = ty {
                args["type"] = json!(ty);
            }
            match mcp(t, "property_set", args) {
                (false, text) => Ok(format!("{}\n", text.trim_end())),
                (true, text) => Err(text),
            }
        }
    }
}

fn set(t: &T, via: Via, value: &str, ty: Option<&str>) -> Result<String, String> {
    set_on(t, via, "N.md", "p", value, ty)
}

fn note(fm: &str) -> String {
    if fm.is_empty() {
        "# N\n".into()
    } else {
        format!("---\n{fm}---\n# N\n")
    }
}

fn held(t: &T, rel: &str, name: &str) -> patch::NoteProperty {
    patch::read_property(&t.read(rel), name).unwrap().unwrap()
}

// ---------------------------------------------------------------------------
// The reported bug
// ---------------------------------------------------------------------------

/// A list-of-links property set on a note that lacks it, in a vault where that property is a
/// list elsewhere, was written as one text string.
#[test]
fn a_new_list_of_links_follows_the_vault_type() {
    for via in VIAS {
        let t = T::new();
        t.write(
            "Meetings/Kickoff.md",
            "---\nattendees:\n  - \"[[Ada]]\"\n  - \"[[Grace]]\"\n---\nbody\n",
        );
        t.write("Meetings/Review.md", "# Review\n");
        let out = set_on(
            &t,
            via,
            "Meetings/Review.md",
            "attendees",
            "[[Doe, John]], [[Ada]]",
            None,
        );
        assert_eq!(
            out.unwrap(),
            "Set attendees in Meetings/Review.md (list, 2 items)\n"
        );
        assert_eq!(
            t.read("Meetings/Review.md"),
            "---\nattendees:\n  - \"[[Doe, John]]\"\n  - \"[[Ada]]\"\n---\n# Review\n",
            "{via:?}"
        );
    }
}

/// The note the bug left behind (one text string) is repaired by the form the skill recommends,
/// a JSON array, and the answer says the shape changed.
#[test]
fn a_damaged_note_is_repaired_with_a_json_array() {
    for via in VIAS {
        let t = T::new();
        t.write(
            "Kickoff.md",
            "---\nattendees:\n  - \"[[Ada]]\"\n  - \"[[Grace]]\"\n---\nbody\n",
        );
        t.write(
            "Damaged.md",
            "---\nattendees: \"[[Doe, John]], [[Ada]]\"\n---\nbody\n",
        );
        let out = set_on(
            &t,
            via,
            "Damaged.md",
            "attendees",
            r#"["[[Doe, John]]","[[Ada]]"]"#,
            None,
        );
        assert_eq!(
            out.unwrap(),
            "Set attendees in Damaged.md (list, 2 items; was text, now list)\n",
            "{via:?}"
        );
        assert_eq!(
            t.read("Damaged.md"),
            "---\nattendees:\n  - \"[[Doe, John]]\"\n  - \"[[Ada]]\"\n---\nbody\n"
        );
    }
}

// ---------------------------------------------------------------------------
// Every property type
// ---------------------------------------------------------------------------

/// One type: the value given (a string, like every CLI and MCP argument), what the note holds
/// after the write (the lines of `p`), what `property:read` prints, the value type the patcher
/// reads, and a value of another type the note may already hold.
struct Row {
    ty: &'static str,
    value: &'static str,
    yaml: &'static str,
    read: &'static str,
    vtype: &'static str,
    other: &'static str,
}

const ROWS: &[Row] = &[
    Row {
        ty: "text",
        value: "hello, world",
        yaml: "p: hello, world\n",
        read: "hello, world\n",
        vtype: "text",
        other: "p: 3\n",
    },
    Row {
        ty: "multitext",
        value: "a, \"b, c\"",
        yaml: "p:\n  - a\n  - b, c\n",
        read: "a\nb, c\n",
        vtype: "list",
        other: "p: one\n",
    },
    Row {
        ty: "number",
        value: "42",
        yaml: "p: 42\n",
        read: "42\n",
        vtype: "number",
        other: "p: text\n",
    },
    Row {
        ty: "checkbox",
        value: "true",
        yaml: "p: true\n",
        read: "true\n",
        vtype: "bool",
        other: "p: 3\n",
    },
    Row {
        ty: "date",
        value: "2024-05-06",
        yaml: "p: 2024-05-06\n",
        read: "2024-05-06\n",
        vtype: "date",
        other: "p: x\n",
    },
    Row {
        ty: "datetime",
        value: "2024-05-06T10:30",
        yaml: "p: 2024-05-06T10:30\n",
        read: "2024-05-06T10:30\n",
        vtype: "datetime",
        other: "p: x\n",
    },
    Row {
        ty: "tags",
        value: "one, two/x",
        yaml: "p:\n  - one\n  - two/x\n",
        read: "one\ntwo/x\n",
        vtype: "list",
        other: "p: 3\n",
    },
    Row {
        ty: "aliases",
        value: "Al, Bo",
        yaml: "p:\n  - Al\n  - Bo\n",
        read: "Al\nBo\n",
        vtype: "list",
        other: "p: true\n",
    },
    Row {
        ty: "relationships",
        value: "[[Doe, John]]",
        yaml: "p: \"[[Doe, John]]\"\n",
        read: "[[Doe, John]]\n",
        vtype: "link",
        other: "p: 3\n",
    },
    Row {
        ty: "enum",
        value: "draft",
        yaml: "p: draft\n",
        read: "draft\n",
        vtype: "text",
        other: "p: 3\n",
    },
    Row {
        ty: "object",
        value: "{\"a\": 1, \"b\": \"x y\"}",
        yaml: "p:\n  a: 1\n  b: x y\n",
        read: "{\"a\":1,\"b\":\"x y\"}\n",
        vtype: "object",
        other: "p: x\n",
    },
    Row {
        ty: "url",
        value: "https://example.org/a",
        yaml: "p: https://example.org/a\n",
        read: "https://example.org/a\n",
        vtype: "text",
        other: "p: 3\n",
    },
];

/// A row for every type of the one registry: a new type without a row fails here.
#[test]
fn the_table_covers_every_property_type() {
    let names: Vec<&str> = PropertyType::ALL.iter().map(|t| t.wire_name()).collect();
    let rows: Vec<&str> = ROWS.iter().map(|r| r.ty).collect();
    assert_eq!(rows, names);
}

/// The note holds `r`'s value: the file, `property:read` and the value type the patcher reads.
fn assert_holds(t: &T, r: &Row, how: &str) {
    assert_eq!(t.read("N.md"), note(r.yaml), "{} {how}", r.ty);
    assert_eq!(
        t.ok(&["property:read", "path=N.md", "name=p"]),
        r.read,
        "{} {how}",
        r.ty
    );
    assert_eq!(held(t, "N.md", "p").vtype, r.vtype, "{} {how}", r.ty);
}

fn record_entry(ty: &str) -> Value {
    if ty == "enum" {
        json!({"type": "enum", "values": ["draft"]})
    } else {
        json!(ty)
    }
}

fn record(t: &T, ty: &str) {
    t.write(
        ".writer/property-types.json",
        &json!({"types": {"p": record_entry(ty)}}).to_string(),
    );
}

#[test]
fn every_type_is_set_and_read_back() {
    for via in VIAS {
        for r in ROWS {
            let how = |s: &str| format!("{s} {via:?}");
            // a note without the property, with type=
            let t = T::new();
            t.write("N.md", &note(""));
            let out = set(&t, via, r.value, Some(r.ty)).unwrap();
            assert!(out.starts_with("Set p in N.md ("), "{out}");
            assert_holds(&t, r, &how("type="));
            // again, without type=: the type the note holds is kept
            set(&t, via, r.value, None).unwrap();
            assert_holds(&t, r, &how("kept"));
            // over a value of another type, with type=
            t.write("N.md", &note(r.other));
            set(&t, via, r.value, Some(r.ty)).unwrap();
            assert_holds(&t, r, &how("over another type"));
            // over a value of another type, without type=: the note's type wins, so the value is
            // written as that type or refused with the type and the override named
            t.write("N.md", &note(r.other));
            let before = held(&t, "N.md", "p").vtype;
            match set(&t, via, r.value, None) {
                Ok(_) => assert_eq!(held(&t, "N.md", "p").vtype, before, "{}", r.ty),
                Err(e) => {
                    assert!(e.contains("in this note") && e.contains("type="), "{e}");
                    assert_eq!(t.read("N.md"), note(r.other));
                }
            }
            // the vault's recorded type, on a new note and over another type: the record wins
            for fm in ["", r.other] {
                let t = T::new();
                record(&t, r.ty);
                t.write("N.md", &note(fm));
                set(&t, via, r.value, None).unwrap();
                assert_holds(&t, r, &how("recorded"));
                assert_eq!(
                    t.read(".writer/property-types.json"),
                    json!({"types": {"p": record_entry(r.ty)}}).to_string(),
                    "property:set never writes the type record"
                );
            }
            // the type the other notes' values say, nothing recorded
            let t = T::new();
            t.write("Other.md", &note(r.yaml));
            t.write("N.md", &note(""));
            set(&t, via, r.value, None).unwrap();
            assert_holds(&t, r, &how("inferred"));
        }
    }
}

// ---------------------------------------------------------------------------
// One value or a list
// ---------------------------------------------------------------------------

/// The types that may hold a list, and a two-item value of each, with its YAML items.
const LIST_TYPES: &[(&str, &str, &str)] = &[
    ("multitext", "a, b", "  - a\n  - b\n"),
    ("tags", "a, #b", "  - a\n  - b\n"),
    ("aliases", "a, b", "  - a\n  - b\n"),
    (
        "relationships",
        "[[A]], [[B]]",
        "  - \"[[A]]\"\n  - \"[[B]]\"\n",
    ),
    (
        "url",
        "https://a.org/x, https://b.org/y",
        "  - https://a.org/x\n  - https://b.org/y\n",
    ),
];

/// A note holding one value of a list property: recorded, inferred from other notes' lists, or by
/// name, setting a list makes it a list, and the answer says so.
#[test]
fn a_note_holding_a_scalar_becomes_a_list_when_the_vault_says_list() {
    for via in VIAS {
        for (ty, value, items) in LIST_TYPES {
            let name = match *ty {
                "tags" | "aliases" => *ty,
                _ => "p",
            };
            let scalar = format!("{name}: one\n");
            let list_note = format!("{name}:\n{items}");
            let want = note(&format!("{name}:\n{items}"));
            // recorded (tags and aliases: by name)
            let t = T::new();
            if name == "p" {
                record(&t, ty);
            }
            t.write("N.md", &note(&scalar));
            let out = set_on(&t, via, "N.md", name, value, None).unwrap();
            assert!(
                out.contains("list, 2 items; was text, now list"),
                "{ty} {out}"
            );
            assert_eq!(t.read("N.md"), want, "{ty} recorded {via:?}");
            // inferred from another note's list (not for the name-typed ones): links and URLs
            // widen the held value, prose stays text, a JSON array always widens
            if name == "p" {
                let t = T::new();
                t.write("Other.md", &note(&list_note));
                t.write("N.md", &note(&scalar));
                set_on(&t, via, "N.md", name, value, None).unwrap();
                if matches!(*ty, "relationships" | "url") {
                    assert_eq!(t.read("N.md"), want, "{ty} inferred {via:?}");
                } else {
                    assert!(!held(&t, "N.md", name).value.is_array(), "{ty} {via:?}");
                    set_on(&t, via, "N.md", name, r#"["a","b"]"#, None).unwrap();
                    assert_eq!(t.read("N.md"), note("p:\n  - a\n  - b\n"), "{ty} json");
                }
            }
        }
    }
}

/// `relationships` and `url` given with type= hold a list when the vault does, or when the value
/// is one; a single value stays single otherwise.
#[test]
fn relationships_and_url_follow_the_vault_and_the_value() {
    for via in VIAS {
        for (ty, value, items) in &LIST_TYPES[3..] {
            let t = T::new();
            t.write("Other.md", &note(&format!("p:\n{items}")));
            t.write("N.md", &note(""));
            set(&t, via, value, Some(ty)).unwrap();
            assert_eq!(t.read("N.md"), note(&format!("p:\n{items}")), "{ty}");
            // one value in a vault of lists is a one-item list
            let one = value.split(", ").next().unwrap();
            set(&t, via, one, Some(ty)).unwrap();
            assert_eq!(held(&t, "N.md", "p").value.as_array().unwrap().len(), 1);
            // no lists in the vault: one value is one value, two are a list
            let t = T::new();
            t.write("N.md", &note(""));
            set(&t, via, one, Some(ty)).unwrap();
            assert!(!held(&t, "N.md", "p").value.is_array(), "{ty}");
            set(&t, via, value, Some(ty)).unwrap();
            assert_eq!(t.read("N.md"), note(&format!("p:\n{items}")), "{ty}");
        }
        // a note holding one link, other notes lists: the link list widens it
        let t = T::new();
        t.write("Other.md", &note("attendees:\n  - \"[[X]]\"\n"));
        t.write("N.md", &note("attendees: \"[[Ada]]\"\n"));
        let out = set_on(&t, via, "N.md", "attendees", "[[Ada]], [[Grace]]", None).unwrap();
        assert!(out.contains("; was link, now list"), "{out}");
        assert_eq!(
            t.read("N.md"),
            note("attendees:\n  - \"[[Ada]]\"\n  - \"[[Grace]]\"\n")
        );
    }
}

// ---------------------------------------------------------------------------
// Lists given as text
// ---------------------------------------------------------------------------

/// Set `value` as a list on a new note, then check the YAML items and the value read back.
fn list_case(via: Via, value: &str, items: &str, want: Value) {
    let t = T::new();
    t.write("N.md", &note(""));
    set(&t, via, value, Some("list")).unwrap();
    assert_eq!(
        t.read("N.md"),
        note(&format!("p:{items}")),
        "{value:?} {via:?}"
    );
    assert_eq!(held(&t, "N.md", "p").value, want, "{value:?}");
}

#[test]
fn a_list_is_taken_as_json_lines_or_commas() {
    for via in VIAS {
        list_case(
            via,
            r##"["[[A]]","[[B|b, c]]",3,true,"#x"]"##,
            "\n  - \"[[A]]\"\n  - \"[[B|b, c]]\"\n  - 3\n  - true\n  - \"#x\"\n",
            json!(["[[A]]", "[[B|b, c]]", 3, true, "#x"]),
        );
        list_case(
            via,
            "- [[A]]\n\n- [[Note#Head|x, y]]\nplain: colon",
            "\n  - \"[[A]]\"\n  - \"[[Note#Head|x, y]]\"\n  - \"plain: colon\"\n",
            json!(["[[A]]", "[[Note#Head|x, y]]", "plain: colon"]),
        );
        list_case(
            via,
            r#"[[Doe, John]], 'O''Brien, Pat', [x](y, z), a #b, c: d"#,
            "\n  - \"[[Doe, John]]\"\n  - O'Brien, Pat\n  - \"[x](y, z)\"\n  - \"a #b\"\n  - \"c: d\"\n",
            json!(["[[Doe, John]]", "O'Brien, Pat", "[x](y, z)", "a #b", "c: d"]),
        );
        list_case(via, "[[A]]", "\n  - \"[[A]]\"\n", json!(["[[A]]"]));
        list_case(via, "[[2024]]", "\n  - \"[[2024]]\"\n", json!(["[[2024]]"]));
        list_case(via, "", " []\n", json!([]));
        list_case(via, "[]", " []\n", json!([]));
    }
}

/// A value that looks like an array but is not a JSON array of scalars is refused, not guessed.
#[test]
fn a_list_that_is_not_a_json_array_is_refused() {
    for via in VIAS {
        let t = T::new();
        t.write("N.md", &note(""));
        for bad in ["['[[A]]', '[[B]]']", r#"["a", {"b": 1}]"#, "[a, b]"] {
            let e = set(&t, via, bad, Some("list")).unwrap_err();
            assert!(
                e.contains("JSON array") && e.contains("cannot set p"),
                "{e}"
            );
        }
        assert_eq!(t.read("N.md"), note(""));
    }
}

/// A JSON value reaches the parser as written on the command line (`args::literal_value`), so a
/// JSON string's `\n` is JSON's escape: the item keeps its newline and the list is not shredded.
#[test]
fn an_escaped_newline_inside_a_json_item_survives_the_cli() {
    let t = T::new();
    t.write("N.md", &note(""));
    t.ok(&[
        "property:set",
        "path=N.md",
        "name=p",
        r#"value=["x\ny","b"]"#,
        "type=list",
    ]);
    assert_eq!(held(&t, "N.md", "p").value, json!(["x\ny", "b"]));
}

#[test]
fn what_property_read_prints_is_taken_back() {
    for via in VIAS {
        let t = T::new();
        let fm = "p:\n  - \"[[Doe, John]]\"\n  - \"[[Note#Head|x]]\"\n  - \"a: b\"\n  - \"#tag\"\n  - plain, comma\n";
        t.write("N.md", &note(fm));
        let printed = t.ok(&["property:read", "path=N.md", "name=p"]);
        t.write("N.md", &note(""));
        let out = set(&t, via, &printed, Some("list")).unwrap();
        assert_eq!(out, "Set p in N.md (list, 5 items)\n");
        assert_eq!(t.read("N.md"), note(fm), "{via:?}");
    }
}

#[test]
fn with_no_known_type_only_a_json_array_is_a_list() {
    for via in VIAS {
        let t = T::new();
        t.write("N.md", &note(""));
        let cases = [
            ("plain", "text", "p: plain\n"),
            // one line with commas is one text, and several lines are text too
            ("[[A]], [[B]]", "text", "p: \"[[A]], [[B]]\"\n"),
            ("[[A]]\n[[B]]", "text", "p: \"[[A]]\\n[[B]]\"\n"),
            (r#"["[[A]]"]"#, "list, 1 item", "p:\n  - \"[[A]]\"\n"),
        ];
        for (value, said, yaml) in cases {
            t.run(&["property:remove", "path=N.md", "name=p"]);
            let out = set(&t, via, value, None).unwrap();
            assert_eq!(out, format!("Set p in N.md ({said})\n"), "{value}");
            assert_eq!(t.read("N.md"), note(yaml), "{value}");
        }
        t.run(&["property:remove", "path=N.md", "name=p"]);
        set_on(
            &t,
            via,
            "N.md",
            "summary",
            "First line.\nSecond line.",
            None,
        )
        .unwrap();
        assert_eq!(
            t.read("N.md"),
            note("summary: \"First line.\\nSecond line.\"\n")
        );
    }
}

/// A JSON array into a type that cannot hold a list is refused, naming the override; type=text
/// writes it as text on purpose.
#[test]
fn a_json_array_is_never_text_unless_asked() {
    for via in VIAS {
        let t = T::new();
        t.write("N.md", &note("p: old\n"));
        let e = set(&t, via, r#"["[[A]]","[[B]]"]"#, None).unwrap_err();
        assert!(
            e.contains("text in this note") && e.contains("type=list or type=text"),
            "{e}"
        );
        assert_eq!(t.read("N.md"), note("p: old\n"));
        set(&t, via, r#"["a"]"#, Some("text")).unwrap();
        assert_eq!(t.read("N.md"), note("p: \"[\\\"a\\\"]\"\n"));
        set(&t, via, r#"["a"]"#, Some("list")).unwrap();
        assert_eq!(t.read("N.md"), note("p:\n  - a\n"));
    }
}

#[test]
fn nested_keys_take_every_shape() {
    let t = T::new();
    t.write("N.md", &note("meta:\n  v: 1\n"));
    for (name, value, ty, line) in [
        (
            "meta.list",
            r#"["[[A, B]]","c"]"#,
            None,
            "  list:\n    - \"[[A, B]]\"\n    - c\n",
        ),
        ("meta.n", "2", Some("number"), "  n: 2\n"),
        ("meta.ok", "false", Some("checkbox"), "  ok: false\n"),
        ("meta.d", "2024-01-02", Some("date"), "  d: 2024-01-02\n"),
        ("meta.s", "a, b", Some("text"), "  s: a, b\n"),
    ] {
        set_on(&t, Via::Cli, "N.md", name, value, ty).unwrap();
        assert!(t.read("N.md").contains(line), "{name}: {}", t.read("N.md"));
    }
    // an existing nested number keeps its type
    assert!(set_on(&t, Via::Cli, "N.md", "meta.v", "x", None).is_err());
}

// ---------------------------------------------------------------------------
// The note's text
// ---------------------------------------------------------------------------

/// Only the property's own lines change: comments, other keys, their order and the body stay.
#[test]
fn only_the_property_lines_change() {
    for via in VIAS {
        let t = T::new();
        let before = "---\n# about\nstatus: draft # keep\np: one\nlast: end # also\n---\nbody # not a comment\n";
        t.write("N.md", before);
        set(&t, via, r#"["a","b"]"#, Some("list")).unwrap();
        assert_eq!(
            t.read("N.md"),
            before.replace("p: one\n", "p:\n  - a\n  - b\n")
        );
    }
}

/// The note's key in another case is the one written, never a second key.
#[test]
fn a_name_in_another_case_writes_the_notes_own_key() {
    for via in VIAS {
        let t = T::new();
        t.write("N.md", &note("Attendees: \"[[Ada]]\"\n"));
        let out = set_on(&t, via, "N.md", "attendees", "[[Grace]]", None).unwrap();
        assert!(out.starts_with("Set Attendees in N.md"), "{out}");
        assert_eq!(t.read("N.md"), note("Attendees: \"[[Grace]]\"\n"));
    }
}

/// Setting a block list to its own items changes nothing: the items' comments and CRLF stay.
#[test]
fn setting_a_list_to_its_own_items_is_a_no_op() {
    let t = T::new();
    let text = "---\r\np:\r\n  - a # x\r\n  - b\r\n---\r\nbody\r\n";
    t.write("N.md", text);
    set(&t, Via::Cli, "a, b", None).unwrap();
    assert_eq!(t.read("N.md"), text);
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[test]
fn a_value_that_cannot_be_the_type_names_the_property_the_type_and_the_override() {
    for via in VIAS {
        let t = T::new();
        t.write("N.md", &note("p: 3\n"));
        let before = t.read("N.md");
        let e = set(&t, via, "abc", None).unwrap_err();
        assert!(
            e.contains("cannot set p") && e.contains("number in this note") && e.contains("type="),
            "{e}"
        );
        // a list into a checkbox, from the vault's record
        t.write(
            ".writer/property-types.json",
            r#"{"types":{"done":"checkbox"}}"#,
        );
        let e = set_on(&t, via, "N.md", "done", "a\nb", None).unwrap_err();
        assert!(
            e.contains("checkbox in this vault's type record") && e.contains("type="),
            "{e}"
        );
        // type= given: the type is named, the value refused
        let e = set_on(&t, via, "N.md", "q", "soon", Some("date")).unwrap_err();
        assert!(e.contains("cannot set q as date"), "{e}");
        let e = set_on(&t, via, "N.md", "q", "[1]", Some("object")).unwrap_err();
        assert!(e.contains("JSON object"), "{e}");
        assert_eq!(t.read("N.md"), before);
    }
}

#[test]
fn an_unknown_type_is_a_usage_error_listing_the_registry() {
    let t = T::new();
    let (code, err) = t.code(&[
        "property:set",
        "file=Beta",
        "name=p",
        "value=x",
        "type=bogus",
    ]);
    assert_eq!(code, 2);
    assert!(err.contains(&PropertyType::arg_names()), "{err}");
    let (err, text) = mcp(
        &t,
        "property_set",
        json!({"file": "Beta", "name": "p", "value": "x", "type": "bogus"}),
    );
    assert!(err && text.contains(&PropertyType::arg_names()), "{text}");
    // any case, and `list`
    t.ok(&[
        "property:set",
        "file=Beta",
        "name=p",
        "value=x",
        "type=LIST",
    ]);
    assert!(t.read("Projects/Beta.md").contains("p:\n  - x\n"));
}

/// A JSON string is that exact text, so a lone quoted item with a comma is one item, on the CLI
/// and over MCP; quoted items inside a plain-text list are unquoted by the list reader.
#[test]
fn a_json_string_is_one_exact_item() {
    for via in VIAS {
        let t = T::new();
        t.write("N.md", &note(""));
        set(&t, via, "\"Doe, John\"", Some("list")).unwrap();
        assert_eq!(t.read("N.md"), note("p:\n  - Doe, John\n"), "{via:?}");
        set(&t, via, "\"Doe, John\", Ann", Some("list")).unwrap();
        assert_eq!(
            t.read("N.md"),
            note("p:\n  - Doe, John\n  - Ann\n"),
            "{via:?}"
        );
    }
}

/// The registry's `type=` text names every type the command accepts.
#[test]
fn the_type_parameter_lists_every_type() {
    let spec = crate::cli::registry::find("property:set").unwrap();
    let desc = spec.params.iter().find(|p| p.name == "type").unwrap().desc;
    for name in PropertyType::arg_names().split(", ") {
        assert!(desc.contains(name), "{name} missing from {desc}");
    }
}

// ---------------------------------------------------------------------------
// Second review pass
// ---------------------------------------------------------------------------

/// N1: a stray bracket elsewhere in the value does not turn off the link protection.
#[test]
fn a_stray_bracket_keeps_links_whole() {
    for via in VIAS {
        let t = T::new();
        t.write("N.md", &note(""));
        set(&t, via, "[[Doe, John]], happy :)", Some("list")).unwrap();
        assert_eq!(
            held(&t, "N.md", "p").value,
            json!(["[[Doe, John]]", "happy :)"])
        );
        set(&t, via, "[[Doe, John]], see (draft", Some("list")).unwrap();
        assert_eq!(
            held(&t, "N.md", "p").value,
            json!(["[[Doe, John]]", "see (draft"])
        );
    }
}

/// N2: prose with a comma, or several lines of prose, stays the held text even when other notes
/// hold lists under the name.
#[test]
fn prose_into_a_held_text_is_not_widened() {
    for via in VIAS {
        let t = T::new();
        t.write("A.md", &note("summary:\n  - x\n"));
        t.write("B.md", &note("summary:\n  - y\n"));
        t.write("N.md", &note("summary: Hello, world\n"));
        let out = set_on(&t, via, "N.md", "summary", "Bye, all", None).unwrap();
        assert_eq!(out, "Set summary in N.md (text)\n", "{via:?}");
        assert_eq!(t.read("N.md"), note("summary: Bye, all\n"));
        set_on(&t, via, "N.md", "summary", "One.\nTwo.", None).unwrap();
        assert!(!held(&t, "N.md", "summary").value.is_array(), "{via:?}");
    }
}

/// N3: a note holding one link or one URL keeps one value on a single-value write, whatever the
/// other notes hold; two links (or URLs) widen it.
#[test]
fn a_held_single_link_or_url_stays_single() {
    for via in VIAS {
        for (other, held_line, one, two) in [
            (
                "parent:\n  - \"[[P]]\"\n",
                "parent: \"[[A]]\"\n",
                "[[Doe, John]]",
                "[[B]], [[C]]",
            ),
            (
                "parent:\n  - https://p.org\n",
                "parent: https://a.org\n",
                "https://b.org",
                "https://b.org, https://c.org",
            ),
        ] {
            let t = T::new();
            t.write("Other.md", &note(other));
            t.write("N.md", &note(held_line));
            set_on(&t, via, "N.md", "parent", one, None).unwrap();
            assert_eq!(
                held(&t, "N.md", "parent").value,
                json!(one),
                "{one} {via:?}"
            );
            set_on(&t, via, "N.md", "parent", two, None).unwrap();
            assert_eq!(
                held(&t, "N.md", "parent").value.as_array().map(Vec::len),
                Some(2)
            );
        }
    }
}

/// N4: the CLI grammar strips a surrounding quote pair only when it is the whole value.
#[test]
fn quoted_items_survive_the_cli_grammar() {
    let t = T::new();
    t.write("N.md", &note(""));
    t.ok(&[
        "property:set",
        "path=N.md",
        "name=p",
        r#"value="a, b", "c""#,
        "type=list",
    ]);
    assert_eq!(held(&t, "N.md", "p").value, json!(["a, b", "c"]));
    t.ok(&[
        "property:set",
        "path=N.md",
        "name=p",
        "value='a', 'b'",
        "type=list",
    ]);
    assert_eq!(held(&t, "N.md", "p").value, json!(["a", "b"]));
}

/// N5: `value` is literal and read as JSON first, so a JSON item's backslash-n stays a backslash-n
/// on the CLI as over MCP; plain text on the command line still takes `\n` as a newline.
#[test]
fn a_backslash_n_in_a_json_item_stays_on_the_cli() {
    for via in VIAS {
        let t = T::new();
        t.write("N.md", &note(""));
        set(&t, via, r#"["a\\nb"]"#, Some("list")).unwrap();
        assert_eq!(held(&t, "N.md", "p").value, json!(["a\\nb"]), "{via:?}");
    }
    let t = T::new();
    t.write("N.md", &note(""));
    t.ok(&[
        "property:set",
        "path=N.md",
        "name=p",
        r"value=a\nb",
        "type=list",
    ]);
    assert_eq!(held(&t, "N.md", "p").value, json!(["a", "b"]));
}

/// N6: `property:read format=json` prints exactly what `property:set value=` takes back.
#[test]
fn property_read_json_round_trips() {
    for via in VIAS {
        for fm in [
            "p:\n  - Doe, John\n",
            "p:\n  - \"x\\ny\"\n  - \"- z\"\n",
            "p:\n  - 1\n  - true\n  - a\n",
            "p: plain text\n",
            "p:\n  a: 1\n  b: x\n",
            "p: 42\n",
        ] {
            // read from one note, set on another of the same vault
            let t = T::new();
            t.write("Src.md", &note(fm));
            let want = held(&t, "Src.md", "p").value;
            let printed = t.ok(&["property:read", "path=Src.md", "name=p", "format=json"]);
            if want.is_array() || want.is_object() {
                assert_eq!(serde_json::from_str::<Value>(&printed).unwrap(), want);
            }
            t.write("N.md", &note(""));
            set(&t, via, printed.trim_end(), None).unwrap();
            assert_eq!(held(&t, "N.md", "p").value, want, "{fm:?} {via:?}");
        }
    }
}

/// N8: tags: every leading `#` dropped, then trimmed, empty items dropped.
#[test]
fn tag_items_are_clean() {
    let t = T::new();
    t.write("N.md", &note(""));
    set_on(&t, Via::Cli, "N.md", "tags", "#, # a, #a/b, ##c", None).unwrap();
    assert_eq!(held(&t, "N.md", "tags").value, json!(["a", "a/b", "c"]));
}

/// N9: names that differ only in case are refused when ambiguous; a dotted name finds its map in
/// another case instead of adding a look-alike top-level key.
#[test]
fn case_variants_are_refused_or_matched() {
    let t = T::new();
    t.write("N.md", &note("Attendees: a\nattendees: b\n"));
    let before = t.read("N.md");
    let e = set_on(&t, Via::Cli, "N.md", "ATTENDEES", "c", None).unwrap_err();
    assert!(e.contains("Attendees") && e.contains("attendees"), "{e}");
    assert_eq!(t.read("N.md"), before);
    set_on(&t, Via::Cli, "N.md", "attendees", "c", None).unwrap();
    assert_eq!(t.read("N.md"), note("Attendees: a\nattendees: c\n"));
    t.write("N.md", &note("Meta:\n  b: 1\n"));
    set_on(&t, Via::Cli, "N.md", "meta.b", "2", None).unwrap();
    assert_eq!(t.read("N.md"), note("Meta:\n  b: 2\n"));
}

/// N10: the vault's type of a non-ASCII name is found whatever its case.
#[test]
fn a_non_ascii_name_finds_its_vault_type_in_another_case() {
    for via in VIAS {
        let t = T::new();
        t.write("Other.md", &note("Équipe:\n  - \"[[A]]\"\n"));
        t.write("N.md", &note(""));
        set_on(&t, via, "N.md", "équipe", "[[B]]", None).unwrap();
        assert_eq!(
            held(&t, "N.md", "équipe").value,
            json!(["[[B]]"]),
            "{via:?}"
        );
    }
}

/// N11: the error names the type as the caller typed it.
#[test]
fn the_error_echoes_the_type_typed() {
    let t = T::new();
    t.write("N.md", &note(""));
    let e = set(&t, Via::Cli, "['a', 'b']", Some("list")).unwrap_err();
    assert!(e.contains("as list (type=list)"), "{e}");
}

/// P1: text that a YAML reader resolves as a number, bool or null is written quoted.
#[test]
fn text_that_reads_as_another_type_is_quoted() {
    for value in [
        "0x1", "0o7", "0b1", ".inf", "-.inf", ".nan", "1_000", "007", "1:20",
    ] {
        let t = T::new();
        t.write("N.md", &note(""));
        set(&t, Via::Cli, value, Some("text")).unwrap();
        assert_eq!(
            t.read("N.md"),
            note(&format!("p: \"{value}\"\n")),
            "{value}"
        );
        set(&t, Via::Cli, value, Some("list")).unwrap();
        assert_eq!(
            t.read("N.md"),
            note(&format!("p:\n  - \"{value}\"\n")),
            "{value}"
        );
    }
}

// ---------------------------------------------------------------------------
// Third review pass
// ---------------------------------------------------------------------------

const MAPS: &str = "https://www.google.com/maps/@48.8584,2.2945,17z";

/// F1: a URL with commas is one URL: split only when every piece is a URL (a link for
/// `relationships`); a vault of lists makes it a one-item list.
#[test]
fn a_url_with_commas_is_one_value() {
    for via in VIAS {
        let one = |t: &T| held(t, "N.md", "p").value;
        // type=url, empty vault
        let t = T::new();
        t.write("N.md", &note(""));
        set(&t, via, MAPS, Some("url")).unwrap();
        assert_eq!(one(&t), json!(MAPS), "type=url {via:?}");
        // recorded url
        let t = T::new();
        record(&t, "url");
        t.write("N.md", &note(""));
        set(&t, via, MAPS, None).unwrap();
        assert_eq!(one(&t), json!(MAPS), "recorded {via:?}");
        // inferred url (other notes hold single URLs)
        let t = T::new();
        t.write("Other.md", &note("p: https://a.org\n"));
        t.write("N.md", &note(""));
        set(&t, via, MAPS, None).unwrap();
        assert_eq!(one(&t), json!(MAPS), "inferred {via:?}");
        // inferred url lists: a one-item list
        let t = T::new();
        t.write(
            "Other.md",
            &note("p:\n  - https://a.org\n  - https://b.org\n"),
        );
        t.write("N.md", &note(""));
        set(&t, via, MAPS, None).unwrap();
        assert_eq!(one(&t), json!([MAPS]), "inferred lists {via:?}");
        // into a held URL list
        let t = T::new();
        t.write("N.md", &note("p:\n  - https://a.org\n  - https://b.org\n"));
        set(&t, via, MAPS, None).unwrap();
        assert_eq!(one(&t), json!([MAPS]), "held list {via:?}");
        // relationships: plain text with a comma is one value
        let t = T::new();
        t.write("N.md", &note(""));
        set(&t, via, "Doe, John", Some("relationships")).unwrap();
        assert_eq!(one(&t), json!("Doe, John"), "relationships {via:?}");
    }
}

/// F2: JSON reaches the parser raw on the CLI: backslashes survive, and a read with format=json
/// gives back the same text.
#[test]
fn json_values_keep_their_backslashes_on_the_cli() {
    for (value, ty) in [
        (r#"["C:\\temp","\\beta","a\\nb"]"#, "list"),
        (r#"{"a":"C:\\temp"}"#, "object"),
    ] {
        let t = T::new();
        t.write("N.md", &note(""));
        let v = format!("value={value}");
        let ty = format!("type={ty}");
        t.ok(&["property:set", "path=N.md", "name=p", &v, &ty]);
        assert_eq!(
            t.ok(&["property:read", "path=N.md", "name=p", "format=json"]),
            format!("{value}\n")
        );
    }
    // list items quoted in the text still work, the grammar unchanged for other commands
    let t = T::new();
    t.write("N.md", &note(""));
    t.ok(&[
        "property:set",
        "path=N.md",
        "name=p",
        r#"value=["a, b", "c"]"#,
        "type=list",
    ]);
    assert_eq!(held(&t, "N.md", "p").value, json!(["a, b", "c"]));
    t.ok(&[
        "property:set",
        "path=N.md",
        "name=p",
        "value='a', 'b'",
        "type=list",
    ]);
    assert_eq!(held(&t, "N.md", "p").value, json!(["a", "b"]));
}

/// F2: no error text holds the value itself (it would reach the logs and the agent's transcript).
#[test]
fn errors_name_the_problem_not_the_value() {
    for via in VIAS {
        let t = T::new();
        t.write("N.md", &note("p: 3\n"));
        for (value, ty) in [
            ("SECRET-VALUE", None),
            ("SECRET-VALUE", Some("date")),
            ("['SECRET-VALUE']", Some("list")),
            ("SECRET-VALUE", Some("checkbox")),
        ] {
            let e = set(&t, via, value, ty).unwrap_err();
            assert!(!e.contains("SECRET-VALUE"), "{e}");
        }
    }
    // the log line of a failing property:set holds no text at all
    let out = crate::cli::Outcome {
        code: crate::cli::EXIT_FAIL,
        stdout: String::new(),
        stderr: "writer: SECRET-VALUE\n".into(),

        media: Vec::new(),
    };
    let line = crate::cli::failure_line(Some("property:set"), &out);
    assert!(!line.contains("SECRET"), "{line}");
}

/// F3, M1: format=json prints real JSON for every value, and it sets back into an empty vault (no
/// record, no other note) as the same bytes and the same value type: every type of the registry,
/// a list with an empty item, and text that looks like another type. (Quoted text that looks like
/// a date is the one exception: with no type known it comes back as a date.)
#[test]
fn format_json_round_trips_every_type_into_an_empty_vault() {
    for via in VIAS {
        let mut cases: Vec<(String, &str)> =
            ROWS.iter().map(|r| (r.yaml.to_string(), r.ty)).collect();
        cases.extend([
            (
                "p: \"[\\\"a\\\",\\\"b\\\"]\"\n".to_string(),
                "list-looking text",
            ),
            ("p: \"42\"\n".to_string(), "number-looking text"),
            ("p: \"1.10\"\n".to_string(), "unwritable-number text"),
            ("p: \"true\"\n".to_string(), "bool-looking text"),
            ("p:\n".to_string(), "empty"),
            ("p:\n  - a\n  -\n".to_string(), "a list with an empty item"),
            ("p: 1.5\n".to_string(), "a decimal"),
        ]);
        for (yaml, what) in cases {
            let src = T::new();
            src.write("N.md", &note(&yaml));
            let printed = src.ok(&["property:read", "path=N.md", "name=p", "format=json"]);
            serde_json::from_str::<Value>(&printed).unwrap_or_else(|e| panic!("{what}: {e}"));
            let dst = T::new();
            dst.write("N.md", &note(""));
            set(&dst, via, printed.trim_end(), None).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(dst.read("N.md"), note(&yaml), "{what} {via:?}");
            assert_eq!(
                held(&dst, "N.md", "p").vtype,
                held(&src, "N.md", "p").vtype,
                "{what} {via:?}"
            );
        }
    }
}

/// F3: with no type known, a bare JSON number is a number and true/false a checkbox; a known type
/// still governs, and a JSON string is that exact text.
#[test]
fn bare_json_scalars_follow_the_type_rule() {
    let t = T::new();
    t.write("N.md", &note(""));
    set(&t, Via::Cli, "42", None).unwrap();
    assert_eq!(held(&t, "N.md", "p").vtype, "number");
    t.write("N.md", &note(""));
    set(&t, Via::Mcp, "true", None).unwrap();
    assert_eq!(held(&t, "N.md", "p").vtype, "bool");
    t.write("N.md", &note("p: words\n"));
    set(&t, Via::Cli, "42", None).unwrap();
    assert_eq!(t.read("N.md"), note("p: \"42\"\n"));
    t.write("N.md", &note(""));
    set(&t, Via::Cli, r#""a, b""#, Some("list")).unwrap();
    assert_eq!(held(&t, "N.md", "p").value, json!(["a, b"]));
}

/// F6: read and remove find the note's key in another case, like set.
#[test]
fn read_and_remove_find_the_key_in_another_case() {
    let t = T::new();
    t.write("N.md", &note("Attendees: a\nother: x\n"));
    set_on(&t, Via::Cli, "N.md", "attendees", "b", None).unwrap();
    assert_eq!(
        t.ok(&["property:read", "path=N.md", "name=ATTENDEES"]),
        "b\n"
    );
    assert_eq!(
        t.ok(&["property:remove", "path=N.md", "name=attendees"]),
        "Removed Attendees from N.md\n"
    );
    assert_eq!(t.read("N.md"), note("other: x\n"));
}

/// F10: the index is read only when the type rule needs it: a note that holds the property, set
/// to a value that cannot widen it, is written with the index unavailable.
#[test]
fn the_index_is_not_read_when_the_note_decides() {
    let t = T::new();
    // a file where the index folder would be: opening the index fails
    std::fs::write(t.data.path().join("index"), "").unwrap();
    t.write("N.md", &note("p: old\n"));
    set(&t, Via::Cli, "new", None).unwrap();
    assert_eq!(t.read("N.md"), note("p: new\n"));
    let e = set_on(&t, Via::Cli, "N.md", "q", "x", None).unwrap_err();
    assert!(e.contains("cannot look up") && e.contains("type="), "{e}");
    set_on(&t, Via::Cli, "N.md", "q", "x", Some("text")).unwrap();
}

// ---------------------------------------------------------------------------
// Fourth review pass
// ---------------------------------------------------------------------------

/// `@...` and a lone `-` are ordinary property values: never a vault file, never standard input.
#[test]
fn at_and_dash_values_are_written_as_text() {
    for via in VIAS {
        let t = T::new();
        t.write("Notes/x.md", "SECRET FILE TEXT\n");
        t.write("N.md", &note(""));
        for value in ["@alice", "-", "@Notes/x.md"] {
            set(&t, via, value, Some("text")).unwrap();
            assert_eq!(held(&t, "N.md", "p").value, json!(value), "{value} {via:?}");
        }
        assert!(!t.read("N.md").contains("SECRET"));
    }
}

/// Over MCP the value is a real string: no `\n` unescaping and no quote-pair stripping (JSON is
/// still read first, the same on both transports). The CLI's argv text keeps its grammar.
#[test]
fn mcp_text_is_taken_as_written() {
    let t = T::new();
    t.write("N.md", &note(""));
    for value in [r"C:\temp", r"a\nb", "'quoted'", r#""quoted" text"#] {
        set(&t, Via::Mcp, value, Some("text")).unwrap();
        assert_eq!(held(&t, "N.md", "p").value, json!(value), "{value}");
    }
    set(&t, Via::Cli, r"a\nb", Some("text")).unwrap();
    assert_eq!(held(&t, "N.md", "p").value, json!("a\nb"));
    set(&t, Via::Cli, "'quoted'", Some("text")).unwrap();
    assert_eq!(held(&t, "N.md", "p").value, json!("quoted"));
}

// ---------------------------------------------------------------------------
// Fifth review pass
// ---------------------------------------------------------------------------

const ID24: &str = "123456789012345678901234";
const ID20: &str = "12345678901234567890";

/// H1: a bare number keeps its written form. With no type it is a number only when it reads back
/// as written (`42`), else it is that text (`1.10`, `1e3`, `-0`, an id longer than a number);
/// a number type writes it as written; a list item follows the same rule. File bytes and the
/// value type are checked.
#[test]
fn a_bare_number_keeps_its_written_form() {
    let num = |v: &str| format!("p: {v}\n");
    let text = |v: &str| format!("p: \"{v}\"\n");
    for via in VIAS {
        let cases: Vec<(&str, &str, Option<&str>, String, &str)> = vec![
            // (held, value, type=, the note afterwards, value type)
            ("", "42", None, num("42"), "number"),
            ("", "1.5", None, num("1.5"), "number"),
            ("", "1.10", None, text("1.10"), "text"),
            ("", "1e3", None, text("1e3"), "text"),
            ("", "-0", None, text("-0"), "text"),
            ("", ID24, None, text(ID24), "text"),
            ("", ID20, None, text(ID20), "text"),
            ("", "1.10", Some("text"), text("1.10"), "text"),
            ("", ID24, Some("text"), text(ID24), "text"),
            ("", "1.10", Some("number"), num("1.10"), "number"),
            ("", "1e3", Some("number"), num("1e3"), "number"),
            ("", "-0", Some("number"), num("-0"), "number"),
            ("p: words\n", "1.10", None, text("1.10"), "text"),
            ("p: words\n", ID24, None, text(ID24), "text"),
            ("p: 2\n", "1.10", None, num("1.10"), "number"),
            ("p: 1.1\n", "1.10", None, num("1.10"), "number"),
            ("p: 2\n", "1e3", None, num("1e3"), "number"),
            (
                "",
                "[1.10, 2, 1e3, -0, \"x\"]",
                None,
                "p:\n  - \"1.10\"\n  - 2\n  - \"1e3\"\n  - \"-0\"\n  - x\n".into(),
                "list",
            ),
            (
                "",
                "1.10",
                Some("list"),
                "p:\n  - \"1.10\"\n".into(),
                "list",
            ),
            (
                "",
                "1.10",
                Some("tags"),
                "p:\n  - \"1.10\"\n".into(),
                "list",
            ),
        ];
        for (fm, value, ty, want, vtype) in cases {
            let t = T::new();
            t.write("N.md", &note(fm));
            set(&t, via, value, ty).unwrap_or_else(|e| panic!("{value} {ty:?} {via:?}: {e}"));
            assert_eq!(t.read("N.md"), note(&want), "{fm:?} {value} {ty:?} {via:?}");
            assert_eq!(held(&t, "N.md", "p").vtype, vtype, "{value} {ty:?} {via:?}");
        }
        // a nested key: a held number keeps the form written; a new key is the text
        for (fm, want) in [
            (
                "metadata:\n  version: 1.2\n",
                "metadata:\n  version: 1.10\n",
            ),
            (
                "metadata:\n  a: x\n",
                "metadata:\n  a: x\n  version: \"1.10\"\n",
            ),
        ] {
            let t = T::new();
            t.write("N.md", &note(fm));
            set_on(&t, via, "N.md", "metadata.version", "1.10", None).unwrap();
            assert_eq!(t.read("N.md"), note(want), "{fm:?} {via:?}");
        }
        // a list or a map: text on purpose is the text as given; a map's numbers as written
        for (value, ty, want) in [
            ("[1.10, 2]", "text", "p: \"[1.10, 2]\"\n".to_string()),
            (
                r#"{"v": 1.10}"#,
                "text",
                "p: \"{\\\"v\\\": 1.10}\"\n".to_string(),
            ),
            (
                &format!(r#"{{"v": 1.10, "w": 2, "id": {ID24}}}"#),
                "object",
                format!("p:\n  v: \"1.10\"\n  w: 2\n  id: \"{ID24}\"\n"),
            ),
        ] {
            let t = T::new();
            t.write("N.md", &note(""));
            set(&t, via, value, Some(ty)).unwrap();
            assert_eq!(t.read("N.md"), note(&want), "{value} {ty} {via:?}");
        }
        // an id longer than a number is not a number: refused, the note unchanged
        let t = T::new();
        t.write("N.md", &note(""));
        let e = set(&t, via, ID24, Some("number")).unwrap_err();
        assert!(e.contains("not a valid number") && !e.contains(ID24), "{e}");
        assert_eq!(t.read("N.md"), note(""));
    }
}

/// H1: a native JSON number argument over MCP takes the same path as one written as a string.
#[test]
fn a_native_mcp_number_takes_the_same_path() {
    for (value, want) in [(json!(42), "p: 42\n"), (json!(1.5), "p: 1.5\n")] {
        let t = T::new();
        t.write("N.md", &note(""));
        let (err, out) = mcp(
            &t,
            "property_set",
            json!({"path": "N.md", "name": "p", "value": value}),
        );
        assert!(!err, "{out}");
        assert_eq!(t.read("N.md"), note(want));
        assert_eq!(held(&t, "N.md", "p").vtype, "number");
    }
}

/// M1: with no type known, a date or a datetime given as a JSON string or as text is written as
/// that date; type=text keeps it text.
#[test]
fn a_date_with_no_type_is_a_date() {
    for via in VIAS {
        for (value, ty, want, vtype) in [
            ("\"2024-05-06\"", None, "p: 2024-05-06\n", "date"),
            ("2024-05-06", None, "p: 2024-05-06\n", "date"),
            (
                "\"2024-05-06T10:30\"",
                None,
                "p: 2024-05-06T10:30\n",
                "datetime",
            ),
            ("2024-05-06", Some("text"), "p: \"2024-05-06\"\n", "text"),
            (
                "\"2024-05-06\"",
                Some("text"),
                "p: \"2024-05-06\"\n",
                "text",
            ),
        ] {
            let t = T::new();
            t.write("N.md", &note(""));
            set(&t, via, value, ty).unwrap();
            assert_eq!(t.read("N.md"), note(want), "{value} {ty:?} {via:?}");
            assert_eq!(held(&t, "N.md", "p").vtype, vtype, "{value} {ty:?} {via:?}");
        }
    }
}

/// M2: a JSON array that holds an array or a map is refused with the list types' message, the
/// note unchanged; type=text writes it as text on purpose. One item in double brackets
/// (`[[2024]]`) is a link, not an array.
#[test]
fn a_json_array_of_arrays_or_maps_is_refused() {
    for via in VIAS {
        for value in [
            r#"[{"name":"x"}]"#,
            "[1,[2]]",
            r#"[["a"], 1]"#,
            "[[1,2]]",
            "[[1,2],[3,4]]",
        ] {
            let t = T::new();
            t.write("N.md", &note(""));
            let e = set(&t, via, value, None).unwrap_err();
            assert!(
                e.contains("JSON array") && e.contains("cannot set p") && !e.contains("name"),
                "{value}: {e}"
            );
            assert_eq!(t.read("N.md"), note(""), "{value} {via:?}");
            t.write("N.md", &note("p: words\n"));
            let e = set(&t, via, value, None).unwrap_err();
            assert!(e.contains("JSON array"), "{value}: {e}");
            assert_eq!(t.read("N.md"), note("p: words\n"), "{value} {via:?}");
            set(&t, via, value, Some("text")).unwrap();
            assert_eq!(held(&t, "N.md", "p").value, json!(value), "{value} {via:?}");
        }
        let t = T::new();
        t.write("N.md", &note(""));
        set(&t, via, "[[2024]]", None).unwrap();
        assert_eq!(t.read("N.md"), note("p: \"[[2024]]\"\n"));
        assert_eq!(held(&t, "N.md", "p").vtype, "link");
    }
}

/// M3: the MCP tool's text never says `\n` is a newline: that is the command line's grammar.
#[test]
fn the_mcp_value_description_names_the_command_line_grammar() {
    let t = T::new();
    let tools = mcp_request(&t, "tools/list", json!({}))["tools"].clone();
    let tool = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "property_set")
        .unwrap();
    let desc = tool["inputSchema"]["properties"]["value"]["description"]
        .as_str()
        .unwrap();
    let said = desc.matches("is a newline").count();
    assert!(said > 0, "{desc}");
    assert_eq!(
        desc.matches("on the command line \\n is a newline").count(),
        said,
        "{desc}"
    );
}

/// M4: a value that is one URL is one item for every list type, a held list of text included.
#[test]
fn one_url_is_one_list_item() {
    for via in VIAS {
        for (fm, ty) in [
            ("", Some("multitext")),
            ("", Some("list")),
            ("p:\n  - a\n  - b\n", None),
        ] {
            let t = T::new();
            t.write("N.md", &note(fm));
            set(&t, via, MAPS, ty).unwrap();
            assert_eq!(
                held(&t, "N.md", "p").value,
                json!([MAPS]),
                "{fm:?} {ty:?} {via:?}"
            );
        }
    }
}

/// M5: text with two links in prose (`[[A]] and [[B]]`) is not a link, as the index says: a held
/// list of it is text, not relationships, so a comma splits the new value.
#[test]
fn prose_around_links_is_not_a_link() {
    for via in VIAS {
        let t = T::new();
        t.write("N.md", &note("p:\n  - \"[[A]] and [[B]]\"\n"));
        set(&t, via, "a, b", None).unwrap();
        assert_eq!(held(&t, "N.md", "p").value, json!(["a", "b"]), "{via:?}");
        let t = T::new();
        t.write("N.md", &note(""));
        set(&t, via, "[[A]] and [[B]]", Some("relationships")).unwrap();
        assert_eq!(t.read("N.md"), note("p: \"[[A]] and [[B]]\"\n"), "{via:?}");
    }
}

/// L1: a url or relationships type with no list given asks the vault; with the index unavailable
/// the error says what decides without it.
#[test]
fn a_url_type_without_the_index_says_what_to_pass() {
    let t = T::new();
    std::fs::write(t.data.path().join("index"), "").unwrap();
    t.write("N.md", &note(""));
    for ty in ["url", "relationships"] {
        let e = set(&t, Via::Cli, "https://a.org", Some(ty)).unwrap_err();
        assert!(
            e.contains("cannot look up") && e.contains("pass a JSON array, or type=text"),
            "{e}"
        );
        assert_eq!(t.read("N.md"), note(""));
    }
    set(&t, Via::Cli, r#"["https://a.org"]"#, Some("url")).unwrap();
    assert_eq!(t.read("N.md"), note("p:\n  - https://a.org\n"));
    set(&t, Via::Cli, "https://a.org", Some("text")).unwrap();
    assert_eq!(t.read("N.md"), note("p: https://a.org\n"));
}

/// L2: a quoted empty item is an item; a tag is never empty.
#[test]
fn a_quoted_empty_item_is_kept() {
    let t = T::new();
    t.write("N.md", &note(""));
    set(&t, Via::Mcp, r#"a, "", b"#, Some("list")).unwrap();
    assert_eq!(t.read("N.md"), note("p:\n  - a\n  - \"\"\n  - b\n"));
    set(&t, Via::Mcp, r#"["a", null, ""]"#, Some("tags")).unwrap();
    assert_eq!(t.read("N.md"), note("p:\n  - a\n"));
}

/// PR #69 thread 1: a list holding maps or lists (written by hand or another tool) prints as JSON
/// with format=json, but `property:set` refuses a JSON array holding arrays or objects (M2), so
/// that one shape does not round-trip: the set is refused and the note left as it was.
#[test]
fn a_nested_list_read_as_json_is_refused_on_set() {
    for via in VIAS {
        let t = T::new();
        let fm = "p:\n  - a: b\n  - [1, 2]\n";
        t.write("N.md", &note(fm));
        let printed = t.ok(&["property:read", "path=N.md", "name=p", "format=json"]);
        assert_eq!(printed, "[{\"a\":\"b\"},[1,2]]\n");
        let e = set(&t, via, printed.trim_end(), None).unwrap_err();
        assert!(e.contains("JSON array"), "{e}");
        assert_eq!(t.read("N.md"), note(fm), "{via:?}");
    }
}
