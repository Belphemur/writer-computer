//! The `gateway.*` settings as the core reads them (SPECs/server-mode-spec.md §7).
//! No I/O: the feature glue reads each key through the one host/settings layer and builds this.

use crate::agent::events::AgentPermissionMode;
use crate::config::ConfigValue;
use serde::{Deserialize, Serialize};

/// The one key table for the gateway settings: the schema fragment is the source of defaults,
/// bounds and types, and this table is what the reader/writer/engine/control code use.
pub mod keys {
    pub const HOMESERVER: &str = "gateway.homeserver";
    pub const BOT_USER: &str = "gateway.bot-user";
    pub const ALLOWLIST: &str = "gateway.allowlist";
    pub const DEFAULT_PROJECT: &str = "gateway.default-project";
    pub const DEFAULT_AGENT: &str = "gateway.default-agent";
    pub const DEFAULT_MODEL: &str = "gateway.default-model";
    pub const DEFAULT_MODEL_BACKEND: &str = "gateway.default-model-backend";
    pub const COMMAND_APPROVALS: &str = "gateway.command-approvals";
    pub const APPROVAL_TIMEOUT: &str = "gateway.approval-timeout";
    /// The feature switch (host-wide, outside the gateway fragment).
    pub const ENABLED: &str = "features.gateway.enabled";
    /// The host's agent setting the gateway lets the user change (outside the gateway fragment:
    /// its options and default are the agent feature's schema).
    pub const PERMISSION_MODE: &str = "agent.permission-mode";

    /// Every `gateway.*` key the schema fragment declares.
    #[cfg(test)]
    pub const ALL: &[&str] = &[
        HOMESERVER,
        BOT_USER,
        ALLOWLIST,
        DEFAULT_PROJECT,
        DEFAULT_AGENT,
        DEFAULT_MODEL,
        DEFAULT_MODEL_BACKEND,
        COMMAND_APPROVALS,
        APPROVAL_TIMEOUT,
    ];

    /// Every `gateway.*` string setting (one `GatewayConfig` field each).
    #[cfg(test)]
    pub const STRING_KEYS: &[&str] = &[
        HOMESERVER,
        BOT_USER,
        DEFAULT_PROJECT,
        DEFAULT_AGENT,
        DEFAULT_MODEL,
        DEFAULT_MODEL_BACKEND,
    ];
}

/// The `gateway.approval-timeout` bounds and default, read once from the feature's settings
/// schema fragment (the one source of defaults and bounds, shared with `ConfigSet` validation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalTimeoutSpec {
    pub default_secs: u64,
    pub min_secs: u64,
    pub max_secs: u64,
}

pub fn approval_timeout_spec() -> ApprovalTimeoutSpec {
    static SPEC: std::sync::OnceLock<ApprovalTimeoutSpec> = std::sync::OnceLock::new();
    *SPEC.get_or_init(|| {
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../../settings.schema.json"))
                .expect("gateway settings.schema.json is valid");
        let entry = raw
            .get("settings")
            .and_then(serde_json::Value::as_array)
            .and_then(|list| {
                list.iter().find(|e| {
                    e.get("key").and_then(|k| k.as_str()) == Some("gateway.approval-timeout")
                })
            })
            .expect("gateway settings schema declares gateway.approval-timeout");
        let secs = |key: &str| {
            entry
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or_else(|| panic!("gateway.approval-timeout has a {key}"))
        };
        ApprovalTimeoutSpec {
            default_secs: secs("default"),
            min_secs: secs("min"),
            max_secs: secs("max"),
        }
    })
}

/// Seconds an unanswered approval or question waits before it is denied (the schema default).
pub fn default_approval_timeout_secs() -> u64 {
    approval_timeout_spec().default_secs
}

/// The host's `agent.permission-mode` as a session starts with it: the stored value, else (absent
/// or not a known mode) the agent schema's default. The one reader of the setting on a host.
pub fn permission_mode(get: impl Fn(&str) -> Option<ConfigValue>) -> AgentPermissionMode {
    let parse = |v: ConfigValue| {
        let name = v.as_str()?.trim().to_string();
        serde_json::from_value(serde_json::Value::String(name)).ok()
    };
    get(keys::PERMISSION_MODE)
        .and_then(parse)
        .or_else(|| crate::config::schema_default(keys::PERMISSION_MODE).and_then(parse))
        .unwrap_or(AgentPermissionMode::Manual)
}

/// The `agent.permission-mode` option `name` means, whatever its case (a phone keyboard
/// capitalises), or `None`. The options are the agent settings schema's.
pub fn permission_mode_option(name: &str) -> Option<&'static str> {
    crate::config::schema_options(keys::PERMISSION_MODE)
        .iter()
        .map(String::as_str)
        .find(|option| option.eq_ignore_ascii_case(name.trim()))
}

/// What a permission mode does with a file edit, in the few words `/mode` answers with (a test asks
/// for one per option of the schema). Only edits: no mode decides a shell command of a host chat,
/// [`GatewayConfig::command_words`] says what does.
pub fn permission_mode_words(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "manual" => "asks before editing files",
        "acceptEdits" => "edits files without asking",
        "plan" => "plans only, edits no files",
        "auto" => "makes routine edits without asking, asks before risky ones",
        // Claude Code denies what it would ask about in this mode; OpenCode runs it as manual
        "dontAsk" => "Claude refuses edits instead of asking, other agents ask first",
        _ => return None,
    })
}

/// Writes the host settings a Matrix command changes (`/project`, `/agent`, `/model`, `/pair`).
/// The feature glue writes through the host's normal settings path; tests record the calls.
pub trait SettingsWriter: Send + Sync {
    fn set_string(&self, key: &str, value: &str) -> Result<(), String>;
    /// Add `user` to the host's allowlist as it is at that moment, under the lock every settings
    /// write takes, so nobody else's entry changes. `listed`: they were on it when this was asked
    /// for, so they are not added again when they are gone from it. `false`: they were removed.
    fn allow_user(&self, user: &str, listed: bool) -> Result<bool, String>;
    /// Is `user` on the host's allowlist now?
    fn allows(&self, user: &str) -> bool;
    /// Write several string settings in one host mutation when the host supports it.
    fn set_strings(&self, entries: &[(&str, &str)]) -> Result<(), String> {
        for (key, value) in entries {
            self.set_string(key, value)?;
        }
        Ok(())
    }
}

/// Does the stored allowlist name `user`?
pub fn lists(stored: Option<&ConfigValue>, user: &str) -> bool {
    matches!(stored, Some(ConfigValue::List(users)) if users.iter().any(|u| u == user))
}

/// [`SettingsWriter::allow_user`] on the stored allowlist: whether `user` is allowed after it, and
/// the list to write when it changes.
pub fn with_user(
    stored: Option<&ConfigValue>,
    user: &str,
    listed: bool,
) -> (bool, Option<ConfigValue>) {
    if lists(stored, user) || listed {
        return (lists(stored, user), None);
    }
    let mut users = match stored {
        Some(ConfigValue::List(users)) => users.clone(),
        _ => Vec::new(),
    };
    users.push(user.to_string());
    (true, Some(ConfigValue::List(users)))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayConfig {
    pub homeserver: String,
    pub bot_user: String,
    pub allowlist: Vec<String>,
    pub default_project: String,
    pub default_agent: String,
    pub default_model: String,
    pub default_model_backend: String,
    pub command_approvals: bool,
    pub approval_timeout_secs: u64,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            homeserver: String::new(),
            bot_user: String::new(),
            allowlist: Vec::new(),
            default_project: String::new(),
            default_agent: String::new(),
            default_model: String::new(),
            default_model_backend: String::new(),
            command_approvals: false,
            approval_timeout_secs: default_approval_timeout_secs(),
        }
    }
}

impl GatewayConfig {
    /// Build from any settings lookup (the desktop `Settings` layer, or a host's global view).
    pub fn from_lookup(get: impl Fn(&str) -> Option<ConfigValue>) -> Self {
        let s = |key: &str| {
            get(key)
                .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
                .unwrap_or_default()
        };
        let b = |key: &str| get(key).and_then(|v| v.as_bool()).unwrap_or(false);
        let timeout_spec = approval_timeout_spec();
        let n = |key: &str| {
            get(key)
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite())
                .map(|n| n.clamp(timeout_spec.min_secs as f64, timeout_spec.max_secs as f64) as u64)
                .unwrap_or(timeout_spec.default_secs)
        };
        let allowlist = get(keys::ALLOWLIST)
            .and_then(|v| match v {
                ConfigValue::List(list) => Some(
                    list.into_iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect(),
                ),
                ConfigValue::String(s) => s
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .into(),
                _ => None,
            })
            .unwrap_or_default();
        Self {
            homeserver: s(keys::HOMESERVER),
            bot_user: s(keys::BOT_USER),
            allowlist,
            default_project: s(keys::DEFAULT_PROJECT),
            default_agent: s(keys::DEFAULT_AGENT),
            default_model: s(keys::DEFAULT_MODEL),
            default_model_backend: s(keys::DEFAULT_MODEL_BACKEND),
            command_approvals: b(keys::COMMAND_APPROVALS),
            approval_timeout_secs: n(keys::APPROVAL_TIMEOUT),
        }
    }

    /// The one mapping from a persisted string setting key to its config field.
    fn string_mut(&mut self, key: &str) -> Option<&mut String> {
        Some(match key {
            keys::HOMESERVER => &mut self.homeserver,
            keys::BOT_USER => &mut self.bot_user,
            keys::DEFAULT_PROJECT => &mut self.default_project,
            keys::DEFAULT_AGENT => &mut self.default_agent,
            keys::DEFAULT_MODEL => &mut self.default_model,
            keys::DEFAULT_MODEL_BACKEND => &mut self.default_model_backend,
            _ => return None,
        })
    }

    /// Set a string setting's field; false when the key is not a string setting.
    pub fn apply_setting_string(&mut self, key: &str, value: &str) -> bool {
        let Some(field) = self.string_mut(key) else {
            return false;
        };
        *field = value.to_string();
        true
    }

    /// The write of `value` failed: back to what `before` had, unless it was changed again since.
    pub fn undo_setting_string(&mut self, key: &str, value: &str, before: &mut Self) {
        if let (Some(field), Some(old)) = (self.string_mut(key), before.string_mut(key)) {
            if field == value {
                field.clone_from(old);
            }
        }
    }

    /// What becomes of a shell command of a host chat, whatever the permission mode: the shell gate
    /// decides it by `gateway.command-approvals` alone (`ShellPolicy::Gateway`).
    pub fn command_words(&self) -> &'static str {
        if self.command_approvals {
            "No shell command runs without your approval."
        } else {
            "Shell commands are refused."
        }
    }

    /// Has the bot account's homeserver and user id; without both the feature stays idle.
    pub fn is_configured(&self) -> bool {
        !self.homeserver.is_empty() && !self.bot_user.is_empty()
    }

    /// Is `user` in the allowlist (exact Matrix user id)?
    pub fn allowed(&self, user: &str) -> bool {
        self.allowlist.iter().any(|u| u == user)
    }

    /// Add a user id once.
    pub fn allow_once(&mut self, user: &str) {
        if !self.allowed(user) {
            self.allowlist.push(user.to_string());
        }
    }

    pub fn approval_timeout_ms(&self) -> u64 {
        self.approval_timeout_secs.saturating_mul(1000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, ConfigValue)]) -> impl Fn(&str) -> Option<ConfigValue> {
        let map: HashMap<String, ConfigValue> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        move |key: &str| map.get(key).cloned()
    }

    #[test]
    fn defaults_are_off_and_unconfigured() {
        let c = GatewayConfig::from_lookup(|_| None);
        assert_eq!(c, GatewayConfig::default());
        assert!(!c.is_configured());
        assert!(!c.command_approvals);
        assert_eq!(
            c.approval_timeout_secs,
            approval_timeout_spec().default_secs
        );
        assert!(c.allowlist.is_empty());
    }

    #[test]
    fn reads_all_keys_and_trims() {
        let c = GatewayConfig::from_lookup(lookup(&[
            (
                "gateway.homeserver",
                ConfigValue::String("https://m.example".into()),
            ),
            (
                "gateway.bot-user",
                ConfigValue::String("@bot:m.example".into()),
            ),
            (
                "gateway.allowlist",
                ConfigValue::List(vec![
                    " @a:m.example ".into(),
                    "".into(),
                    "@b:m.example".into(),
                ]),
            ),
            (
                "gateway.default-project",
                ConfigValue::String("Demo".into()),
            ),
            (
                "gateway.default-agent",
                ConfigValue::String("opencode".into()),
            ),
            ("gateway.default-model", ConfigValue::String("m1".into())),
            ("gateway.command-approvals", ConfigValue::Bool(true)),
            ("gateway.approval-timeout", ConfigValue::Number(90.0)),
        ]));
        assert!(c.is_configured());
        assert!(c.allowed("@a:m.example"));
        assert!(!c.allowed("@c:m.example"));
        assert_eq!(c.allowlist, ["@a:m.example", "@b:m.example"]);
        assert_eq!(c.default_project, "Demo");
        assert_eq!(c.default_agent, "opencode");
        assert_eq!(c.default_model, "m1");
        assert!(c.command_approvals);
        assert_eq!(c.approval_timeout_secs, 90);
    }

    #[test]
    fn every_permission_mode_option_of_the_agent_schema_is_a_mode_and_a_bad_value_is_the_default() {
        let options = crate::config::schema_options(keys::PERMISSION_MODE);
        assert!(options.len() > 1, "{options:?}");
        for option in options {
            let mode = permission_mode(lookup(&[(
                keys::PERMISSION_MODE,
                ConfigValue::String(option.clone()),
            )]));
            assert_eq!(mode.as_cli_arg(), option);
            assert!(permission_mode_words(option).is_some(), "{option}");
            assert_eq!(
                permission_mode_option(&format!(" {} ", option.to_uppercase())),
                Some(option.as_str())
            );
        }
        assert_eq!(permission_mode_option("bypassPermissions"), None);
        let bad = permission_mode(lookup(&[(
            keys::PERMISSION_MODE,
            ConfigValue::String("nope".into()),
        )]));
        assert_eq!(bad, permission_mode(|_| None));
        assert_eq!(bad, AgentPermissionMode::Manual);
    }

    #[test]
    fn allow_once_does_not_duplicate() {
        let mut c = GatewayConfig::default();
        c.allow_once("@a:m");
        c.allow_once("@a:m");
        assert_eq!(c.allowlist, ["@a:m"]);
    }
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    #[test]
    fn the_timeout_spec_matches_the_settings_schema_fragment() {
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../../settings.schema.json")).unwrap();
        let entry = raw["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["key"] == "gateway.approval-timeout")
            .unwrap();
        let spec = approval_timeout_spec();
        assert_eq!(spec.default_secs, entry["default"].as_u64().unwrap());
        assert_eq!(spec.min_secs, entry["min"].as_u64().unwrap());
        assert_eq!(spec.max_secs, entry["max"].as_u64().unwrap());
        assert_eq!(spec.default_secs, 300);
        assert_eq!(spec.min_secs, 10);
        assert_eq!(spec.max_secs, 3600);
    }
}
