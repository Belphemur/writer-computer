//! The pure `gateway.*` control command handling (SPECs/server-mode-spec.md §4.3): config
//! get/set through the host's normal settings path, login argument parsing and the reply
//! shapes. The feature glue wires a host settings store and the running engine; the control
//! command table reaches it only through the registry.

use super::config::{
    approval_timeout_spec, keys, permission_mode, permission_mode_option, GatewayConfig,
};
use super::store::IssuedPairingCode;
use super::transport::LoginRequest;
use crate::config::ConfigValue;
use crate::control::protocol::LoginArgs;
pub use crate::control::protocol::{ConfigSet, ConfigView, GatewayStatusData};
use serde_json::{json, Value};

/// The host settings the gateway control commands read and write (the normal settings path).
pub trait SettingsIo {
    fn get(&self, key: &str) -> Option<ConfigValue>;
    fn set(&self, key: &str, value: ConfigValue) -> Result<(), String>;
    /// Write several settings in one host mutation. The default writes them in order; a host
    /// with a settings layer overrides it to write all at once.
    fn set_many(&self, entries: &[(String, ConfigValue)]) -> Result<(), String> {
        for (key, value) in entries {
            self.set(key, value.clone())?;
        }
        Ok(())
    }
}

impl ConfigView {
    /// The one reader: the same `GatewayConfig::from_lookup` parser the engine uses, plus the
    /// feature switch. No key, default or clamp is spelled twice.
    pub fn read(io: &dyn SettingsIo) -> Self {
        let config = GatewayConfig::from_lookup(|key| io.get(key));
        Self {
            enabled: io
                .get(keys::ENABLED)
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            homeserver: config.homeserver,
            bot_user: config.bot_user,
            allowlist: config.allowlist,
            default_project: config.default_project,
            default_agent: config.default_agent,
            default_model: config.default_model,
            default_model_backend: config.default_model_backend,
            command_approvals: config.command_approvals,
            approval_timeout: config.approval_timeout_secs,
            permission_mode: Some(permission_mode(|key| io.get(key)).as_cli_arg().to_string()),
        }
    }
}

/// Why `gateway.config.set` refused: client validation or a failed host write (kept distinct so
/// the control layer answers `invalid_args` only for validation and `internal` for writer errors).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSetError {
    Invalid(String),
    Write,
    Internal,
}

impl std::fmt::Display for ConfigSetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigSetError::Invalid(msg) => f.write_str(msg),
            ConfigSetError::Write => f.write_str("the gateway settings could not be saved"),
            ConfigSetError::Internal => f.write_str("the gateway config could not be encoded"),
        }
    }
}

pub fn config_get(io: &dyn SettingsIo) -> Result<Value, String> {
    let view = ConfigView::read(io);
    serde_json::to_value(view).map_err(|_| "the gateway config could not be encoded".to_string())
}

/// Apply a partial `gateway.config.set` object (camelCase fields; unknown fields refused).
/// `features.gateway.enabled` is written last so the feature starts after its config is in
/// place. Test helper only: the control path feeds a typed [`ConfigSet`] to [`config_set_typed`].
#[cfg(test)]
pub fn config_set(io: &dyn SettingsIo, value: &Value) -> Result<Value, String> {
    let set: ConfigSet = serde_json::from_value(value.clone())
        .map_err(|e| format!("invalid gateway config: {e}"))?;
    config_set_typed(io, set, "claude")
        .map(|(view, _)| view)
        .map_err(|e| e.to_string())
}

/// Apply a typed [`ConfigSet`]: validate everything before writing anything. A non-blank
/// `defaultModel` is stored with the backend it belongs to (G15): the explicit
/// `defaultModelBackend`, else `defaultAgent` / the resolved live default `live_default_backend`
/// when omitted; a blank `defaultModel` clears both keys.
pub fn config_set_typed(
    io: &dyn SettingsIo,
    set: ConfigSet,
    live_default_backend: &str,
) -> Result<(Value, bool), ConfigSetError> {
    let mut writes: Vec<(String, ConfigValue)> = Vec::new();
    if let Some(s) = &set.homeserver {
        writes.push((
            keys::HOMESERVER.into(),
            ConfigValue::String(s.trim().to_string()),
        ));
    }
    if let Some(s) = &set.bot_user {
        writes.push((
            keys::BOT_USER.into(),
            ConfigValue::String(s.trim().to_string()),
        ));
    }
    if let Some(entries) = &set.allowlist {
        let mut list = Vec::new();
        for item in entries {
            let s = item.trim();
            if !s.is_empty() && !list.contains(&s.to_string()) {
                list.push(s.to_string());
            }
        }
        writes.push((keys::ALLOWLIST.into(), ConfigValue::List(list)));
    }
    if let Some(s) = &set.default_project {
        writes.push((
            keys::DEFAULT_PROJECT.into(),
            ConfigValue::String(s.trim().to_string()),
        ));
    }
    let agent_choice = set
        .default_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(s) = &set.default_agent {
        writes.push((
            keys::DEFAULT_AGENT.into(),
            ConfigValue::String(s.trim().to_string()),
        ));
    }
    if let Some(model) = &set.default_model {
        let trimmed = model.trim();
        if !trimmed.is_empty() && !crate::agent::session::valid_model_name(trimmed) {
            return Err(ConfigSetError::Invalid(
                "defaultModel is not a valid model name".into(),
            ));
        }
        let backend = if trimmed.is_empty() {
            String::new()
        } else {
            set.default_model_backend
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| agent_choice.map(str::to_string))
                .unwrap_or_else(|| live_default_backend.trim().to_string())
        };
        writes.push((
            keys::DEFAULT_MODEL.into(),
            ConfigValue::String(trimmed.to_string()),
        ));
        writes.push((
            keys::DEFAULT_MODEL_BACKEND.into(),
            ConfigValue::String(backend),
        ));
    } else if let Some(backend) = &set.default_model_backend {
        // the model/backend pair is one unit (G15): a lone backend rebinds the stored model; with
        // no model stored the backend is ignored rather than left half-updated
        let existing = io.get(keys::DEFAULT_MODEL).and_then(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        if let Some(model) = existing {
            writes.push((keys::DEFAULT_MODEL.into(), ConfigValue::String(model)));
            writes.push((
                keys::DEFAULT_MODEL_BACKEND.into(),
                ConfigValue::String(backend.trim().to_string()),
            ));
        }
    }
    if let Some(on) = set.command_approvals {
        writes.push((keys::COMMAND_APPROVALS.into(), ConfigValue::Bool(on)));
    }
    if let Some(n) = set.approval_timeout {
        let spec = approval_timeout_spec();
        if !(spec.min_secs..=spec.max_secs).contains(&n) {
            return Err(ConfigSetError::Invalid(format!(
                "approvalTimeout must be {}..{} seconds",
                spec.min_secs, spec.max_secs
            )));
        }
        writes.push((keys::APPROVAL_TIMEOUT.into(), ConfigValue::Number(n as f64)));
    }
    if let Some(name) = &set.permission_mode {
        let Some(mode) = permission_mode_option(name) else {
            return Err(ConfigSetError::Invalid(format!(
                "permissionMode must be one of {}",
                crate::config::schema_options(keys::PERMISSION_MODE).join(", ")
            )));
        };
        writes.push((
            keys::PERMISSION_MODE.into(),
            ConfigValue::String(mode.to_string()),
        ));
    }
    if let Some(on) = set.enabled {
        writes.push((keys::ENABLED.into(), ConfigValue::Bool(on)));
    }
    let wrote = !writes.is_empty();
    if wrote {
        io.set_many(&writes).map_err(|_| ConfigSetError::Write)?;
    }
    config_get(io)
        .map(|view| (view, wrote))
        .map_err(|_| ConfigSetError::Internal)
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
        // no session is open to ask
        logged_in: None,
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
        fail_key: Mutex<Option<String>>,
    }

    impl SettingsIo for MemSettings {
        fn get(&self, key: &str) -> Option<ConfigValue> {
            self.map.lock().get(key).cloned()
        }
        fn set(&self, key: &str, value: ConfigValue) -> Result<(), String> {
            if self.fail_key.lock().as_deref() == Some(key) {
                return Err("settings write failed".into());
            }
            let mut g = self.map.lock();
            g.insert(key.to_string(), value);
            Ok(())
        }
        fn set_many(&self, entries: &[(String, ConfigValue)]) -> Result<(), String> {
            let mut next = self.map.lock().clone();
            for (key, value) in entries {
                if self.fail_key.lock().as_deref() == Some(key.as_str()) {
                    return Err("settings write failed".into());
                }
                next.insert(key.clone(), value.clone());
            }
            *self.map.lock() = next;
            Ok(())
        }
    }

    #[test]
    fn every_schema_key_round_trips_through_config_set_and_from_lookup() {
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../../settings.schema.json")).unwrap();
        let mut schema_keys: Vec<String> = schema["settings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["key"].as_str().unwrap().to_string())
            .collect();
        schema_keys.sort();
        let mut table: Vec<String> = keys::ALL.iter().map(|k| k.to_string()).collect();
        table.sort();
        assert_eq!(
            schema_keys, table,
            "the key table must match the schema fragment"
        );

        let io = MemSettings::default();
        let set = ConfigSet {
            enabled: Some(true),
            homeserver: Some(" https://m.example ".into()),
            bot_user: Some(" @bot:m.example ".into()),
            allowlist: Some(vec![" @a:m.example ".into(), "@a:m.example".into()]),
            default_project: Some("Alpha".into()),
            default_agent: Some("claude".into()),
            default_model: Some("m1".into()),
            default_model_backend: Some("claude".into()),
            command_approvals: Some(true),
            approval_timeout: Some(90),
            permission_mode: Some("acceptEdits".into()),
        };
        let _ = config_set_typed(&io, set, "opencode").unwrap();
        for key in keys::ALL {
            assert!(io.get(key).is_some(), "schema key {key} was not written");
        }
        assert_eq!(
            io.get(keys::PERMISSION_MODE),
            Some(ConfigValue::String("acceptEdits".into()))
        );
        let cfg = GatewayConfig::from_lookup(|k| io.get(k));
        assert_eq!(cfg.homeserver, "https://m.example");
        assert_eq!(cfg.bot_user, "@bot:m.example");
        assert_eq!(cfg.allowlist, vec!["@a:m.example".to_string()]);
        assert_eq!(cfg.default_project, "Alpha");
        assert_eq!(cfg.default_agent, "claude");
        assert_eq!(cfg.default_model, "m1");
        assert_eq!(cfg.default_model_backend, "claude");
        assert!(cfg.command_approvals);
        assert_eq!(cfg.approval_timeout_secs, 90);
        // every engine SettingString key maps to a config field
        let mut engine_cfg = GatewayConfig::default();
        for key in keys::STRING_KEYS {
            assert!(engine_cfg.apply_setting_string(key, "value"), "{key}");
        }
        assert_eq!(engine_cfg.homeserver, "value");
        assert_eq!(engine_cfg.bot_user, "value");
        assert_eq!(engine_cfg.default_project, "value");
        assert_eq!(engine_cfg.default_agent, "value");
        assert_eq!(engine_cfg.default_model, "value");
        assert_eq!(engine_cfg.default_model_backend, "value");
        assert!(engine_cfg.apply_setting_list(keys::ALLOWLIST, &["@a:m.example".into()]));
        assert_eq!(engine_cfg.allowlist, vec!["@a:m.example".to_string()]);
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
        assert_eq!(io.get(keys::ENABLED), Some(ConfigValue::Bool(true)));
    }

    #[test]
    fn a_config_set_failing_midway_writes_no_key() {
        let io = MemSettings::default();
        let before = config_get(&io).unwrap();
        *io.fail_key.lock() = Some(keys::BOT_USER.into());
        let err = config_set_typed(
            &io,
            ConfigSet {
                enabled: Some(true),
                homeserver: Some("https://m.example".into()),
                bot_user: Some("@bot:m.example".into()),
                ..Default::default()
            },
            "claude",
        )
        .unwrap_err();
        assert!(matches!(err, ConfigSetError::Write));
        assert!(!err.to_string().is_empty());
        assert_eq!(config_get(&io).unwrap(), before, "nothing was written");
        assert!(io.get(keys::HOMESERVER).is_none());
        assert!(io.get(keys::ENABLED).is_none());
        *io.fail_key.lock() = None;
        let (ok, wrote) = config_set_typed(
            &io,
            ConfigSet {
                enabled: Some(true),
                homeserver: Some("https://m.example".into()),
                bot_user: Some("@bot:m.example".into()),
                ..Default::default()
            },
            "claude",
        )
        .unwrap();
        assert!(wrote);
        assert_eq!(ok["enabled"], true);
        assert_eq!(ok["homeserver"], "https://m.example");
        assert_eq!(ok["botUser"], "@bot:m.example");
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
    fn config_view_and_gateway_config_agree_including_a_comma_allowlist() {
        let io = MemSettings::default();
        io.set(
            keys::ALLOWLIST,
            ConfigValue::String(" @a:m.example , @b:m.example ,".into()),
        )
        .unwrap();
        io.set(
            keys::HOMESERVER,
            ConfigValue::String(" https://m.example ".into()),
        )
        .unwrap();
        io.set(keys::APPROVAL_TIMEOUT, ConfigValue::Number(90.0))
            .unwrap();
        io.set(
            keys::DEFAULT_MODEL_BACKEND,
            ConfigValue::String("claude".into()),
        )
        .unwrap();
        let parsed = GatewayConfig::from_lookup(|k| io.get(k));
        let view = ConfigView::read(&io);
        assert_eq!(view.homeserver, parsed.homeserver);
        assert_eq!(view.allowlist, parsed.allowlist);
        assert_eq!(view.allowlist, vec!["@a:m.example", "@b:m.example"]);
        assert_eq!(view.approval_timeout, parsed.approval_timeout_secs);
        assert_eq!(view.command_approvals, parsed.command_approvals);
        assert_eq!(view.default_model_backend, parsed.default_model_backend);
        assert_eq!(view.default_model_backend, "claude");
    }

    #[test]
    fn config_view_and_set_carry_every_gateway_config_field() {
        // The wire shapes are twins of GatewayConfig: every field serializes under the same
        // name (the timeout loses the `_secs` suffix on the wire), so adding a config field
        // without the wire shape fails here.
        let mut value = serde_json::to_value(GatewayConfig::default()).unwrap();
        let timeout = value
            .as_object_mut()
            .unwrap()
            .remove("approvalTimeoutSecs")
            .expect("GatewayConfig carries approvalTimeoutSecs");
        value["enabled"] = json!(false);
        value["approvalTimeout"] = timeout;
        let view: ConfigView = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(view.default_model_backend, "");
        let set: ConfigSet = serde_json::from_value(value).unwrap();
        assert_eq!(set.default_model_backend, Some(String::new()));
    }

    #[test]
    fn config_set_stores_the_default_model_with_its_backend_and_clears_both() {
        let io = MemSettings::default();
        // explicit default agent binds the model to that backend
        let v = config_set(
            &io,
            &json!({"defaultModel": "m2", "defaultAgent": "claude"}),
        )
        .unwrap();
        assert_eq!(v["defaultModel"], "m2");
        assert_eq!(v["defaultModelBackend"], "claude");
        // omitted backend falls back to the resolved live default (passed by the caller)
        let io2 = MemSettings::default();
        let (v, _) = config_set_typed(
            &io2,
            ConfigSet {
                default_model: Some("m3".into()),
                ..Default::default()
            },
            "opencode",
        )
        .unwrap();
        assert_eq!(v["defaultModel"], "m3");
        assert_eq!(v["defaultModelBackend"], "opencode");
        // an explicit defaultModelBackend wins over the default agent
        let io3 = MemSettings::default();
        let v = config_set(
            &io3,
            &json!({"defaultModel": "m4", "defaultModelBackend": "claude", "defaultAgent": "opencode"}),
        )
        .unwrap();
        assert_eq!(v["defaultModelBackend"], "claude");
        // clearing the model clears both keys
        let v = config_set(&io, &json!({"defaultModel": ""})).unwrap();
        assert_eq!(v["defaultModel"], "");
        assert_eq!(v["defaultModelBackend"], "");
        assert_eq!(
            io.get(keys::DEFAULT_MODEL_BACKEND),
            Some(ConfigValue::String(String::new()))
        );
    }

    #[test]
    fn a_lone_default_model_backend_never_leaves_a_half_updated_pair() {
        let io = MemSettings::default();
        config_set(
            &io,
            &json!({"defaultModel": "m1", "defaultModelBackend": "claude"}),
        )
        .unwrap();
        // with a stored model the backend alone rebinds the pair together
        let (v, _) = config_set_typed(
            &io,
            ConfigSet {
                default_model: None,
                default_model_backend: Some("opencode".into()),
                ..Default::default()
            },
            "claude",
        )
        .unwrap();
        assert_eq!(v["defaultModel"], "m1");
        assert_eq!(v["defaultModelBackend"], "opencode");
        let view = ConfigView::read(&io);
        assert_eq!(view.default_model, "m1");
        assert_eq!(view.default_model_backend, "opencode");
        let stored = GatewayConfig::from_lookup(|k| io.get(k));
        assert_eq!(stored.default_model, view.default_model);
        assert_eq!(stored.default_model_backend, view.default_model_backend);
        // with no stored model the lone backend is ignored, never half-written
        let empty = MemSettings::default();
        let (v, _) = config_set_typed(
            &empty,
            ConfigSet {
                default_model: None,
                default_model_backend: Some("opencode".into()),
                ..Default::default()
            },
            "claude",
        )
        .unwrap();
        assert_eq!(v["defaultModel"], "");
        assert_eq!(v["defaultModelBackend"], "");
        assert!(empty.get(keys::DEFAULT_MODEL_BACKEND).is_none());
    }

    #[test]
    fn default_model_refuses_unsafe_names_before_writing_any_key() {
        let io = MemSettings::default();
        let before = config_get(&io).unwrap();
        for bad in ["--x", "a\nb"] {
            let err = config_set_typed(
                &io,
                ConfigSet {
                    default_model: Some(bad.into()),
                    default_model_backend: Some("claude".into()),
                    enabled: Some(true),
                    ..Default::default()
                },
                "claude",
            )
            .unwrap_err();
            assert!(
                matches!(err, ConfigSetError::Invalid(_)),
                "{bad:?}: {err:?}"
            );
            assert_eq!(config_get(&io).unwrap(), before, "nothing was written");
            assert!(io.get(keys::DEFAULT_MODEL).is_none());
            assert!(io.get(keys::DEFAULT_MODEL_BACKEND).is_none());
            assert!(io.get(keys::ENABLED).is_none());
        }
        config_set(&io, &json!({"defaultModel": "m1"})).unwrap();
        let cleared = config_set(&io, &json!({"defaultModel": "   "})).unwrap();
        assert_eq!(cleared["defaultModel"], "");
        assert_eq!(cleared["defaultModelBackend"], "");
        assert_eq!(
            io.get(keys::DEFAULT_MODEL_BACKEND),
            Some(ConfigValue::String(String::new()))
        );
    }

    #[test]
    fn approval_timeout_bounds_match_the_schema_and_config_view_round_trips() {
        let io = MemSettings::default();
        for bad in [5u64, 86400] {
            let err = config_set(&io, &json!({ "approvalTimeout": bad })).unwrap_err();
            assert!(err.contains("10..3600"), "{err}");
            assert!(io.get(keys::APPROVAL_TIMEOUT).is_none());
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
                flow_id: Some("flow-1".into()),
            }),
            allowlist: vec!["@a:m.example".into()],
            rooms: 2,
            logged_in: Some(true),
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
        // an older host does not say, and the desktop passes that on as it is
        assert_eq!(partial.logged_in, None);
        assert!(status_value(&partial).unwrap().get("loggedIn").is_none());
    }

    #[test]
    fn off_status_reports_off_with_allowlist_only() {
        let io = MemSettings::default();
        io.set(keys::ALLOWLIST, ConfigValue::List(vec!["@a:m".into()]))
            .unwrap();
        let st = off_status(&io);
        assert_eq!(st.state, "off");
        assert_eq!(st.allowlist, vec!["@a:m"]);
        assert_eq!(st.rooms, 0);
        assert!(st.sas.is_none());
    }
}
