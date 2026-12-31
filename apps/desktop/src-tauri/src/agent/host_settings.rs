//! The host's `agent.*` settings as a chat the host starts itself takes them (the pane reads the same
//! keys on the desktop and sends them with `agent_start`). Tauri-free.

use super::backend::SettingKeys;
use super::events::{AgentMemory, AgentPermissionMode, AgentSettings, Effort};
use crate::config::ConfigValue;
use crate::features::host::Host;

/// How much a chat may do without asking.
pub const PERMISSION_MODE: &str = "agent.permission-mode";

/// The host's `agent.permission-mode` as a session starts with it: the stored value, else (absent
/// or not a known mode) the agent schema's default. The one reader of the setting on a host.
pub fn permission_mode(get: impl Fn(&str) -> Option<ConfigValue>) -> AgentPermissionMode {
    let parse = |v: ConfigValue| {
        let name = v.as_str()?.trim().to_string();
        serde_json::from_value(serde_json::Value::String(name)).ok()
    };
    get(PERMISSION_MODE)
        .and_then(parse)
        .or_else(|| crate::config::schema_default(PERMISSION_MODE).and_then(parse))
        .unwrap_or(AgentPermissionMode::Manual)
}

/// The host's `agent.*` settings as the agent core's `AgentSettings` (the same keys the desktop
/// pane sends in `agent_start`; the program, the model and the effort are the backend's own,
/// `keys`). Nothing overrides the host's permission mode.
pub fn host_agent_settings(host: &dyn Host, keys: &SettingKeys) -> AgentSettings {
    agent_settings_from(keys, |key| host.global_setting(key))
}

/// The host's permission mode, the same for every backend.
pub fn host_permission_mode(host: &dyn Host) -> AgentPermissionMode {
    permission_mode(|key| host.global_setting(key))
}

/// Build [`AgentSettings`] from a settings lookup, which answers an absent key with the default of
/// the agent feature's schema (`Host::global_setting`: `agent.*` is in the host's schema).
pub fn agent_settings_from(
    keys: &SettingKeys,
    get: impl Fn(&str) -> Option<ConfigValue>,
) -> AgentSettings {
    let string = |key: &str| get(key).and_then(|v| v.text());
    let list = |key: &str| get(key).map(|v| v.list()).unwrap_or_default();
    let boolean = |key: &str| get(key).and_then(|v| v.as_bool()).unwrap_or(false);
    let effort = string(&keys.effort).and_then(|s| match s.as_str() {
        "low" => Some(Effort::Low),
        "medium" => Some(Effort::Medium),
        "high" => Some(Effort::High),
        "xhigh" => Some(Effort::Xhigh),
        "max" => Some(Effort::Max),
        _ => None,
    });
    let memory = match string("agent.memory").as_deref() {
        Some("vault") => AgentMemory::Vault,
        Some("off") => AgentMemory::Off,
        _ => AgentMemory::Default,
    };
    AgentSettings {
        binary_path: string(&keys.binary_path),
        model: string(&keys.model),
        effort,
        permission_mode: permission_mode(&get),
        allowed_tools: list("agent.allowed-tools"),
        disallowed_tools: list("agent.disallowed-tools"),
        orchestrate: boolean("agent.orchestrate"),
        show_thinking: boolean("agent.show-thinking"),
        auto_reload: boolean("agent.auto-reload"),
        memory,
        tier_models: Default::default(),
    }
}
