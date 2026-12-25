//! The pure `gateway.*` control command handling (SPECs/server-mode-spec.md §4.3): config
//! get/set through the host's normal settings path, login argument parsing and the reply
//! shapes. The feature glue wires a host settings store and the running engine; the control
//! command table reaches it only through the registry.

use super::config::GatewayConfig;
use super::engine::GatewayStatusData;
use super::store::IssuedPairingCode;
use super::transport::LoginRequest;
use crate::config::ConfigValue;
use serde::Serialize;
use serde_json::{json, Value};

/// The host settings the gateway control commands read and write (the normal settings path).
pub trait SettingsIo {
    fn get(&self, key: &str) -> Option<ConfigValue>;
    fn set(&self, key: &str, value: ConfigValue) -> Result<(), String>;
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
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
                .map(|n| n.max(1.0) as u64)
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

/// Apply a partial `gateway.config.set` object (camelCase fields; unknown fields refused).
/// `features.gateway.enabled` is written last so the feature starts after its config is in
/// place.
pub fn config_set(io: &dyn SettingsIo, value: &Value) -> Result<Value, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "gateway config must be an object".to_string())?;
    let mut writes: Vec<(String, ConfigValue)> = Vec::new();
    let mut enabled: Option<bool> = None;
    // validate everything before writing anything
    for (key, val) in obj {
        match key.as_str() {
            "enabled" => {
                enabled = Some(
                    val.as_bool()
                        .ok_or_else(|| "enabled must be a boolean".to_string())?,
                );
            }
            "homeserver" => {
                let s = val
                    .as_str()
                    .ok_or_else(|| "homeserver must be a string".to_string())?;
                writes.push((
                    "gateway.homeserver".into(),
                    ConfigValue::String(s.trim().to_string()),
                ));
            }
            "botUser" => {
                let s = val
                    .as_str()
                    .ok_or_else(|| "botUser must be a string".to_string())?;
                writes.push((
                    "gateway.bot-user".into(),
                    ConfigValue::String(s.trim().to_string()),
                ));
            }
            "allowlist" => {
                let arr = val
                    .as_array()
                    .ok_or_else(|| "allowlist must be a list".to_string())?;
                let mut list = Vec::new();
                for item in arr {
                    let s = item
                        .as_str()
                        .ok_or_else(|| "allowlist entries must be user ids".to_string())?;
                    let s = s.trim();
                    if !s.is_empty() && !list.contains(&s.to_string()) {
                        list.push(s.to_string());
                    }
                }
                writes.push(("gateway.allowlist".into(), ConfigValue::List(list)));
            }
            "defaultProject" => {
                writes.push((
                    "gateway.default-project".into(),
                    ConfigValue::String(
                        val.as_str()
                            .ok_or_else(|| "defaultProject must be a string".to_string())?
                            .trim()
                            .to_string(),
                    ),
                ));
            }
            "defaultAgent" => {
                writes.push((
                    "gateway.default-agent".into(),
                    ConfigValue::String(
                        val.as_str()
                            .ok_or_else(|| "defaultAgent must be a string".to_string())?
                            .trim()
                            .to_string(),
                    ),
                ));
            }
            "defaultModel" => {
                writes.push((
                    "gateway.default-model".into(),
                    ConfigValue::String(
                        val.as_str()
                            .ok_or_else(|| "defaultModel must be a string".to_string())?
                            .trim()
                            .to_string(),
                    ),
                ));
            }
            "commandApprovals" => {
                writes.push((
                    "gateway.command-approvals".into(),
                    ConfigValue::Bool(
                        val.as_bool()
                            .ok_or_else(|| "commandApprovals must be a boolean".to_string())?,
                    ),
                ));
            }
            "approvalTimeout" => {
                let n = val
                    .as_f64()
                    .filter(|n| n.is_finite() && *n >= 1.0 && *n <= 86_400.0)
                    .ok_or_else(|| "approvalTimeout must be 1..86400 seconds".to_string())?;
                writes.push((
                    "gateway.approval-timeout".into(),
                    ConfigValue::Number(n.round()),
                ));
            }
            other => return Err(format!("unknown field: {other}")),
        }
    }
    for (key, value) in writes {
        io.set(&key, value)?;
    }
    if let Some(on) = enabled {
        io.set("features.gateway.enabled", ConfigValue::Bool(on))?;
    }
    config_get(io)
}

pub fn parse_login(value: &Value) -> Result<LoginRequest, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "login arguments must be an object".to_string())?;
    let mut homeserver = None;
    let mut user = None;
    let mut password = None;
    let mut access_token = None;
    for (key, val) in obj {
        match key.as_str() {
            "homeserver" => {
                homeserver = Some(
                    val.as_str()
                        .ok_or_else(|| "homeserver must be a string".to_string())?
                        .to_string(),
                )
            }
            "user" => {
                user = Some(
                    val.as_str()
                        .ok_or_else(|| "user must be a string".to_string())?
                        .to_string(),
                )
            }
            "password" => {
                if !val.is_null() {
                    password = Some(
                        val.as_str()
                            .ok_or_else(|| "password must be a string".to_string())?
                            .to_string(),
                    );
                }
            }
            "accessToken" => {
                if !val.is_null() {
                    access_token = Some(
                        val.as_str()
                            .ok_or_else(|| "accessToken must be a string".to_string())?
                            .to_string(),
                    );
                }
            }
            other => return Err(format!("unknown field: {other}")),
        }
    }
    let homeserver = homeserver
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "homeserver is required".to_string())?;
    let user = user
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "user is required".to_string())?;
    if password.as_deref().is_none_or(str::is_empty)
        && access_token.as_deref().is_none_or(str::is_empty)
    {
        return Err("password or accessToken is required".to_string());
    }
    Ok(LoginRequest {
        homeserver: homeserver.trim().to_string(),
        user: user.trim().to_string(),
        password: password.filter(|s| !s.is_empty()),
        access_token: access_token.filter(|s| !s.is_empty()),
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
        let req = parse_login(&json!({
            "homeserver": "https://m.example",
            "user": "@bot:m.example",
            "password": "pw"
        }))
        .unwrap();
        assert_eq!(req.homeserver, "https://m.example");
        assert_eq!(req.password.as_deref(), Some("pw"));
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("pw"));
        assert!(parse_login(&json!({"homeserver": "https://m", "user": "@b:m"})).is_err());
        assert!(
            parse_login(&json!({"homeserver": "x", "user": "y", "password": "p", "z": 1})).is_err()
        );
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
