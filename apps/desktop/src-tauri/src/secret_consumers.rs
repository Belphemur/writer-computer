//! Who may read a secret (ADR 2026-12-02 "Give each secret its own consumers"). A consumer is a
//! part of Writer that can use a stored secret: the plugin host (`app.secretStorage`) and the
//! agent (online Python runs). Each is declared by the feature that owns it
//! (`Feature::secret_consumers`) and the grants live in the Keychain document
//! (`plugin_secrets`), so a later consumer is one more entry and no core code names it.
//! Tauri-free: Settings shows the consumers of the features that are live
//! (`features::live_secret_consumers`).

/// The consumer a secret has when it has no `access` entry: what every secret had before grants
/// existed. The only consumer the store itself names, for that compatibility rule.
pub const PLUGINS: &str = "plugins";

/// The agent's consumer id (online Python runs): named here only because the request card of the
/// agent feature grants it, and the Python feature declares the consumer under this id.
pub const AGENT: &str = "agent";

/// What every surface that names a secret to the model says, once: the tool descriptions, the
/// listing, the skill (a test pins it there). A macro, so it can sit inside `concat!`.
#[macro_export]
macro_rules! never_sees {
    () => {
        "You never see a secret's value: only Writer stores it and puts it in the environment of approved run_python runs that use the network. You only use the name."
    };
}

/// A refusal reads the secret's name and value; it must never quote the value.
pub type Check = fn(id: &str, value: &str) -> Result<(), String>;

/// One kind of reader of secrets.
#[derive(Debug, Clone, Copy)]
pub struct Consumer {
    /// Stored in the `access` lists.
    pub id: &'static str,
    /// The toggle's label in Settings.
    pub label: &'static str,
    /// Can this secret be granted to the consumer? (the agent needs an env-shaped name and a
    /// value long enough to be scrubbed). Turning a consumer off never calls it.
    pub check: Check,
    /// A grant of this consumer may be limited to some projects (the agent's: a card's grant is
    /// for its chat's project). The store keeps the list; no code names the consumer for it.
    pub scoped_by_project: bool,
}

/// A consumer that takes any secret.
pub fn any_secret(_: &str, _: &str) -> Result<(), String> {
    Ok(())
}

/// The rules for a secret's name and value (`shared/secret-rules.json`, also read by the web side).
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rules {
    pub env_name_max_length: usize,
    pub id_max_length: usize,
    pub agent_min_value_bytes: usize,
    /// The least characters of the password of an export (`secret_export`).
    pub export_password_min_chars: usize,
    /// The longest shell rule "Always allow" keeps, in characters (the permission card offers no
    /// "Always allow" for a longer one).
    pub shell_rule_max_chars: usize,
    pub reserved_names: Vec<String>,
    pub reserved_prefixes: Vec<String>,
}

pub fn rules() -> &'static Rules {
    static RULES: std::sync::OnceLock<Rules> = std::sync::OnceLock::new();
    RULES.get_or_init(|| {
        serde_json::from_str(include_str!("../../shared/secret-rules.json"))
            .expect("shared/secret-rules.json")
    })
}

/// An environment-variable-shaped name: `^[A-Z][A-Z0-9_]*$` up to the shared length, such as
/// `JIRA_TOKEN`. The one rule a secret an agent may use, and a request for one, must meet; also
/// what a plugin may never create (those names belong to the user and the agent).
pub fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= rules().env_name_max_length
        && chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// A name the sandbox sets in a run's environment itself (`HOME`, `PATH`, `LC_*`...): a secret
/// under it would override Writer's own value, so it is never handed to a run.
pub fn is_reserved_name(name: &str) -> bool {
    let r = rules();
    r.reserved_names.iter().any(|n| n == name)
        || r.reserved_prefixes
            .iter()
            .any(|p| name.starts_with(p.as_str()))
}

/// Names in a list parameter, one per line (commas and spaces also separate), without duplicates
/// and in the order given. Shape is not checked here: the consumer's own rule does that.
pub fn split_names(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|n| !n.is_empty())
    {
        if !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn cases() -> Value {
        serde_json::from_str::<Value>(include_str!("../../shared/secret-rules.json")).unwrap()
            ["cases"]
            .clone()
    }

    /// The same cases the web side runs (`src/lib/secrets-client.ts`).
    #[test]
    fn the_shared_name_cases_hold_and_the_regex_agrees_with_the_code() {
        let shape: Value =
            serde_json::from_str(include_str!("../../shared/secret-rules.json")).unwrap();
        let re = regex_lite::Regex::new(shape["envName"].as_str().unwrap()).unwrap();
        for c in cases()["envNames"].as_array().unwrap() {
            let name = c["name"].as_str().unwrap();
            let ok = c["ok"].as_bool().unwrap();
            assert_eq!(is_env_name(name), ok, "{name}");
            // the regex is the shape; the length cap is the rest of the rule
            if ok {
                assert!(re.is_match(name), "{name}");
            }
        }
    }

    #[test]
    fn the_sandbox_variables_are_reserved() {
        for n in [
            "HOME",
            "TMPDIR",
            "PATH",
            "LANG",
            "TZ",
            "LC_ALL",
            "UV_CACHE_DIR",
            "PYTHONPATH",
        ] {
            assert!(is_reserved_name(n), "{n}");
        }
        assert!(!is_reserved_name("JIRA_TOKEN") && !is_reserved_name("HOMEPAGE_TOKEN"));
    }

    #[test]
    fn every_variable_the_sandbox_sets_is_reserved() {
        for n in crate::pysandbox::env_names_set_by_the_sandbox() {
            assert!(
                is_reserved_name(&n),
                "{n} is set by the sandbox but not reserved"
            );
        }
    }
}
