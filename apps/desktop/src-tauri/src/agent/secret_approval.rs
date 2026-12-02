//! A tool call that uses stored secrets (ADR 2026-12-02): which calls those are, and the one
//! suggestion their permission card carries. A command declares it takes secrets
//! (`CommandSpec::secret_param`), so nothing here names a tool or a backend: the backend's table
//! gives the prefix of Writer's server, the registry says which commands take secrets.
//!
//! A call that names secrets never gets the backend's card (Writer's own approval decides it when
//! the run reaches the app). A call of such a command that names none keeps its card, and its
//! "Always allow" is not a backend rule (that would allow every later call): the runner replaces the
//! backend's suggestions with [`suggestion`], and the choice is remembered per project in the
//! secrets store (`ApprovalsPort`).
//! Pure and Tauri-free.

use super::mcp_wiring::server_key;
use super::tool_table::ToolTable;
use crate::cli::{mcp, registry};
use crate::secret_consumers::split_names;
use serde_json::{json, Value};

/// The `type` of Writer's own suggestion; the web twin reads the same word.
pub const SUGGESTION: &str = "writerApproval";

/// The secrets a call of `tool` names, when `tool` is a command of Writer's server that takes
/// secrets (`Some(vec![])`: such a command called without any). `None` for every other tool.
pub fn secrets_of_call(tools: &ToolTable, tool: &str, input: &Value) -> Option<Vec<String>> {
    let prefix = tools
        .mcp
        .as_ref()?
        .prefix_for(&server_key(mcp::SERVER_NAME));
    let rest = tool.strip_prefix(&prefix)?;
    let param = registry::commands()
        .find(|c| mcp::tool_name_of(c.name) == rest)?
        .secret_param?;
    Some(split_names(
        input.get(param).and_then(Value::as_str).unwrap_or(""),
    ))
}

/// The single suggestion of such a call's card: remember "Always allow" for the project (the
/// secrets store, not a backend rule that would allow every later call).
pub fn suggestion() -> Value {
    json!({ "type": SUGGESTION, "behavior": "allow" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude() -> &'static ToolTable {
        crate::agent::backend::claude().tools()
    }

    #[test]
    fn a_command_with_a_secret_parameter_is_recognised_by_the_registry() {
        let prefix = claude().mcp.as_ref().unwrap().prefix_for("writer");
        let tool = format!("{prefix}run_python_online");
        let got = secrets_of_call(
            claude(),
            &tool,
            &json!({"code": "x", "secrets": "A_KEY\nB_KEY"}),
        );
        assert_eq!(got.unwrap(), ["A_KEY", "B_KEY"]);
        assert_eq!(
            secrets_of_call(claude(), &tool, &json!({"code": "x"})).unwrap(),
            Vec::<String>::new()
        );
        // another command of the server, another server's tool and a plain tool take none
        assert!(secrets_of_call(claude(), &format!("{prefix}search"), &json!({})).is_none());
        assert!(secrets_of_call(claude(), "mcp__other__run_python_online", &json!({})).is_none());
        assert!(secrets_of_call(claude(), "Bash", &json!({"secrets": "A"})).is_none());
    }

    #[test]
    fn the_suggestion_is_writers_own_and_names_no_secret() {
        let s = suggestion();
        assert_eq!(s["type"], SUGGESTION);
        assert!(s.get("secrets").is_none());
    }
}
