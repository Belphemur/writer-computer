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

use serde_json::{Map, Value};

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

use super::registry::{IpcCommand, Registry, ToolBinding};

/// The binding of the socket request `command` with `args`: the one of its `tools` that its `tool`
/// argument selects, or the only one without a selector. `None` for a command that is no tool's.
pub fn binding_of(command: &IpcCommand, args: &Map<String, Value>) -> Option<&'static ToolBinding> {
    command.tools.iter().find(|b| {
        b.selector
            .is_none_or(|s| args.get("tool").and_then(Value::as_str) == Some(s))
    })
}

/// The binding the registered commands declare for the tool `tool`.
pub fn binding_for_tool(tool: &str) -> Option<&'static ToolBinding> {
    Registry::new(crate::features::ipc_commands())
        .commands()
        .flat_map(|c| c.tools.iter())
        .find(|b| b.tool == tool)
}

/// A value as the text a parameter holds (a string as it is, a number or boolean as written),
/// `None` for anything else, which no command takes.
fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// The digest of the tool of `binding` with the argument text of each of its `keys` that `field`
/// gives, as the binding's own `normalize` leaves it.
fn digest_of(binding: &ToolBinding, field: impl Fn(&str) -> Option<String>) -> String {
    let mut texts = std::collections::BTreeMap::new();
    for key in binding.keys {
        if let Some(text) = field(key) {
            texts.insert((*key).to_string(), text);
        }
    }
    let value = match binding.canonical {
        Some(canonical) => canonical(&texts),
        None => Value::Object(
            texts
                .into_iter()
                .map(|(k, v)| {
                    let v = (binding.normalize)(&k, v);
                    (k, Value::String(v))
                })
                .collect(),
        ),
    };
    call_digest(binding.tool, &value)
}

/// The digest of the call the model asked for: the `input` of the tool part the app's own event
/// stream showed.
pub fn digest_of_input(binding: &ToolBinding, input: &Value) -> String {
    digest_of(binding, |key| input.get(key).and_then(scalar_text))
}

/// [`digest_of_input`] for the tool named `tool`; `None` when no registered command declares it.
pub fn digest_of_tool_input(tool: &str, input: &Value) -> Option<String> {
    Some(digest_of_input(binding_for_tool(tool)?, input))
}

/// The tool and digest of the call a socket request makes, recomputed by the app from the request's
/// own command and arguments (never from what the client says it is): `None` for a command that is
/// no chat-bound tool's.
pub fn digest_of_request(
    command: &IpcCommand,
    args: &Map<String, Value>,
) -> Option<(&'static str, String)> {
    let binding = binding_of(command, args)?;
    let digest = digest_of(binding, |key| args.get(key).and_then(scalar_text));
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
    use crate::ipc::registry::{boxed, identity, VaultRule};
    use serde_json::json;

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

    static RUN: IpcCommand = IpcCommand {
        tools: &[ToolBinding {
            tool: "demo_run",
            selector: None,
            keys: &["code", "timeout", "names"],
            normalize: sorted_names,
            canonical: None,
        }],
        ..IpcCommand::core("test:run", VaultRule::Optional, |_| {
            boxed(async { Ok(Value::Null) })
        })
    };
    static WRITE: IpcCommand = IpcCommand {
        tools: &[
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
        ],
        ..IpcCommand::core("test:write", VaultRule::Optional, |_| {
            boxed(async { Ok(Value::Null) })
        })
    };
    static PLAIN: IpcCommand = IpcCommand::core("test:plain", VaultRule::Optional, |_| {
        boxed(async { Ok(Value::Null) })
    });

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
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
        let request = obj(
            json!({"chat": "c", "chat_key": "k", "call": "y", "code": "x", "timeout": "30", "names": "A\nB"}),
        );
        let (tool, from_request) = digest_of_request(&RUN, &request).unwrap();
        assert_eq!(tool, "demo_run");
        assert_eq!(from_request, digest_of_input(&RUN.tools[0], &input));
        let other = obj(json!({"code": "y", "timeout": "30", "names": "A\nB"}));
        assert_ne!(
            digest_of_request(&RUN, &other).unwrap().1,
            digest_of_input(&RUN.tools[0], &input)
        );
        // a command that declares no tool has no digest
        assert!(digest_of_request(&PLAIN, &request).is_none());
    }

    #[test]
    fn a_shared_command_is_told_apart_by_its_tool_argument() {
        let create = obj(json!({"tool": "demo_create", "name": "n"}));
        let update = obj(json!({"tool": "demo_update", "name": "n"}));
        assert_eq!(digest_of_request(&WRITE, &create).unwrap().0, "demo_create");
        assert_eq!(digest_of_request(&WRITE, &update).unwrap().0, "demo_update");
        assert!(digest_of_request(&WRITE, &obj(json!({"name": "n"}))).is_none());
        assert!(digest_of_request(&WRITE, &obj(json!({"tool": "other"}))).is_none());
    }

    /// The registry's own walk: every chat-bound tool of the CLI registry is declared by exactly one
    /// registered command (a new one cannot be forgotten), and the arguments it forwards are
    /// parameters or flags of the tool.
    #[test]
    fn every_chat_bound_tool_is_declared_by_a_registered_command_with_its_parameters() {
        let registry = Registry::new(crate::features::ipc_commands());
        for spec in crate::cli::registry::commands().filter(|c| c.chat_bound() && c.name != "tool")
        {
            let declared: Vec<(&IpcCommand, &ToolBinding)> = registry
                .commands()
                .flat_map(|c| c.tools.iter().map(move |b| (c, b)))
                .filter(|(_, b)| b.tool == spec.name)
                .collect();
            assert_eq!(
                declared.len(),
                1,
                "{}: declared {} times",
                spec.name,
                declared.len()
            );
            let (command, binding) = declared[0];
            assert!(registry.find(command.name).is_some(), "{}", command.name);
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
        for b in registry.commands().flat_map(|c| c.tools.iter()) {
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
