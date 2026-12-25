//! The `gateway.*` settings as the core reads them (SPECs/server-mode-spec.md §7).
//! No I/O: the feature glue reads each key through the one host/settings layer and builds this.

use crate::config::ConfigValue;
use serde::{Deserialize, Serialize};

/// Seconds an unanswered approval or question waits before it is denied (the schema default).
pub const DEFAULT_APPROVAL_TIMEOUT_SECS: u64 = 300;
/// The `gateway.approval-timeout` bounds (the settings schema's `min`/`max`).
pub const APPROVAL_TIMEOUT_MIN_SECS: u64 = 10;
pub const APPROVAL_TIMEOUT_MAX_SECS: u64 = 3600;

/// Writes the host settings a Matrix command changes (`/project`, `/agent`, `/model`, `/pair`).
/// The feature glue writes through the host's normal settings path; tests record the calls.
pub trait SettingsWriter: Send + Sync {
    fn set_string(&self, key: &str, value: &str) -> Result<(), String>;
    fn set_list(&self, key: &str, values: &[String]) -> Result<(), String>;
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
            command_approvals: false,
            approval_timeout_secs: DEFAULT_APPROVAL_TIMEOUT_SECS,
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
        let n = |key: &str| {
            get(key)
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite())
                .map(|n| {
                    n.clamp(
                        APPROVAL_TIMEOUT_MIN_SECS as f64,
                        APPROVAL_TIMEOUT_MAX_SECS as f64,
                    ) as u64
                })
                .unwrap_or(DEFAULT_APPROVAL_TIMEOUT_SECS)
        };
        let allowlist = get("gateway.allowlist")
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
            homeserver: s("gateway.homeserver"),
            bot_user: s("gateway.bot-user"),
            allowlist,
            default_project: s("gateway.default-project"),
            default_agent: s("gateway.default-agent"),
            default_model: s("gateway.default-model"),
            command_approvals: b("gateway.command-approvals"),
            approval_timeout_secs: n("gateway.approval-timeout"),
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
        assert_eq!(c.approval_timeout_secs, 300);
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
    fn allow_once_does_not_duplicate() {
        let mut c = GatewayConfig::default();
        c.allow_once("@a:m");
        c.allow_once("@a:m");
        assert_eq!(c.allowlist, ["@a:m"]);
    }
}
