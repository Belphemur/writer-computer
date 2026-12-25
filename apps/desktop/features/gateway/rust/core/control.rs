//! The pure `gateway.*` control command handling (SPECs/server-mode-spec.md §4.3): config
//! get/set through the host's normal settings path, login argument parsing and the reply
//! shapes. The feature glue wires a host settings store and the running engine; the control
//! command table reaches it only through the registry.

use super::config::{GatewayConfig, APPROVAL_TIMEOUT_MAX_SECS, APPROVAL_TIMEOUT_MIN_SECS};
use super::engine::GatewayStatusData;
use super::store::IssuedPairingCode;
use super::transport::LoginRequest;
use crate::config::ConfigValue;
use crate::control::protocol::LoginArgs;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The host settings the gateway control commands read and write (the normal settings path).
pub trait SettingsIo {
    fn get(&self, key: &str) -> Option<ConfigValue>;
    fn set(&self, key: &str, value: ConfigValue) -> Result<(), String>;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConfigView {
    pub enabled: bool,
    pub homeserver: String,
    pub bot_user: String,
    pub allowlist: Vec<String>,
    pub default_project: String,
    pub default_agent: String,
    pub default_model: String,
    pub command_approvals: bool,
    pub approval_timeout: u64,
}

impl ConfigView {
    pub fn read(io: &dyn SettingsIo) -> Self {
        let config = GatewayConfig {
            homeserver: string(io, "gateway.homeserver"),
            bot_user: string(io, "gateway.bot-user"),
            allowlist: match io.get("gateway.allowlist") {
                Some(ConfigValue::List(l)) => l
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
                _ => Vec::new(),
            },
            default_project: string(io, "gateway.default-project"),
            default_agent: string(io, "gateway.default-agent"),
            default_model: string(io, "gateway.default-model"),
            command_approvals: io
                .get("gateway.command-approvals")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            approval_timeout_secs: io
                .get("gateway.approval-timeout")
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite())
                .map(|n| {
                    n.clamp(
                        APPROVAL_TIMEOUT_MIN_SECS as f64,
                        APPROVAL_TIMEOUT_MAX_SECS as f64,
                    ) as u64
                })
                .unwrap_or(super::config::DEFAULT_APPROVAL_TIMEOUT_SECS),
        };
        Self {
            enabled: io
                .get("features.gateway.enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            homeserver: config.homeserver,
            bot_user: config.bot_user,
            allowlist: config.allowlist,
            default_project: config.default_project,
            default_agent: config.default_agent,
            default_model: config.default_model,
            command_approvals: config.command_approvals,
            approval_timeout: config.approval_timeout_secs,
        }
    }
}

fn string(io: &dyn SettingsIo, key: &str) -> String {
    io.get(key)
        .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
        .unwrap_or_default()
}

pub fn config_get(io: &dyn SettingsIo) -> Result<Value, String> {
    let view = ConfigView::read(io);
    serde_json::to_value(view).map_err(|_| "the gateway config could not be encoded".to_string())
}

/// The one typed `gateway.config.set` argument shape (camelCase fields; unknown fields refused).
/// The control command's `Args` and `config_set` share this one field list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfigSet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homeserver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowlist: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_approvals: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_timeout: Option<u64>,
}

/// Apply a partial `gateway.config.set` object (camelCase fields; unknown fields refused).
/// `features.gateway.enabled` is written last so the feature starts after its config is in
/// place.
pub fn config_set(io: &dyn SettingsIo, value: &Value) -> Result<Value, String> {
    let set: ConfigSet = serde_json::from_value(value.clone())
        .map_err(|e| format!("invalid gateway config: {e}"))?;
    config_set_typed(io, set)
}

/// Apply a typed [`ConfigSet`]: validate everything before writing anything.
pub fn config_set_typed(io: &dyn SettingsIo, set: ConfigSet) -> Result<Value, String> {
    let mut writes: Vec<(String, ConfigValue)> = Vec::new();
    if let Some(s) = set.homeserver {
        writes.push((
            "gateway.homeserver".into(),
            ConfigValue::String(s.trim().to_string()),
        ));
    }
    if let Some(s) = set.bot_user {
        writes.push((
            "gateway.bot-user".into(),
            ConfigValue::String(s.trim().to_string()),
        ));
    }
    if let Some(entries) = set.allowlist {
        let mut list = Vec::new();
        for item in entries {
            let s = item.trim();
            if !s.is_empty() && !list.contains(&s.to_string()) {
                list.push(s.to_string());
            }
        }
        writes.push(("gateway.allowlist".into(), ConfigValue::List(list)));
    }
    if let Some(s) = set.default_project {
        writes.push((
            "gateway.default-project".into(),
            ConfigValue::String(s.trim().to_string()),
        ));
    }
    if let Some(s) = set.default_agent {
        writes.push((
            "gateway.default-agent".into(),
            ConfigValue::String(s.trim().to_string()),
        ));
    }
    if let Some(s) = set.default_model {
        writes.push((
            "gateway.default-model".into(),
            ConfigValue::String(s.trim().to_string()),
        ));
    }
    if let Some(on) = set.command_approvals {
        writes.push(("gateway.command-approvals".into(), ConfigValue::Bool(on)));
    }
    if let Some(n) = set.approval_timeout {
        if !(APPROVAL_TIMEOUT_MIN_SECS..=APPROVAL_TIMEOUT_MAX_SECS).contains(&n) {
            return Err(format!(
                "approvalTimeout must be {}..{} seconds",
                APPROVAL_TIMEOUT_MIN_SECS, APPROVAL_TIMEOUT_MAX_SECS
            ));
        }
        writes.push((
            "gateway.approval-timeout".into(),
            ConfigValue::Number(n as f64),
        ));
    }
    for (key, value) in writes {
        io.set(&key, value)?;
    }
    if let Some(on) = set.enabled {
        io.set("features.gateway.enabled", ConfigValue::Bool(on))?;
    }
    config_get(io)
}

/// Turn the typed control login arguments into the transport's login request (secrets exposed
/// only here, never through a `Value`).
pub fn parse_login(args: &LoginArgs) -> Result<LoginRequest, String> {
    let homeserver = args.homeserver.trim();
    if homeserver.is_empty() {
        return Err("homeserver is required".to_string());
    }
    let user = args.user.trim();
    if user.is_empty() {
        return Err("user is required".to_string());
    }
    let password = args
        .password
        .as_ref()
        .map(|s| s.expose().to_string())
        .filter(|s| !s.is_empty());
    let access_token = args
        .access_token
        .as_ref()
        .map(|s| s.expose().to_string())
        .filter(|s| !s.is_empty());
    if password.is_none() && access_token.is_none() {
        return Err("password or accessToken is required".to_string());
    }
    Ok(LoginRequest {
        homeserver: homeserver.to_string(),
        user: user.to_string(),
        password,
        access_token,
    })
}

pub fn pairing_reply(issued: &IssuedPairingCode) -> Value {
    json!({
        "code": issued.code,
        "expiresAt": issued.expires_at_ms,
    })
}

/// `gateway.status` off (the feature is not live): state off, allowlist from the host settings,
/// no rooms, no error.
pub fn off_status(io: &dyn SettingsIo) -> GatewayStatusData {
    GatewayStatusData {
        state: "off".to_string(),
        sas: None,
        allowlist: ConfigView::read(io).allowlist,
        rooms: 0,
        last_error: None,
    }
}

pub fn status_value(status: &GatewayStatusData) -> Result<Value, String> {
    serde_json::to_value(status).map_err(|_| "the gateway status could not be encoded".to_string())
}

pub fn ok_reply() -> Value {
    json!({ "ok": true })
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MemSettings {
        map: Mutex<HashMap<String, ConfigValue>>,
    }

    impl SettingsIo for MemSettings {
        fn get(&self, key: &str) -> Option<ConfigValue> {
            self.map.lock().get(key).cloned()
        }
        fn set(&self, key: &str, value: ConfigValue) -> Result<(), String> {
            let mut g = self.map.lock();
            g.insert(key.to_string(), value);
            Ok(())
        }
    }

    #[test]
    fn config_get_and_partial_set_round_trip() {
        let io = MemSettings::default();
        let v = config_get(&io).unwrap();
        assert_eq!(v["enabled"], false);
        assert_eq!(v["approvalTimeout"], 300);
        assert_eq!(v["allowlist"], json!([]));
        let v = config_set(
            &io,
            &json!({
                "homeserver": "https://m.example",
                "botUser": "@bot:m.example",
                "allowlist": [" @a:m.example ", "@a:m.example", "@b:m.example"],
                "commandApprovals": true,
                "approvalTimeout": 90,
                "defaultAgent": "opencode"
            }),
        )
        .unwrap();
        assert_eq!(v["homeserver"], "https://m.example");
        assert_eq!(v["allowlist"], json!(["@a:m.example", "@b:m.example"]));
        assert_eq!(v["commandApprovals"], true);
        assert_eq!(v["approvalTimeout"], 90);
        assert_eq!(v["enabled"], false);
        // a second partial patch keeps the rest and enables
        let v = config_set(&io, &json!({ "enabled": true })).unwrap();
        assert_eq!(v["enabled"], true);
        assert_eq!(v["botUser"], "@bot:m.example");
        // unknown key and bad types are refused before any write
        assert!(config_set(&io, &json!({ "nope": 1 })).is_err());
        assert!(config_set(&io, &json!({ "allowlist": "x" })).is_err());
        assert!(config_set(&io, &json!({ "approvalTimeout": 0 })).is_err());
        assert_eq!(
            io.get("features.gateway.enabled"),
            Some(ConfigValue::Bool(true))
        );
    }

    #[test]
    fn login_args_parse_and_never_debug_secrets() {
        use crate::control::protocol::SecretWire;
        let args = LoginArgs {
            homeserver: "https://m.example".into(),
            user: "@bot:m.example".into(),
            password: Some(SecretWire::new("sentinel-pw")),
            access_token: None,
        };
        let dbg = format!("{args:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("sentinel-pw"));
        let req = parse_login(&args).unwrap();
        assert_eq!(req.homeserver, "https://m.example");
        assert_eq!(req.password.as_deref(), Some("sentinel-pw"));
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("sentinel-pw"));
        assert!(parse_login(&LoginArgs {
            homeserver: "https://m".into(),
            user: "@b:m".into(),
            password: None,
            access_token: None,
        })
        .is_err());
        // unknown fields are refused by the typed deserialization
        assert!(serde_json::from_value::<LoginArgs>(json!({
            "homeserver": "x", "user": "y", "password": "p", "z": 1
        }))
        .is_err());
    }

    #[test]
    fn approval_timeout_bounds_match_the_schema_and_config_view_round_trips() {
        let io = MemSettings::default();
        for bad in [5u64, 86400] {
            let err = config_set(&io, &json!({ "approvalTimeout": bad })).unwrap_err();
            assert!(err.contains("10..3600"), "{err}");
            assert!(io.get("gateway.approval-timeout").is_none());
        }
        for ok in [10u64, 3600] {
            let v = config_set(&io, &json!({ "approvalTimeout": ok })).unwrap();
            assert_eq!(v["approvalTimeout"], ok);
        }
        let view = ConfigView::read(&io);
        let json = serde_json::to_value(&view).unwrap();
        let back: ConfigView = serde_json::from_value(json).unwrap();
        assert_eq!(back, view);
    }

    #[test]
    fn gateway_status_round_trips_through_the_control_reply() {
        use super::super::transport::{EmojiEntry, SasInfo};
        let status = GatewayStatusData {
            state: "connected".into(),
            sas: Some(SasInfo {
                emojis: vec![EmojiEntry {
                    symbol: "🐶".into(),
                    description: "Dog".into(),
                }],
                decimals: [1, 2, 3],
                emoji_line: "🐶".into(),
                description_line: "Dog".into(),
                user_id: Some("@alice:m.example".into()),
                device_id: Some("USERDEV".into()),
            }),
            allowlist: vec!["@a:m.example".into()],
            rooms: 2,
            last_error: Some("network".into()),
        };
        let v = status_value(&status).unwrap();
        let back: GatewayStatusData = serde_json::from_value(v).unwrap();
        assert_eq!(back, status);
        // a partial status (host.info fallback) deserializes with defaults
        let partial: GatewayStatusData = serde_json::from_value(json!({"state": "off"})).unwrap();
        assert_eq!(partial.state, "off");
        assert!(partial.allowlist.is_empty());
        assert_eq!(partial.rooms, 0);
    }

    #[test]
    fn off_status_reports_off_with_allowlist_only() {
        let io = MemSettings::default();
        io.set("gateway.allowlist", ConfigValue::List(vec!["@a:m".into()]))
            .unwrap();
        let st = off_status(&io);
        assert_eq!(st.state, "off");
        assert_eq!(st.allowlist, vec!["@a:m"]);
        assert_eq!(st.rooms, 0);
        assert!(st.sas.is_none());
    }
}
