//! What a plugin tool call is bound to (ADR 2026-12-02, decision D6, F1 and G1): the tool and its
//! arguments, as one digest the APP computes from both sides: from the `name` and `input` of the
//! tool part its own OpenCode event stream showed, and from the socket request's own command and
//! arguments (mapped back to the tool's arguments through the `tools` its command declares). The client's own claim
//! decides nothing. Equal digests mean the call is the one the model asked for, not another one
//! made with a running call's id.
//!
//! The canonical form is JSON with object keys sorted at every level and no whitespace, over the
//! value as parsed (so key order and spacing of the text never matter), prefixed by the tool's
//! name and a newline, then SHA-256 as lowercase hex.

use serde_json::Value;

/// `value` as canonical JSON text (sorted keys, compact), whatever the order it was parsed in.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write(value, &mut out);
    out
}

fn write(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                write(&map[k], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

use super::registry::{CommandDescriptor, Registry, ToolBinding};

/// The binding of the socket request `command` with `args`: the one of its `tools` that its `tool`
/// argument selects, or the only one without a selector. `None` for a command that is no tool's.
pub fn binding_of(command: &CommandDescriptor, args: &rmpv::Value) -> Option<&'static ToolBinding> {
    let tool = wire_string(args, "tool");
    command
        .tools
        .iter()
        .find(|b| b.selector.is_none_or(|s| tool == Some(s)))
}

/// The text of a wire string field, `None` for anything else.
fn wire_string<'a>(args: &'a rmpv::Value, key: &str) -> Option<&'a str> {
    let rmpv::Value::Map(entries) = args else {
        return None;
    };
    entries
        .iter()
        .find_map(|(k, v)| (k.as_str() == Some(key)).then(|| v.as_str()).flatten())
}

/// The canonical text of a text that may be a JSON object/array string on the tool's schema side
/// (the tool's input has only text for a map field such as `files`): both sides hash the same
/// sorted-key JSON text whatever the key order or spacing. Anything else stays as it is. A binding
/// applies this to the one map-shaped key (`files`), never to ordinary text fields.
pub fn canonical_json_text(text: String) -> String {
    match serde_json::from_str::<Value>(&text) {
        Ok(value @ (Value::Object(_) | Value::Array(_))) => canonical_json(&value),
        _ => text,
    }
}

/// A wire value that cannot be projected onto the digest without losing information (bytes,
/// extensions, invalid UTF-8, or a container holding one). Unlike an absent or null argument, it
/// makes the whole request un-digestable instead of dropping the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Unrepresentable;

/// A wire argument as the text a parameter holds: a string left verbatim (byte-exact, never JSON
/// normalized), a number or boolean, or a non-scalar value (the CLI sends `files` as a map) as the
/// canonical JSON of its lossless projection; `Ok(None)` for an absent or null value,
/// `Err(Unrepresentable)` for a shape that cannot be represented faithfully.
fn wire_scalar(v: &rmpv::Value) -> Result<Option<String>, Unrepresentable> {
    match v {
        rmpv::Value::Nil => Ok(None),
        rmpv::Value::String(s) => s
            .as_str()
            .map(|s| Some(s.to_string()))
            .ok_or(Unrepresentable),
        rmpv::Value::Integer(i) => Ok(Some(i.to_string())),
        rmpv::Value::F32(f) => Ok(Some(f.to_string())),
        rmpv::Value::F64(f) => Ok(Some(f.to_string())),
        rmpv::Value::Boolean(b) => Ok(Some(b.to_string())),
        rmpv::Value::Map(_) | rmpv::Value::Array(_) => super::protocol::value_to_json(v)
            .map(|json| Some(canonical_json(&json)))
            .ok_or(Unrepresentable),
        rmpv::Value::Binary(_) | rmpv::Value::Ext(_, _) => Err(Unrepresentable),
    }
}

fn wire_field(args: &rmpv::Value, key: &str) -> Result<Option<String>, Unrepresentable> {
    let rmpv::Value::Map(entries) = args else {
        return Err(Unrepresentable);
    };
    let Some((_, value)) = entries.iter().find(|(k, _)| k.as_str() == Some(key)) else {
        return Ok(None);
    };
    wire_scalar(value)
}

/// The binding the registered commands declare for the tool `tool`.
pub fn binding_for_tool(tool: &str) -> Option<&'static ToolBinding> {
    Registry::new(crate::features::ipc_commands())
        .commands()
        .flat_map(|c| c.descriptor().tools.iter())
        .find(|b| b.tool == tool)
}

/// A tool input value as the text a parameter holds: a string verbatim (byte-exact; a binding's
/// `normalize` canonicalizes a map-shaped key such as `files`), a number or boolean as written, or
/// a JSON object/array as canonical JSON; `None` for anything else.
fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Object(_) | Value::Array(_) => Some(canonical_json(v)),
        _ => None,
    }
}

/// The digest of the tool of `binding` with the argument text of each of its `keys` that `field`
/// gives, after the binding's own `normalize` and then its `canonical` (when set). `None` when a
/// present argument cannot be projected faithfully.
fn digest_of(
    binding: &ToolBinding,
    field: impl Fn(&str) -> Result<Option<String>, Unrepresentable>,
) -> Option<String> {
    let mut texts = std::collections::BTreeMap::new();
    for key in binding.keys {
        match field(key) {
            Ok(Some(text)) => {
                texts.insert((*key).to_string(), (binding.normalize)(key, text));
            }
            Ok(None) => {}
            Err(Unrepresentable) => return None,
        }
    }
    let value = match binding.canonical {
        Some(canonical) => canonical(&texts),
        None => Value::Object(
            texts
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect(),
        ),
    };
    Some(call_digest(binding.tool, &value))
}

/// The digest of the call the model asked for: the `input` of the tool part the app's own event
/// stream showed.
pub fn digest_of_input(binding: &ToolBinding, input: &Value) -> String {
    digest_of(binding, |key| Ok(input.get(key).and_then(scalar_text)))
        .expect("a JSON tool input projects onto the digest")
}

/// [`digest_of_input`] for the tool named `tool`; `None` when no registered command declares it.
pub fn digest_of_tool_input(tool: &str, input: &Value) -> Option<String> {
    Some(digest_of_input(binding_for_tool(tool)?, input))
}

/// The tool and digest of the call a socket request makes, recomputed by the app from the request's
/// own command and arguments (never from what the client says it is): `None` for a command that is
/// no chat-bound tool's.
pub fn digest_of_request(
    command: &CommandDescriptor,
    args: &rmpv::Value,
) -> Option<(&'static str, String)> {
    if !matches!(args, rmpv::Value::Map(_)) {
        return None;
    }
    let binding = binding_of(command, args)?;
    let digest = digest_of(binding, |key| wire_field(args, key))?;
    Some((binding.tool, digest))
}

/// The digest of the call of `tool` (its name without the plugin's namespace, as a binding names it)
/// over `input`, an object of argument texts.
pub fn call_digest(tool: &str, input: &Value) -> String {
    crate::hash::sha256_hex(format!("{tool}\n{}", canonical_json(input)).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::protocol;
    use crate::ipc::registry::{identity, CommandDescriptor, Endpoint, Registry, VaultRule};
    use serde_json::json;
    use std::time::Duration;

    /// A tool whose command uses its secret names sorted, like a feature's would.
    fn sorted_names(key: &str, text: String) -> String {
        if key == "names" {
            let mut v: Vec<&str> = text
                .split([',', '\n'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            v.sort();
            v.dedup();
            v.join("\n")
        } else {
            text
        }
    }

    const fn descriptor(tools: &'static [ToolBinding]) -> CommandDescriptor {
        CommandDescriptor {
            vault: VaultRule::Optional,
            timeout: Duration::from_secs(5),
            feature: None,
            tools,
        }
    }

    static RUN_TOOLS: &[ToolBinding] = &[ToolBinding {
        tool: "demo_run",
        selector: None,
        keys: &["code", "timeout", "names"],
        normalize: sorted_names,
        canonical: None,
    }];
    static WRITE_TOOLS: &[ToolBinding] = &[
        ToolBinding {
            tool: "demo_create",
            selector: Some("demo_create"),
            keys: &["name"],
            normalize: identity,
            canonical: None,
        },
        ToolBinding {
            tool: "demo_update",
            selector: Some("demo_update"),
            keys: &["name"],
            normalize: identity,
            canonical: None,
        },
    ];
    static RUN_DESC: CommandDescriptor = descriptor(RUN_TOOLS);
    static WRITE_DESC: CommandDescriptor = descriptor(WRITE_TOOLS);
    static PLAIN_DESC: CommandDescriptor = descriptor(&[]);

    fn wire(v: Value) -> rmpv::Value {
        protocol::to_wire(&v).unwrap()
    }

    /// The model's tool input carries `files` as JSON text while the socket request carries a map:
    /// the binding's normalizer canonicalizes only that key, so a map and its JSON string digest
    /// alike, and its content is bound.
    fn files_text(key: &str, text: String) -> String {
        if key == "files" {
            canonical_json_text(text)
        } else {
            text
        }
    }

    /// A non-scalar wire value (a map like `files`) digests the same as the JSON-object string the
    /// tool schema carries, and its content is bound: changing a file changes the digest.
    #[test]
    fn a_map_wire_value_digests_like_its_json_string_form() {
        static FILES_TOOLS: &[ToolBinding] = &[ToolBinding {
            tool: "demo_files",
            selector: None,
            keys: &["name", "files"],
            normalize: files_text,
            canonical: None,
        }];
        let desc = descriptor(FILES_TOOLS);
        let request = wire(json!({"name": "n", "files": {"scripts/run.py": "print(1)"}}));
        let input = json!({"name": "n", "files": "{\"scripts/run.py\":\"print(1)\"}"});
        let (_, from_request) = digest_of_request(&desc, &request).unwrap();
        assert_eq!(
            from_request,
            digest_of_input(&FILES_TOOLS[0], &input),
            "a map and its JSON string"
        );
        let reordered = json!({"name": "n", "files": "{ \"scripts/run.py\" : \"print(1)\" }"});
        assert_eq!(from_request, digest_of_input(&FILES_TOOLS[0], &reordered));
        let changed = json!({"name": "n", "files": "{\"scripts/run.py\":\"print(2)\"}"});
        assert_ne!(from_request, digest_of_input(&FILES_TOOLS[0], &changed));
    }

    #[test]
    fn the_canonical_form_sorts_keys_at_every_level_and_has_no_spaces() {
        let a: Value =
            serde_json::from_str(r#"{ "b": [1, {"z": 1, "a": "x y"}], "a": null }"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"a":null,"b":[1,{"a":"x y","z":1}]}"#).unwrap();
        assert_eq!(
            canonical_json(&a),
            r#"{"a":null,"b":[1,{"a":"x y","z":1}]}"#
        );
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(
            canonical_json(&json!(["b", "a\n\"q\""])),
            r#"["b","a\n\"q\""]"#
        );
    }

    #[test]
    fn string_fields_are_byte_exact_and_never_json_normalized() {
        let input = |code: &str| json!({"code": code, "timeout": 30, "names": "A"});
        let request = |code: &str| wire(json!({"code": code, "timeout": "30", "names": "A"}));
        // key order inside a JSON-looking string is part of the value on both sides
        let reordered = (input("{\"a\":1,\"b\":2}"), input("{\"b\":2,\"a\":1}"));
        assert_ne!(
            digest_of_input(&RUN_TOOLS[0], &reordered.0),
            digest_of_input(&RUN_TOOLS[0], &reordered.1)
        );
        let req = (
            digest_of_request(&RUN_DESC, &request("{\"a\":1,\"b\":2}"))
                .unwrap()
                .1,
            digest_of_request(&RUN_DESC, &request("{\"b\":2,\"a\":1}"))
                .unwrap()
                .1,
        );
        assert_ne!(req.0, req.1);
        // spacing too
        let spaced = (input("{ \"a\": 1 }"), input("{\"a\":1}"));
        assert_ne!(
            digest_of_input(&RUN_TOOLS[0], &spaced.0),
            digest_of_input(&RUN_TOOLS[0], &spaced.1)
        );
        assert_ne!(
            digest_of_request(&RUN_DESC, &request("{ \"a\": 1 }"))
                .unwrap()
                .1,
            digest_of_request(&RUN_DESC, &request("{\"a\":1}"))
                .unwrap()
                .1
        );
    }

    #[test]
    fn a_map_with_a_non_string_key_or_invalid_utf8_is_unrepresentable() {
        let non_string_key =
            rmpv::Value::Map(vec![(rmpv::Value::Integer(1.into()), rmpv::Value::Nil)]);
        assert_eq!(wire_scalar(&non_string_key), Err(Unrepresentable));
        let invalid = rmpv::decode::read_value(&mut &[0xa1u8, 0xff][..]).unwrap();
        assert_eq!(wire_scalar(&invalid), Err(Unrepresentable));
        let map_with_invalid = rmpv::Value::Map(vec![(rmpv::Value::String("a".into()), invalid)]);
        assert_eq!(wire_scalar(&map_with_invalid), Err(Unrepresentable));
        // an absent or null argument is skipped, not unrepresentable
        assert_eq!(wire_scalar(&rmpv::Value::Nil), Ok(None));
    }

    /// A present value the digest cannot project makes the request un-digestable instead of
    /// dropping the key like an absent one (finding: fail-closed projection).
    #[test]
    fn an_unrepresentable_value_under_a_binding_key_makes_the_request_digest_none() {
        let args = rmpv::Value::Map(vec![
            (
                rmpv::Value::String("code".into()),
                rmpv::Value::String("x".into()),
            ),
            (
                rmpv::Value::String("timeout".into()),
                rmpv::Value::Binary(vec![1, 2]),
            ),
        ]);
        assert!(digest_of_request(&RUN_DESC, &args).is_none());
        let null = rmpv::Value::Map(vec![
            (
                rmpv::Value::String("code".into()),
                rmpv::Value::String("x".into()),
            ),
            (rmpv::Value::String("timeout".into()), rmpv::Value::Nil),
        ]);
        assert!(digest_of_request(&RUN_DESC, &null).is_some());
    }

    fn upper(_key: &str, text: String) -> String {
        text.to_uppercase()
    }

    fn canonical_after_normalize(texts: &std::collections::BTreeMap<String, String>) -> Value {
        let mut value = serde_json::Map::new();
        for (k, v) in texts {
            value.insert(k.clone(), Value::String(format!("seen:{v}")));
        }
        Value::Object(value)
    }

    /// `normalize` runs on both sides' texts before `canonical` receives them, even when a
    /// binding sets both.
    #[test]
    fn normalize_applies_before_canonical() {
        static BOTH_TOOLS: &[ToolBinding] = &[ToolBinding {
            tool: "demo_both",
            selector: None,
            keys: &["name"],
            normalize: upper,
            canonical: Some(canonical_after_normalize),
        }];
        let desc = descriptor(BOTH_TOOLS);
        let from_input = digest_of_input(&BOTH_TOOLS[0], &json!({"name": "abc"}));
        let from_request = digest_of_request(&desc, &wire(json!({"name": "abc"})))
            .unwrap()
            .1;
        let expected = call_digest("demo_both", &json!({"name": "seen:ABC"}));
        assert_eq!(from_input, expected);
        assert_eq!(from_request, expected);
    }

    /// A non-map `args` has no digest, even for a selector-less binding: the plugin route
    /// refuses instead of hashing an empty object; positional arrays do not decode as `Args`.
    #[test]
    fn non_map_args_has_no_digest_and_positional_args_do_not_decode() {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct SampleArgs {
            tool: String,
            #[serde(default)]
            files: Option<String>,
        }
        let positional = rmpv::Value::Array(vec![
            rmpv::Value::String("skill_create".into()),
            rmpv::Value::Nil,
        ]);
        assert!(digest_of_request(&RUN_DESC, &positional).is_none());
        assert!(digest_of_request(&WRITE_DESC, &positional).is_none());
        assert!(protocol::from_value::<SampleArgs>(positional).is_err());
    }

    /// Pinned: a change here is a protocol change between the stream's side and the request's.
    #[test]
    fn the_digest_is_pinned() {
        assert_eq!(
            call_digest("demo_tool", &json!({"skill": "demo"})),
            "17fefa921f48c1c2ee16e0fd72fb32ab21bd639bef273bedf047294e61b1380b"
        );
    }

    /// The model's input and the request its tool ends in give the same digest, whatever the
    /// types the model used (a number for a timeout) and the order of the names.
    #[test]
    fn the_part_and_the_request_it_ends_in_digest_alike() {
        let input = json!({"code": "x", "timeout": 30, "names": "B, A\nA"});
        let request = wire(json!({"code": "x", "timeout": "30", "names": "A\nB"}));
        let (tool, from_request) = digest_of_request(&RUN_DESC, &request).unwrap();
        assert_eq!(tool, "demo_run");
        assert_eq!(from_request, digest_of_input(&RUN_TOOLS[0], &input));
        let other = wire(json!({"code": "y", "timeout": "30", "names": "A\nB"}));
        assert_ne!(
            digest_of_request(&RUN_DESC, &other).unwrap().1,
            digest_of_input(&RUN_TOOLS[0], &input)
        );
        // a command that declares no tool has no digest
        assert!(digest_of_request(&PLAIN_DESC, &request).is_none());
    }

    #[test]
    fn a_shared_command_is_told_apart_by_its_tool_argument() {
        let create = wire(json!({"tool": "demo_create", "name": "n"}));
        let update = wire(json!({"tool": "demo_update", "name": "n"}));
        assert_eq!(
            digest_of_request(&WRITE_DESC, &create).unwrap().0,
            "demo_create"
        );
        assert_eq!(
            digest_of_request(&WRITE_DESC, &update).unwrap().0,
            "demo_update"
        );
        assert!(digest_of_request(&WRITE_DESC, &wire(json!({"name": "n"}))).is_none());
        assert!(digest_of_request(&WRITE_DESC, &wire(json!({"tool": "other"}))).is_none());
    }

    /// The registry's own walk: every chat-bound tool of the CLI registry is declared by exactly one
    /// registered command (a new one cannot be forgotten), and the arguments it forwards are
    /// parameters or flags of the tool.
    #[test]
    fn every_chat_bound_tool_is_declared_by_a_registered_command_with_its_parameters() {
        let registry = Registry::new(crate::features::ipc_commands());
        for spec in crate::cli::registry::commands().filter(|c| c.chat_bound() && c.name != "tool")
        {
            let declared: Vec<(&'static dyn Endpoint, &ToolBinding)> = registry
                .commands()
                .flat_map(|c| c.descriptor().tools.iter().map(move |b| (c, b)))
                .filter(|(_, b)| b.tool == spec.name)
                .collect();
            assert_eq!(
                declared.len(),
                1,
                "{}: declared {} times",
                spec.name,
                declared.len()
            );
            let (endpoint, binding) = declared[0];
            assert!(
                registry.find(endpoint.name()).is_some(),
                "{}",
                endpoint.name()
            );
            for key in binding.keys {
                assert!(
                    spec.params.iter().any(|p| p.name == *key)
                        || spec.flags.iter().any(|(f, _)| f == key),
                    "{}: {key}",
                    spec.name
                );
            }
        }
        // and no binding names a tool the CLI does not have
        for b in registry
            .commands()
            .flat_map(|c| c.descriptor().tools.iter())
        {
            assert!(crate::cli::registry::find(b.tool).is_some(), "{}", b.tool);
        }
    }

    #[test]
    fn another_tool_or_another_input_is_another_digest() {
        let x = json!({"skill": "demo"});
        assert_ne!(call_digest("a", &x), call_digest("b", &x));
        assert_ne!(
            call_digest("a", &x),
            call_digest("a", &json!({"skill": "other"}))
        );
        assert_eq!(
            call_digest("t", &json!({"a": 1, "b": 2})),
            call_digest("t", &json!({"b": 2, "a": 1}))
        );
        assert_ne!(call_digest("t", &json!({})), call_digest("t", &json!(null)));
    }
}
