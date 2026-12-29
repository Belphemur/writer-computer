use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// A value parsed from a Ghostty-style config file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConfigValue {
    Bool(bool),
    Number(f64),
    String(String),
    List(Vec<String>),
}

impl ConfigValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            ConfigValue::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            ConfigValue::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            ConfigValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

/// Serialize a ConfigValue back to its plain-text representation.
fn value_to_string(value: &ConfigValue) -> String {
    match value {
        ConfigValue::Bool(b) => b.to_string(),
        ConfigValue::Number(n) => {
            if *n == (*n as i64) as f64 {
                (*n as i64).to_string()
            } else {
                n.to_string()
            }
        }
        ConfigValue::String(s) => s.clone(),
        ConfigValue::List(_) => String::new(), // Lists are serialized as repeated keys
    }
}

/// Parse a value string into a typed ConfigValue.
fn parse_value(s: &str) -> ConfigValue {
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        return ConfigValue::Bool(true);
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return ConfigValue::Bool(false);
    }
    if let Ok(n) = trimmed.parse::<f64>() {
        // Only treat as number if it's a valid finite number
        if n.is_finite() {
            return ConfigValue::Number(n);
        }
    }
    ConfigValue::String(trimmed.to_string())
}

/// Parse a Ghostty-style config string into a key-value map.
/// - Lines starting with # are comments
/// - Blank lines are ignored
/// - Format: `key = value`
/// - Repeated keys accumulate into a List
/// - A key whose default is a List is a List whatever the number of occurrences: one line is a
///   list of one (a blank value is an empty list), never a plain string, so every reader (Rust and
///   the web) sees the same type. Keys with no default (or read without `defaults`) keep the
///   plain rule: one occurrence is a scalar.
fn parse_config_with_defaults(
    content: &str,
    defaults: Option<&HashMap<String, ConfigValue>>,
) -> HashMap<String, ConfigValue> {
    let mut map: HashMap<String, ConfigValue> = HashMap::new();
    let mut list_keys: HashMap<String, Vec<String>> = HashMap::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let key = key.trim().to_string();
            let value_str = value.trim().to_string();

            if matches!(
                defaults.and_then(|values| values.get(&key)),
                Some(ConfigValue::List(_))
            ) {
                let list = list_keys.entry(key).or_default();
                if !value_str.is_empty() {
                    list.push(value_str);
                }
            } else if let Some(list) = list_keys.get_mut(&key) {
                // Already seen this key — it's a list
                list.push(value_str);
            } else if let Some(previous) = map.remove(&key) {
                // Second occurrence — convert to list
                let first = match previous {
                    ConfigValue::String(s) => s,
                    ConfigValue::Number(n) => {
                        if n == (n as i64) as f64 {
                            (n as i64).to_string()
                        } else {
                            n.to_string()
                        }
                    }
                    ConfigValue::Bool(b) => b.to_string(),
                    ConfigValue::List(l) => l.join(", "),
                };
                list_keys.insert(key, vec![first, value_str]);
            } else {
                let value = if matches!(
                    defaults.and_then(|values| values.get(&key)),
                    Some(ConfigValue::String(_))
                ) {
                    ConfigValue::String(value_str)
                } else {
                    parse_value(&value_str)
                };
                map.insert(key, value);
            }
        }
    }

    // Convert accumulated list keys into ConfigValue::List
    for (key, values) in list_keys {
        map.insert(key, ConfigValue::List(values));
    }

    map
}

#[cfg(test)]
pub fn parse_config(content: &str) -> HashMap<String, ConfigValue> {
    parse_config_with_defaults(content, None)
}

/// The lines of one setting: a line per list item, one line otherwise. An empty list is one blank
/// line (`key = `), which reads back as the empty list of a key whose default is a list: leaving it
/// out would bring the default back, so an explicit "none" (every rule cleared) would not survive
/// the next write.
fn push_entries(out: &mut String, key: &str, value: &ConfigValue) {
    match value {
        ConfigValue::List(items) if items.is_empty() => out.push_str(&format!("{key} = \n")),
        ConfigValue::List(items) => {
            for item in items {
                out.push_str(&format!("{key} = {item}\n"));
            }
        }
        _ => out.push_str(&format!("{key} = {}\n", value_to_string(value))),
    }
}

/// Serialize a config map back to plain-text, preserving comments and
/// structure from the original content. New keys are appended at the end.
pub fn serialize_config(values: &HashMap<String, ConfigValue>, original: &str) -> String {
    let mut result = String::new();
    let mut written_keys: std::collections::HashSet<String> = std::collections::HashSet::new();

    for line in original.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            result.push_str(line);
            result.push('\n');
            continue;
        }
        if let Some((key, _)) = trimmed.split_once('=') {
            let key = key.trim().to_string();
            if written_keys.contains(&key) {
                // Skip duplicate lines for list keys — we already wrote them all
                continue;
            }
            if let Some(value) = values.get(&key) {
                push_entries(&mut result, &key, value);
                written_keys.insert(key);
            }
            // If key is not in values, it was removed — skip the line
        } else {
            // Unrecognized line — preserve as-is
            result.push_str(line);
            result.push('\n');
        }
    }

    // Append any new keys not in the original
    for (key, value) in values {
        if !written_keys.contains(key) {
            push_entries(&mut result, key, value);
        }
    }

    result
}

/// Remove a key from a config file's text, preserving other content.
pub fn remove_key_from_config(key: &str, original: &str) -> String {
    let mut result = String::new();
    for line in original.lines() {
        let trimmed = line.trim();
        if let Some((k, _)) = trimmed.split_once('=') {
            if k.trim() == key {
                continue; // Skip this line
            }
        }
        result.push_str(line);
        result.push('\n');
    }
    result
}

/// All desktop settings with their defaults, derived from `settings.schema.json`.
pub fn default_settings() -> HashMap<String, ConfigValue> {
    default_settings_with(crate::features::HostKind::Desktop)
}

/// [`default_settings`] for one host kind's schema (the view `HostKind::runs_feature` gives it).
pub fn default_settings_with(host_kind: crate::features::HostKind) -> HashMap<String, ConfigValue> {
    settings_schema_with(host_kind)
        .into_iter()
        .map(|d| (d.key, d.default))
        .collect()
}

/// The settings schema definition used by the frontend for rendering controls.
/// Loaded from `apps/desktop/shared/settings.schema.json` — single source of
/// truth per `docs/consolidation.md`. Do not declare defaults, labels, or types
/// anywhere else.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingDef {
    pub key: String,
    pub label: String,
    pub description: String,
    pub category: String,
    #[serde(rename = "type")]
    pub value_type: String, // "string" | "number" | "boolean" | "enum" | "list" | "color" | "range" | "font" | "terminal"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>, // enum + list
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>, // range
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>, // range
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>, // range
    /// CSS custom property name (e.g. `--writer-editor-font-size`) that the
    /// frontend should mirror this setting's value into. Optional.
    #[serde(rename = "cssVar", default, skip_serializing_if = "Option::is_none")]
    pub css_var: Option<String>,
    /// Format applied to the value before pushing to `cssVar`. `"px"` appends
    /// a px unit; `"raw"` (or omitted) uses the value as-is.
    #[serde(rename = "cssFormat", default, skip_serializing_if = "Option::is_none")]
    pub css_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalize: Option<SettingNormalization>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<SettingScope>,
    /// The OS family the setting applies to; Settings lists it there only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<SettingPlatform>,
    /// Show the row only while another setting has this value (Settings hides it otherwise).
    #[serde(rename = "showWhen", default, skip_serializing_if = "Option::is_none")]
    pub show_when: Option<SettingCondition>,
    /// Display labels for an enum's options (the stored value stays the option string).
    #[serde(
        rename = "optionLabels",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub option_labels: Option<HashMap<String, String>>,
    pub default: ConfigValue,
}

/// `showWhen`: the key of another setting and the value that shows the row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingCondition {
    pub key: String,
    pub equals: ConfigValue,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingNormalization {
    Trim,
}

/// Two families, as `platform::Os`: macOS, and everything else (Linux; Windows counts as Linux,
/// which `appliesHere` in `lib/settings-schema.ts` mirrors).
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingPlatform {
    Macos,
    Linux,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingScope {
    /// Never overridden by a vault: one value for the app.
    Global,
    /// Stored in the vault's own config (`.writer/config`) and never in the user's global file, so
    /// every device on the vault agrees: the Settings row writes the workspace layer.
    Workspace,
}

#[derive(Debug, Deserialize)]
struct SettingsSchemaFile {
    settings: Vec<SettingDef>,
}

/// One character of the Line Width setting, in em of the editor font size: the factor in
/// `App.css` (`--writer-editor-max-width`), which `tests/line-width.test.ts` pins.
const CHAR_EM: f64 = 0.57;

const SETTINGS_SCHEMA_JSON: &str = include_str!("../../shared/settings.schema.json");

/// The core file followed by every feature's fragment (`features::settings_fragments_of`): the one
/// merged schema, read identically by `lib/settings-schema.ts`.
fn load_schema(host_kind: crate::features::HostKind) -> Vec<SettingDef> {
    schema_of(crate::features::registry(), host_kind)
}

/// The merged schema for `features`: the core file then the fragments of the features `host_kind`
/// runs (`HostKind::runs_feature`, spec 2.2).
pub(crate) fn schema_of(
    features: &[&'static dyn crate::features::Feature],
    host_kind: crate::features::HostKind,
) -> Vec<SettingDef> {
    std::iter::once(SETTINGS_SCHEMA_JSON)
        .chain(crate::features::settings_fragments_of(features, host_kind))
        .flat_map(|raw| {
            let parsed: SettingsSchemaFile =
                serde_json::from_str(raw).expect("settings schema is malformed");
            parsed.settings
        })
        .collect()
}

/// The desktop settings schema (the view `lib/settings-schema.ts` builds).
pub fn settings_schema() -> Vec<SettingDef> {
    load_schema(crate::features::HostKind::Desktop)
}

/// The settings schema of a host kind: the desktop view excludes `hostOnly` fragments and a
/// child of a `hostOnly` parent; the host view includes only host-runnable features' fragments
/// (gateway.* defaults, normalizers, enum options and bounds).
pub fn settings_schema_with(host_kind: crate::features::HostKind) -> Vec<SettingDef> {
    load_schema(host_kind)
}

/// The schema default of one setting from the merged feature schema (the desktop view carries
/// every registered feature fragment): what a host reader uses for a feature setting while the
/// feature is not host-runnable, from the one settings schema rather than a second parser.
pub fn schema_default(key: &str) -> Option<ConfigValue> {
    schema_def(key).map(|d| d.default.clone())
}

/// The options an enum setting declares in the same schema (empty for any other setting).
pub fn schema_options(key: &str) -> &'static [String] {
    schema_def(key)
        .and_then(|d| d.options.as_deref())
        .unwrap_or_default()
}

fn schema_def(key: &str) -> Option<&'static SettingDef> {
    static DEFS: std::sync::LazyLock<HashMap<String, SettingDef>> =
        std::sync::LazyLock::new(|| {
            settings_schema_with(crate::features::HostKind::Desktop)
                .into_iter()
                .map(|d| (d.key.clone(), d))
                .collect()
        });
    DEFS.get(key)
}

/// One boolean of the global `config` file in `global_config_dir`, read without a [`Settings`]
/// (no migration, nothing written): what the `writer` CLI needs to honour a feature's kill
/// switch. `None` when the file or the key is absent, or the value is not a boolean.
pub fn read_global_bool(global_config_dir: &Path, key: &str) -> Option<bool> {
    read_global_value(global_config_dir, key)?.as_bool()
}

/// [`read_global_bool`] for a string setting (`None` when absent or not a string): what the
/// `writer` CLI needs to read a path-like setting such as the projects archive folder.
pub fn read_global_string(global_config_dir: &Path, key: &str) -> Option<String> {
    read_global_value(global_config_dir, key)?
        .as_str()
        .map(str::to_string)
}

/// The vault's own config file, the workspace layer: `<root>/.writer/config`. The one spelling of
/// the path, for the settings loader and for the code that reads a switch without it.
pub fn workspace_config_path(root: &Path) -> PathBuf {
    root.join(WORKSPACE_CONFIG)
}

const WORKSPACE_CONFIG: &str = ".writer/config";

/// The vault's own config is there and cannot be read: no answer, which is not the defaults.
#[derive(Debug)]
pub struct UnreadableConfig;

impl std::fmt::Display for UnreadableConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The vault's settings file ({WORKSPACE_CONFIG}) cannot be read, so its settings were not changed"
        )
    }
}

impl std::error::Error for UnreadableConfig {}

/// The text of [`workspace_config_path`], `None` when there is none.
fn read_workspace_config(root: &Path) -> Result<Option<String>, UnreadableConfig> {
    crate::vault_ops::read_settings(root, WORKSPACE_CONFIG, u64::MAX).map_err(|_| UnreadableConfig)
}

/// One boolean of the vault's own `config` (`<root>/.writer/config`, the workspace layer), read
/// without a [`Settings`]: what the code that writes a note (the app and the `writer` CLI alike)
/// asks. `None` when the file or the key is absent, or the value is not a boolean.
pub fn read_workspace_bool(root: &Path, key: &str) -> Result<Option<bool>, UnreadableConfig> {
    let Some(raw) = read_workspace_config(root)? else {
        return Ok(None);
    };
    Ok(parse_config_with_defaults(&raw, None)
        .remove(key)
        .and_then(|v| v.as_bool()))
}

/// One value of the global `config` file in `global_config_dir`, whatever its type: what the
/// `writer` CLI reads to honour a feature's settings. `None` when the file or the key is absent.
pub fn read_global_value(global_config_dir: &Path, key: &str) -> Option<ConfigValue> {
    let raw = std::fs::read_to_string(global_config_dir.join("config")).ok()?;
    parse_config_with_defaults(&raw, None).remove(key)
}

/// One setting of window `label` as the app holds it now, read through `f` (`None` when the
/// window is not open or has no settings yet, the key is unset, or `f` does not take its value).
/// The one reader behind [`global_list`], [`global_string`] and [`global_number`]: the agent
/// features read them when they start a chat or answer the menu, so a change in Settings needs no
/// restart of the app. A closed window is never brought back for a read.
pub fn global_value<R: tauri::Runtime, T>(
    app: &tauri::AppHandle<R>,
    label: &str,
    key: &str,
    f: impl FnOnce(&ConfigValue) -> Option<T>,
) -> Option<T> {
    use tauri::Manager;
    let state = app.state::<crate::state::AppState>().get(label)?;
    let guard = state.settings.read();
    guard.as_ref().and_then(|s| s.get(key)).and_then(f)
}

/// A list setting (empty when unset or not a list): the MCP servers switched, the models switched
/// off.
pub fn global_list<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
    key: &str,
) -> Vec<String> {
    global_value(app, label, key, |v| match v {
        ConfigValue::List(l) => Some(l.clone()),
        _ => None,
    })
    .unwrap_or_default()
}

/// A string setting (`None` when unset or not a string): what a command needs to find a backend's
/// program from its `binary_setting`.
pub fn global_string<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
    key: &str,
) -> Option<String> {
    global_value(app, label, key, |v| v.as_str().map(str::to_string))
}

/// [`global_string`], trimmed, and `None` when blank: a path-like setting where blank means unset.
pub fn global_nonblank<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
    key: &str,
) -> Option<String> {
    global_string(app, label, key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// A number setting (`None` when unset or not a number); the caller clamps it.
pub fn global_number<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
    key: &str,
) -> Option<f64> {
    global_value(app, label, key, ConfigValue::as_f64)
}

/// Manages the three-layer settings: defaults → global → workspace.
pub struct Settings {
    /// Which host kind's schema view this settings value holds (`HostKind::runs_feature`).
    host_kind: crate::features::HostKind,
    defaults: HashMap<String, ConfigValue>,
    normalizers: HashMap<String, SettingNormalization>,
    global_only: HashSet<String>,
    global: HashMap<String, ConfigValue>,
    workspace: HashMap<String, ConfigValue>,
    global_raw: String,
    workspace_raw: String,
    global_path: PathBuf,
    workspace_root: Option<PathBuf>,
    /// The vault's config was there and could not be read when it was last loaded: `workspace` is
    /// what it said before (nothing, for a vault just opened) and must not be written over it.
    workspace_unreadable: bool,
}

pub(crate) struct WorkspaceSettingsLayer {
    /// The values and the text they come from; an error for a file that could not be read.
    read: Result<(HashMap<String, ConfigValue>, String), UnreadableConfig>,
    root: PathBuf,
}

pub(crate) struct WorkspaceSettingsLoader {
    defaults: HashMap<String, ConfigValue>,
}

impl WorkspaceSettingsLoader {
    pub(crate) fn read(&self, workspace_root: &Path) -> WorkspaceSettingsLayer {
        let read = read_workspace_config(workspace_root).map(|raw| match raw {
            Some(raw) => (parse_config_with_defaults(&raw, Some(&self.defaults)), raw),
            None => (HashMap::new(), String::new()),
        });
        WorkspaceSettingsLayer {
            read,
            root: workspace_root.to_path_buf(),
        }
    }
}

impl Settings {
    pub fn new(global_config_dir: PathBuf) -> std::io::Result<Self> {
        Self::new_with_schema(global_config_dir, crate::features::HostKind::Desktop)
    }

    /// Builds the settings for `host`'s schema view: `HostKind::Desktop` excludes `hostOnly`
    /// fragments, `HostKind::Host` includes their defaults, normalizers, enums and bounds.
    pub fn new_with_schema(
        global_config_dir: PathBuf,
        host_kind: crate::features::HostKind,
    ) -> std::io::Result<Self> {
        let defaults = default_settings_with(host_kind);
        let schema = settings_schema_with(host_kind);
        let normalizers = schema
            .iter()
            .filter_map(|definition| {
                definition
                    .normalize
                    .map(|normalize| (definition.key.clone(), normalize))
            })
            .collect::<HashMap<_, _>>();
        let global_only = schema
            .iter()
            .filter(|definition| definition.scope == Some(SettingScope::Global))
            .map(|definition| definition.key.clone())
            .collect::<HashSet<_>>();
        let global_path = global_config_dir.join("config");

        let (global_raw, global) = Self::read_global(&global_path, &defaults)?;

        let mut settings = Self {
            host_kind,
            defaults,
            normalizers,
            global_only,
            global,
            workspace: HashMap::new(),
            global_raw,
            workspace_raw: String::new(),
            global_path,
            workspace_root: None,
            workspace_unreadable: false,
        };

        // Migrate from old preferences.json if it exists and config doesn't
        settings.migrate_from_preferences(&global_config_dir)?;
        settings.migrate_theme_fonts()?;
        settings.migrate_editor_width()?;
        settings.migrate_content_width()?;
        settings.migrate_agent_cheap_tier()?;
        settings.migrate_code_files_keys()?;
        settings.migrate_claude_enabled_models()?;

        Ok(settings)
    }

    fn read_global(
        path: &Path,
        defaults: &HashMap<String, ConfigValue>,
    ) -> std::io::Result<(String, HashMap<String, ConfigValue>)> {
        match std::fs::read_to_string(path) {
            Ok(raw) => {
                let parsed = parse_config_with_defaults(&raw, Some(defaults));
                Ok((raw, parsed))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok((String::new(), HashMap::new()))
            }
            Err(error) => Err(error),
        }
    }

    /// One-time migration: font stacks used to be per-mode theme primaries
    /// (`theme.{light,dark}.{ui,editor,mono}-font`); they are now the global
    /// `fonts.*` settings shared by both modes. For each slot, adopt the old
    /// light value (dark as fallback) unless the new key is already set, then
    /// drop the old keys from the global config. Old keys are kept on a failed
    /// write so a later launch can retry.
    fn migrate_theme_fonts(&mut self) -> std::io::Result<()> {
        const FONT_SLOTS: [(&str, &str, &str); 3] = [
            ("fonts.ui", "theme.light.ui-font", "theme.dark.ui-font"),
            (
                "fonts.editor",
                "theme.light.editor-font",
                "theme.dark.editor-font",
            ),
            (
                "fonts.mono",
                "theme.light.mono-font",
                "theme.dark.mono-font",
            ),
        ];
        for (new_key, light_key, dark_key) in FONT_SLOTS {
            let old = self
                .global
                .get(light_key)
                .or_else(|| self.global.get(dark_key))
                .cloned();
            let Some(value) = old else {
                continue;
            };
            if !self.global.contains_key(new_key) {
                self.set_global(new_key, value)?;
            }
            for old_key in [light_key, dark_key] {
                if self.global.contains_key(old_key) {
                    self.reset_global(old_key)?;
                }
            }
        }
        Ok(())
    }

    /// One-time migration: the editor width used to be the two-state enum
    /// `appearance.editor-width` (`full` | `narrow`); it is now the pixel
    /// slider `editor.content-width`. `narrow` was a 720px column and `full`
    /// filled the pane, which maps onto the slider's top end. Unless the new
    /// key is already set, adopt the mapped value, then drop the old key. An
    /// unrecognized old value is simply dropped. The old key is kept on a
    /// failed write so a later launch can retry.
    fn migrate_editor_width(&mut self) -> std::io::Result<()> {
        const OLD_KEY: &str = "appearance.editor-width";
        const NEW_KEY: &str = "editor.content-width";
        let Some(old) = self.global.get(OLD_KEY) else {
            return Ok(());
        };
        let mapped = match old.as_str() {
            Some("narrow") => Some(720.0),
            Some("full") => Some(1600.0),
            _ => None,
        };
        if let Some(width) = mapped {
            if !self.global.contains_key(NEW_KEY) {
                self.set_global(NEW_KEY, ConfigValue::Number(width))?;
            }
        }
        self.reset_global(OLD_KEY)
    }

    /// One-time migration: the pixel slider `editor.content-width` is now the Line Width setting in
    /// characters (`editor.line-width`). The default 734px (or no value) is the new default;
    /// 1600px, the old top end that stood for "fill the pane", is `full`; anything else becomes a
    /// custom width of the same size at the current Font Size and Zoom. Unless the new key is
    /// already set. The mode is written last and the old key dropped after it, so a failed write
    /// leaves the old key for a later launch to retry.
    fn migrate_content_width(&mut self) -> std::io::Result<()> {
        const OLD_KEY: &str = "editor.content-width";
        const MODE_KEY: &str = "editor.line-width";
        const CUSTOM_KEY: &str = "editor.line-width-custom";
        let Some(ConfigValue::Number(px)) = self.global.get(OLD_KEY).cloned() else {
            return self.reset_global_if_set(OLD_KEY);
        };
        if !self.global.contains_key(MODE_KEY) {
            if px >= 1600.0 {
                self.set_global(MODE_KEY, ConfigValue::String("full".into()))?;
            } else if px != 734.0 {
                let number = |key: &str, fallback: f64| match self.get(key) {
                    Some(ConfigValue::Number(n)) => *n,
                    _ => fallback,
                };
                let em = number("editor.font-size", 16.0) * number("editor.zoom", 100.0) / 100.0;
                let (min, max) = self.number_bounds(CUSTOM_KEY);
                let chars = (px / (em * CHAR_EM)).round().clamp(min, max);
                self.set_global(CUSTOM_KEY, ConfigValue::Number(chars))?;
                self.set_global(MODE_KEY, ConfigValue::String("custom".into()))?;
            }
        }
        self.reset_global(OLD_KEY)
    }

    fn reset_global_if_set(&mut self, key: &str) -> std::io::Result<()> {
        if self.global.contains_key(key) {
            self.reset_global(key)?;
        }
        Ok(())
    }

    /// The schema's `min`/`max` of a number setting.
    fn number_bounds(&self, key: &str) -> (f64, f64) {
        let def = settings_schema_with(self.host_kind)
            .into_iter()
            .find(|d| d.key == key);
        let def = def.expect("setting is in the schema");
        (def.min.unwrap_or(f64::MIN), def.max.unwrap_or(f64::MAX))
    }

    /// One-time migration: the sub-agent model (`agent.subagent-model`) and the chat title model
    /// (`agent.title-model`) are now one setting, the Claude cheap tier
    /// (`agent.claude.model-cheap`; ADR "Define agent roles once ..."). Unless the new key is already
    /// set, adopt the old sub-agent model, else the old title model (a blank or `auto` value says
    /// "the default" and is not copied), then drop both old keys. Old keys are kept on a failed
    /// write so a later launch can retry.
    fn migrate_agent_cheap_tier(&mut self) -> std::io::Result<()> {
        const NEW_KEY: &str = "agent.claude.model-cheap";
        const OLD_KEYS: [&str; 2] = ["agent.subagent-model", "agent.title-model"];
        let chosen = OLD_KEYS.iter().find_map(|key| {
            let value = self.global.get(*key)?.as_str()?.trim();
            (!value.is_empty() && !value.eq_ignore_ascii_case("auto")).then(|| value.to_string())
        });
        if let Some(model) = chosen {
            if !self.global.contains_key(NEW_KEY) {
                self.set_global(NEW_KEY, ConfigValue::String(model))?;
            }
        }
        for key in OLD_KEYS {
            if self.global.contains_key(key) {
                self.reset_global(key)?;
            }
        }
        Ok(())
    }

    /// One-time migration: the code-file settings moved into the feature `code-files` fragment and
    /// took its prefix (`files.code-extensions` -> `code-files.extensions`, ...). Unless the new key
    /// is already set, adopt the old value, then drop the old key. Only the global file moves; a
    /// workspace override of `editor.code-word-wrap` is not renamed. A failed write keeps the old
    /// key so a later launch can retry.
    fn migrate_code_files_keys(&mut self) -> std::io::Result<()> {
        const RENAMED: [(&str, &str); 4] = [
            ("files.code-extensions", "code-files.extensions"),
            ("files.ignored-folders", "code-files.ignored-folders"),
            ("files.show-agent-folders", "code-files.show-agent-folders"),
            ("editor.code-word-wrap", "code-files.word-wrap"),
        ];
        for (old, new) in RENAMED {
            let Some(value) = self.global.get(old).cloned() else {
                continue;
            };
            if !self.global.contains_key(new) {
                self.set_global(new, value)?;
            }
            self.reset_global(old)?;
        }
        Ok(())
    }

    /// One-time migration: Claude's models come from the CLI now, on unless switched off, so the
    /// allowlist `agent.enabled-models` (default `default, opus, sonnet, haiku`) becomes two lists
    /// (no live list is known here, so "listed" means the allowlist's own default aliases):
    /// `agent.claude.disabled-models` holds the listed aliases the user took out, and
    /// `agent.claude.custom-models` every other name they had put in (a pinned version or a name of
    /// their own, still passed as `--model`). Without the old key nothing changes (a user who never
    /// touched it has nothing switched off). The old key is dropped; a new list already set keeps its entries and the old ones are added after them.
    /// A failed write keeps the old key so a later launch can retry.
    fn migrate_claude_enabled_models(&mut self) -> std::io::Result<()> {
        const OLD_KEY: &str = "agent.enabled-models";
        const DISABLED: &str = "agent.claude.disabled-models";
        const CUSTOM: &str = "agent.claude.custom-models";
        const LISTED: [&str; 3] = ["opus", "sonnet", "haiku"];
        let Some(old) = self.global.get(OLD_KEY).cloned() else {
            return Ok(());
        };
        // the old key has no default any more: a list is repeated keys and a single entry reads
        // back as a plain string
        let enabled: Option<Vec<String>> = match &old {
            ConfigValue::List(l) => Some(l.clone()),
            ConfigValue::String(s) => Some(vec![s.clone()]),
            _ => None,
        };
        if let Some(enabled) = enabled {
            let on = |name: &str| enabled.iter().any(|e| e == name);
            let disabled: Vec<String> = LISTED
                .iter()
                .filter(|name| !on(name))
                .map(|name| name.to_string())
                .collect();
            let mut custom: Vec<String> = Vec::new();
            for name in &enabled {
                let known = name == "default" || LISTED.contains(&name.as_str());
                if !known && !name.trim().is_empty() && !custom.contains(name) {
                    custom.push(name.clone());
                }
            }
            for (key, derived) in [(DISABLED, disabled), (CUSTOM, custom)] {
                // a list already set (by a build that wrote the new keys) keeps its entries; the
                // old allowlist's are added after them
                let mut merged: Vec<String> = match self.global.get(key) {
                    Some(ConfigValue::List(l)) => l.clone(),
                    _ => Vec::new(),
                };
                let had = merged.len();
                for name in derived {
                    if !merged.contains(&name) {
                        merged.push(name);
                    }
                }
                if merged.len() > had {
                    self.set_global(key, ConfigValue::List(merged))?;
                }
            }
        }
        self.reset_global(OLD_KEY)
    }

    /// One-time migration: read theme from old `preferences.json` (tauri-plugin-store format)
    /// and write it into the new config file. Removes the old file after migration.
    fn migrate_from_preferences(&mut self, app_data_dir: &Path) -> std::io::Result<()> {
        let prefs_path = app_data_dir.join("preferences.json");
        // Only migrate if the global config doesn't already have a theme set
        if self.global.contains_key("appearance.theme") {
            // Old file exists but we already have settings — just clean up
            return match std::fs::remove_file(&prefs_path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            };
        }
        let data = match std::fs::read_to_string(&prefs_path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&data) {
            if let Some(theme) = json.get("theme").and_then(|v| v.as_str()) {
                self.set_global("appearance.theme", ConfigValue::String(theme.to_string()))?;
            }
        }
        std::fs::remove_file(&prefs_path)
    }

    /// Load workspace-level config from `{workspace_root}/.writer/config`.
    #[cfg(test)]
    pub fn load_workspace(&mut self, workspace_root: &Path) {
        let layer = self.workspace_loader().read(workspace_root);
        self.install_workspace_layer(layer);
    }

    /// Snapshot immutable parser inputs while the settings lock is held; the
    /// returned loader performs filesystem I/O without retaining that lock.
    pub(crate) fn workspace_loader(&self) -> WorkspaceSettingsLoader {
        WorkspaceSettingsLoader {
            defaults: self.defaults.clone(),
        }
    }

    /// Takes in what the vault's config says. One that could not be read changes nothing for the
    /// vault that is open: its last known settings stay in force, and no setting is written until
    /// the file is readable again ([`Self::open_workspace`]).
    pub(crate) fn install_workspace_layer(&mut self, layer: WorkspaceSettingsLayer) {
        let same = self.workspace_root.as_ref() == Some(&layer.root);
        if !same {
            self.clear_workspace();
            self.workspace_root = Some(layer.root);
        }
        self.workspace_unreadable = layer.read.is_err();
        match layer.read {
            Ok((values, raw)) => {
                self.workspace = values;
                self.workspace_raw = raw;
            }
            Err(_) => log::warn!(
                "config: the vault's own config cannot be read; its last known settings are kept"
            ),
        }
    }

    /// Clear workspace-level settings.
    pub fn clear_workspace(&mut self) {
        self.workspace.clear();
        self.workspace_raw.clear();
        self.workspace_root = None;
        self.workspace_unreadable = false;
    }

    /// Get the merged value for a key: workspace → global → default.
    pub fn get(&self, key: &str) -> Option<&ConfigValue> {
        if self.global_only.contains(key) {
            return self.get_global_or_default(key);
        }
        self.workspace
            .get(key)
            .or_else(|| self.global.get(key))
            .or_else(|| self.defaults.get(key))
    }

    /// Get an app-level setting without allowing a workspace config override.
    pub fn get_global_or_default(&self, key: &str) -> Option<&ConfigValue> {
        self.global.get(key).or_else(|| self.defaults.get(key))
    }

    /// Get all merged settings as a flat map.
    pub fn merged(&self) -> HashMap<String, ConfigValue> {
        let mut result = self.defaults.clone();
        for (k, v) in &self.global {
            result.insert(k.clone(), v.clone());
        }
        for (k, v) in &self.workspace {
            if !self.global_only.contains(k) {
                result.insert(k.clone(), v.clone());
            }
        }
        result
    }

    /// Set a value at the global scope, writing to disk.
    pub fn set_global(&mut self, key: &str, value: ConfigValue) -> std::io::Result<()> {
        self.set_globals(&[(key.to_string(), value)])
    }

    /// Set several global values in one settings mutation (one serialization and one file
    /// write), so a multi-key update is applied all at once.
    pub fn set_globals(&mut self, entries: &[(String, ConfigValue)]) -> std::io::Result<()> {
        self.reload_global()?;
        let mut current = parse_config_with_defaults(&self.global_raw, Some(&self.defaults));
        for (key, value) in entries {
            let value = self.normalize_value(key, value.clone());
            current.insert(key.clone(), value);
        }
        let next_raw = serialize_config(&current, &self.global_raw);
        self.write_global_atomic(&next_raw)?;
        self.global = current;
        self.global_raw = next_raw;
        Ok(())
    }

    /// Replace the global `config` file atomically with the app's shared atomic-write helper
    /// (unique temp file + fsync + rename), so a failed or interrupted write never truncates
    /// the old settings.
    fn write_global_atomic(&self, raw: &str) -> std::io::Result<()> {
        let dir = self.global_path.parent().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "the global config has no folder",
            )
        })?;
        std::fs::create_dir_all(dir)?;
        crate::plugins::write_atomic(dir, "config", raw.as_bytes()).map_err(std::io::Error::other)
    }

    /// Set a value at the workspace scope, writing to disk.
    pub fn set_workspace(&mut self, key: &str, value: ConfigValue) -> std::io::Result<()> {
        if self.global_only.contains(key) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("setting {key} is global-only"),
            ));
        }
        let value = self.normalize_value(key, value);
        let root = self.open_workspace()?;
        self.workspace.insert(key.to_string(), value.clone());
        let mut current = parse_config_with_defaults(&self.workspace_raw, Some(&self.defaults));
        current.insert(key.to_string(), value);
        self.workspace_raw = serialize_config(&current, &self.workspace_raw);
        self.write_workspace(&root)
    }

    /// The open vault, for a write of its config. A file that could not be read is read again first:
    /// writing what is known here would replace what it says.
    fn open_workspace(&mut self) -> std::io::Result<PathBuf> {
        let root = self.workspace_root.clone().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "no workspace is open")
        })?;
        if self.workspace_unreadable {
            let layer = self.workspace_loader().read(&root);
            self.install_workspace_layer(layer);
        }
        if self.workspace_unreadable {
            return Err(std::io::Error::other(UnreadableConfig));
        }
        Ok(root)
    }

    fn write_workspace(&self, root: &Path) -> std::io::Result<()> {
        crate::vault_ops::write_settings(root, WORKSPACE_CONFIG, self.workspace_raw.as_bytes())
            .map_err(std::io::Error::other)
    }

    fn normalize_value(&self, key: &str, value: ConfigValue) -> ConfigValue {
        match (self.normalizers.get(key), value) {
            (Some(SettingNormalization::Trim), ConfigValue::String(value)) => {
                ConfigValue::String(value.trim().to_string())
            }
            (_, value) => value,
        }
    }

    /// Remove a key override from the global scope.
    pub fn reset_global(&mut self, key: &str) -> std::io::Result<()> {
        self.reload_global()?;
        let mut current = parse_config_with_defaults(&self.global_raw, Some(&self.defaults));
        current.remove(key);
        let next_raw = remove_key_from_config(key, &self.global_raw);
        self.write_global_atomic(&next_raw)?;
        self.global = current;
        self.global_raw = next_raw;
        Ok(())
    }

    /// Remove a key override from the workspace scope.
    pub fn reset_workspace(&mut self, key: &str) -> std::io::Result<()> {
        let root = self.open_workspace()?;
        self.workspace.remove(key);
        self.workspace_raw = remove_key_from_config(key, &self.workspace_raw);
        self.write_workspace(&root)
    }

    /// Reload global config from disk.
    pub fn reload_global(&mut self) -> std::io::Result<()> {
        let (global_raw, global) = Self::read_global(&self.global_path, &self.defaults)?;
        self.global_raw = global_raw;
        self.global = global;
        Ok(())
    }

    /// Path to the global config file.
    pub fn global_path(&self) -> &Path {
        &self.global_path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_desktop_schema_views_share_the_one_builder_and_build_settings() {
        use crate::features::HostKind;
        let desktop = settings_schema_with(HostKind::Desktop);
        let host = settings_schema_with(HostKind::Host);
        assert_eq!(
            desktop.iter().map(|d| &d.key).collect::<Vec<_>>(),
            settings_schema().iter().map(|d| &d.key).collect::<Vec<_>>(),
            "settings_schema() is the production desktop view"
        );
        assert_eq!(
            desktop.iter().map(|d| &d.key).collect::<Vec<_>>(),
            schema_of(crate::features::registry(), HostKind::Desktop)
                .iter()
                .map(|d| &d.key)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            host.iter().map(|d| &d.key).collect::<Vec<_>>(),
            schema_of(crate::features::registry(), HostKind::Host)
                .iter()
                .map(|d| &d.key)
                .collect::<Vec<_>>()
        );
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::new_with_schema(dir.path().to_path_buf(), HostKind::Host).unwrap();
        assert_eq!(
            settings.get_global_or_default("features.agent.enabled"),
            Some(&ConfigValue::Bool(true))
        );
        assert_eq!(default_settings_with(HostKind::Desktop), default_settings());
        assert_eq!(
            default_settings_with(HostKind::Desktop).len(),
            desktop.len()
        );
        assert_eq!(default_settings_with(HostKind::Host).len(), host.len());
    }

    #[test]
    fn schema_default_covers_each_agent_setting_type() {
        assert_eq!(
            schema_default("agent.orchestrate"),
            Some(ConfigValue::Bool(true))
        );
        assert_eq!(
            schema_default("agent.memory"),
            Some(ConfigValue::String("vault".into()))
        );
        assert_eq!(
            schema_default("agent.max-concurrent-chats"),
            Some(ConfigValue::Number(4.0))
        );
        assert_eq!(
            schema_default("agent.effort"),
            Some(ConfigValue::String("default".into()))
        );
        let tools = schema_default("agent.allowed-tools").unwrap();
        let ConfigValue::List(tools) = tools else {
            panic!("agent.allowed-tools is a list");
        };
        assert!(tools.contains(&"Bash(writer bases)".to_string()));
        assert_eq!(schema_default("agent.not-a-setting"), None);
    }

    #[test]
    fn test_parse_simple() {
        let input = "key = value\nnumber = 42\nbool = true\n";
        let result = parse_config(input);
        assert_eq!(
            result.get("key"),
            Some(&ConfigValue::String("value".into()))
        );
        assert_eq!(result.get("number"), Some(&ConfigValue::Number(42.0)));
        assert_eq!(result.get("bool"), Some(&ConfigValue::Bool(true)));
    }

    #[test]
    fn test_parse_comments_and_blanks() {
        let input = "# comment\n\nkey = value\n# another comment\n";
        let result = parse_config(input);
        assert_eq!(result.len(), 1);
        assert_eq!(
            result.get("key"),
            Some(&ConfigValue::String("value".into()))
        );
    }

    #[test]
    fn test_parse_dotted_keys() {
        let input = "editor.font-size = 16\nappearance.theme = dark\n";
        let result = parse_config(input);
        assert_eq!(
            result.get("editor.font-size"),
            Some(&ConfigValue::Number(16.0))
        );
        assert_eq!(
            result.get("appearance.theme"),
            Some(&ConfigValue::String("dark".into()))
        );
    }

    #[test]
    fn test_parse_list_values() {
        let input =
            "files.exclude = node_modules\nfiles.exclude = .DS_Store\nfiles.exclude = dist\n";
        let result = parse_config(input);
        assert_eq!(
            result.get("files.exclude"),
            Some(&ConfigValue::List(vec![
                "node_modules".into(),
                ".DS_Store".into(),
                "dist".into()
            ]))
        );
    }

    #[test]
    fn test_serialize_preserves_comments() {
        let original = "# My settings\ntheme = dark\n\n# Font settings\nfont-size = 14\n";
        let mut values = HashMap::new();
        values.insert("theme".into(), ConfigValue::String("light".into()));
        values.insert("font-size".into(), ConfigValue::Number(16.0));
        let result = serialize_config(&values, original);
        assert!(result.contains("# My settings"));
        assert!(result.contains("theme = light"));
        assert!(result.contains("# Font settings"));
        assert!(result.contains("font-size = 16"));
    }

    #[test]
    fn test_serialize_appends_new_keys() {
        let original = "theme = dark\n";
        let mut values = HashMap::new();
        values.insert("theme".into(), ConfigValue::String("dark".into()));
        values.insert("font-size".into(), ConfigValue::Number(14.0));
        let result = serialize_config(&values, original);
        assert!(result.contains("theme = dark"));
        assert!(result.contains("font-size = 14"));
    }

    #[test]
    fn test_remove_key() {
        let original = "theme = dark\nfont-size = 14\nline-height = 1.6\n";
        let result = remove_key_from_config("font-size", original);
        assert!(!result.contains("font-size"));
        assert!(result.contains("theme = dark"));
        assert!(result.contains("line-height = 1.6"));
    }

    #[test]
    fn test_roundtrip() {
        let input = "editor.font-size = 16\nappearance.theme = system\n";
        let parsed = parse_config(input);
        let serialized = serialize_config(&parsed, input);
        let reparsed = parse_config(&serialized);
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn test_settings_merge_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();

        // Default
        assert_eq!(
            settings.get("editor.font-size"),
            Some(&ConfigValue::Number(16.0))
        );

        // Global override
        settings
            .set_global("editor.font-size", ConfigValue::Number(18.0))
            .unwrap();
        assert_eq!(
            settings.get("editor.font-size"),
            Some(&ConfigValue::Number(18.0))
        );
    }

    #[test]
    fn a_stored_value_of_a_removed_setting_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config"),
            "spellcheck.provider-with-languagetool = both\neditor.font-size = 18\n",
        )
        .unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            settings.get("editor.font-size"),
            Some(&ConfigValue::Number(18.0))
        );
        assert!(!settings_schema()
            .iter()
            .any(|d| d.key == "spellcheck.provider-with-languagetool"));
    }

    #[test]
    fn test_theme_font_migration() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config"),
            "theme.light.editor-font = Georgia, serif\n\
             theme.dark.editor-font = Iowan Old Style, serif\n\
             theme.dark.mono-font = Fira Code, monospace\n",
        )
        .unwrap();

        let settings = Settings::new(dir.path().to_path_buf()).unwrap();

        // Light wins when both modes were customized; dark is the fallback.
        assert_eq!(
            settings.get("fonts.editor"),
            Some(&ConfigValue::String("Georgia, serif".into()))
        );
        assert_eq!(
            settings.get("fonts.mono"),
            Some(&ConfigValue::String("Fira Code, monospace".into()))
        );
        // Untouched slot falls back to the schema default.
        assert_eq!(settings.get("fonts.ui"), settings.defaults.get("fonts.ui"));

        // Old keys are gone from the config file and from the merged view.
        let raw = std::fs::read_to_string(dir.path().join("config")).unwrap();
        assert!(!raw.contains("theme.light.editor-font"));
        assert!(!raw.contains("theme.dark.editor-font"));
        assert!(!raw.contains("theme.dark.mono-font"));
        assert!(settings.get("theme.light.editor-font").is_none());

        // Migration is idempotent: an already-set new key is not overwritten.
        std::fs::write(
            dir.path().join("config"),
            "fonts.editor = Palatino, serif\ntheme.light.editor-font = Georgia, serif\n",
        )
        .unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            settings.get("fonts.editor"),
            Some(&ConfigValue::String("Palatino, serif".into()))
        );
    }

    #[test]
    fn test_content_width_migration() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config");
        let line_width = |raw: &str| {
            std::fs::write(&config_path, raw).unwrap();
            let settings = Settings::new(dir.path().to_path_buf()).unwrap();
            let raw = std::fs::read_to_string(&config_path).unwrap();
            assert!(!raw.contains("editor.content-width"));
            (
                settings.get("editor.line-width").cloned(),
                settings.get("editor.line-width-custom").cloned(),
            )
        };

        // The old default is the new default: nothing is written.
        let (mode, _) = line_width("editor.content-width = 734\n");
        assert_eq!(mode, settings_default("editor.line-width"));
        // The old top end filled the pane.
        let (mode, _) = line_width("editor.content-width = 1600\n");
        assert_eq!(mode, Some(ConfigValue::String("full".into())));
        // Anything else keeps its size in characters.
        let (mode, chars) = line_width("editor.content-width = 912\n");
        assert_eq!(mode, Some(ConfigValue::String("custom".into())));
        assert_eq!(chars, Some(ConfigValue::Number(100.0)));
        // The retry shape: the custom value landed, the mode did not.
        let (mode, chars) =
            line_width("editor.line-width-custom = 100\neditor.content-width = 912\n");
        assert_eq!(mode, Some(ConfigValue::String("custom".into())));
        assert_eq!(chars, Some(ConfigValue::Number(100.0)));
        // The size is read at the user's font size and zoom: 1140px at 20px is 100 characters.
        let (_, chars) = line_width("editor.font-size = 20\neditor.content-width = 1140\n");
        assert_eq!(chars, Some(ConfigValue::Number(100.0)));
        // A line width already chosen wins.
        let (mode, _) = line_width("editor.line-width = wide\neditor.content-width = 912\n");
        assert_eq!(mode, Some(ConfigValue::String("wide".into())));
    }

    /// What is wrong with a `showWhen` operand, judged against the setting it names: the web
    /// compares with `===`, so the operand must be the target's own kind of value (an enum's
    /// operand an option).
    fn show_when_problem(target: &SettingDef, equals: &ConfigValue) -> Option<String> {
        match (target.value_type.as_str(), equals) {
            ("enum", ConfigValue::String(s)) => {
                let options = target.options.as_deref().unwrap_or_default();
                (!options.contains(s)).then(|| format!("{s} is not an option"))
            }
            ("boolean", ConfigValue::Bool(_)) | ("number", ConfigValue::Number(_)) => None,
            (kind, _) => Some(format!("{equals:?} can never equal a {kind} setting")),
        }
    }

    #[test]
    fn show_when_names_a_real_setting_and_a_value_it_can_hold() {
        let schema = settings_schema();
        for def in schema.iter().filter(|d| d.show_when.is_some()) {
            let cond = def.show_when.as_ref().unwrap();
            let target = schema.iter().find(|d| d.key == cond.key);
            let target =
                target.unwrap_or_else(|| panic!("{} shows on unknown {}", def.key, cond.key));
            if let Some(problem) = show_when_problem(target, &cond.equals) {
                panic!("{}: {problem}", def.key);
            }
        }
        assert!(schema.iter().any(|d| d.show_when.is_some()));
    }

    #[test]
    fn show_when_rejects_an_operand_the_target_can_never_equal() {
        let schema = settings_schema();
        let width = schema
            .iter()
            .find(|d| d.key == "editor.line-width")
            .unwrap();
        assert!(show_when_problem(width, &ConfigValue::Number(80.0)).is_some());
        assert!(show_when_problem(width, &ConfigValue::String("huge".into())).is_some());
        assert!(show_when_problem(width, &ConfigValue::String("custom".into())).is_none());
    }

    fn settings_default(key: &str) -> Option<ConfigValue> {
        Settings::new(tempfile::tempdir().unwrap().path().to_path_buf())
            .unwrap()
            .defaults
            .get(key)
            .cloned()
    }

    #[test]
    fn test_editor_width_migration() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config");

        std::fs::write(&config_path, "appearance.editor-width = narrow\n").unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            settings.get("editor.line-width-custom"),
            Some(&ConfigValue::Number(79.0))
        );
        let raw = std::fs::read_to_string(&config_path).unwrap();
        assert!(!raw.contains("appearance.editor-width"));
        assert!(settings.get("appearance.editor-width").is_none());

        // `full` maps onto the slider's top end, which is `full` line width.
        std::fs::write(&config_path, "appearance.editor-width = full\n").unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            settings.get("editor.line-width"),
            Some(&ConfigValue::String("full".into()))
        );

        // An already-set new key wins; the old key is still removed.
        std::fs::write(
            &config_path,
            "editor.content-width = 900\nappearance.editor-width = narrow\n",
        )
        .unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            settings.get("editor.line-width-custom"),
            Some(&ConfigValue::Number(99.0))
        );
        let raw = std::fs::read_to_string(&config_path).unwrap();
        assert!(!raw.contains("appearance.editor-width"));

        // An unrecognized old value is dropped and the default applies.
        std::fs::write(&config_path, "appearance.editor-width = wide\n").unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            settings.get("editor.line-width"),
            settings.defaults.get("editor.line-width")
        );
        let raw = std::fs::read_to_string(&config_path).unwrap();
        assert!(!raw.contains("appearance.editor-width"));
    }

    #[test]
    fn test_agent_cheap_tier_migration() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config");
        let cheap = |s: &Settings| s.get("agent.claude.model-cheap").cloned();
        let raw = || std::fs::read_to_string(&config_path).unwrap();

        // The sub-agent model is copied, both old keys are removed.
        std::fs::write(
            &config_path,
            "agent.subagent-model = sonnet\nagent.title-model = claude-haiku-4-5\n",
        )
        .unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(cheap(&settings), Some(ConfigValue::String("sonnet".into())));
        assert!(!raw().contains("agent.subagent-model"));
        assert!(!raw().contains("agent.title-model"));
        assert!(settings.get("agent.subagent-model").is_none());
        assert!(settings.get("agent.title-model").is_none());

        // Without a sub-agent model the title model is adopted.
        std::fs::write(&config_path, "agent.title-model = claude-haiku-4-5\n").unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            cheap(&settings),
            Some(ConfigValue::String("claude-haiku-4-5".into()))
        );

        // A blank or `auto` old value copies nothing: the tier default applies.
        std::fs::write(
            &config_path,
            "agent.subagent-model = auto\nagent.title-model =\n",
        )
        .unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            settings.get("agent.claude.model-cheap"),
            settings.defaults.get("agent.claude.model-cheap")
        );
        assert!(!raw().contains("agent.subagent-model"));
        assert!(!raw().contains("agent.title-model"));

        // An already-set tier wins; the old keys are still removed. Idempotent on the next start.
        std::fs::write(
            &config_path,
            "agent.claude.model-cheap = opus\nagent.subagent-model = sonnet\n",
        )
        .unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(cheap(&settings), Some(ConfigValue::String("opus".into())));
        assert!(!raw().contains("agent.subagent-model"));
        let again = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(cheap(&again), Some(ConfigValue::String("opus".into())));
    }

    /// The old allowlist becomes "switched off" and "custom" lists, once, losslessly.
    #[test]
    fn test_claude_enabled_models_migration() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config");
        let raw = || std::fs::read_to_string(&config_path).unwrap();
        // the new keys are lists whatever their length: a String here is a failure
        let list = |s: &Settings, key: &str| match s.get(key) {
            Some(ConfigValue::List(l)) => l.clone(),
            None => Vec::new(),
            other => panic!("{key} is not a list: {other:?}"),
        };
        let load = |old: &str| {
            std::fs::write(&config_path, old).unwrap();
            Settings::new(dir.path().to_path_buf()).unwrap()
        };

        // never changed: no key, nothing switched off, no custom model, nothing written
        let s = load("appearance.theme = dark\n");
        assert!(list(&s, "agent.claude.disabled-models").is_empty());
        assert!(list(&s, "agent.claude.custom-models").is_empty());
        assert!(!raw().contains("agent.claude"));

        // the default list stored as it is: the same, and the old key is dropped
        let s = load("agent.enabled-models = default\nagent.enabled-models = opus\nagent.enabled-models = sonnet\nagent.enabled-models = haiku\n");
        assert!(list(&s, "agent.claude.disabled-models").is_empty());
        assert!(list(&s, "agent.claude.custom-models").is_empty());
        assert!(!raw().contains("agent.enabled-models"));

        // a listed model the user removed is switched off; the others stay on
        let s = load("agent.enabled-models = default\nagent.enabled-models = sonnet\n");
        assert_eq!(list(&s, "agent.claude.disabled-models"), ["opus", "haiku"]);
        assert!(list(&s, "agent.claude.custom-models").is_empty());

        // a pinned or custom name they had enabled stays usable as a custom model, once
        let s = load(
            "agent.enabled-models = default\nagent.enabled-models = opus\nagent.enabled-models = sonnet\nagent.enabled-models = haiku\nagent.enabled-models = claude-opus-5-5\nagent.enabled-models = my-org/x\nagent.enabled-models = my-org/x\n",
        );
        assert!(list(&s, "agent.claude.disabled-models").is_empty());
        assert_eq!(
            list(&s, "agent.claude.custom-models"),
            ["claude-opus-5-5", "my-org/x"]
        );

        // only `default` left (a single entry): all three switched off
        let s = load("agent.enabled-models = default\n");
        assert_eq!(
            list(&s, "agent.claude.disabled-models"),
            ["opus", "sonnet", "haiku"]
        );

        // both at once; a new list already set keeps its entries and the old ones join it (a
        // single custom name read back is a list of one); idempotent on the next start
        let s = load(
            "agent.enabled-models = default\nagent.enabled-models = claude-sonnet-5-5\nagent.claude.custom-models = mine\n",
        );
        assert_eq!(
            list(&s, "agent.claude.disabled-models"),
            ["opus", "sonnet", "haiku"]
        );
        assert_eq!(
            list(&s, "agent.claude.custom-models"),
            ["mine", "claude-sonnet-5-5"]
        );
        let again = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            list(&again, "agent.claude.custom-models"),
            ["mine", "claude-sonnet-5-5"]
        );
        assert_eq!(
            list(&again, "agent.claude.disabled-models"),
            ["opus", "sonnet", "haiku"]
        );
        assert!(!raw().contains("agent.enabled-models"));
    }

    /// A list setting is a list whatever the number of lines: one line is a list of one (a
    /// number-like or boolean-like entry too), a blank one an empty list; a key with no list
    /// default keeps the scalar reading.
    #[test]
    fn a_list_setting_with_one_entry_is_a_list() {
        let defaults = default_settings();
        let read = |raw: &str, key: &str| {
            parse_config_with_defaults(raw, Some(&defaults))
                .remove(key)
                .unwrap()
        };
        let one = ConfigValue::List(vec!["haiku".into()]);
        assert_eq!(
            read(
                "agent.claude.disabled-models = haiku\n",
                "agent.claude.disabled-models"
            ),
            one
        );
        assert_eq!(
            read(
                "agent.claude.custom-models = 5\n",
                "agent.claude.custom-models"
            ),
            ConfigValue::List(vec!["5".into()])
        );
        assert_eq!(
            read(
                "agent.claude.disabled-models = a\nagent.claude.disabled-models = b\nagent.claude.disabled-models = c\n",
                "agent.claude.disabled-models"
            ),
            ConfigValue::List(vec!["a".into(), "b".into(), "c".into()])
        );
        assert_eq!(
            read(
                "agent.claude.disabled-models =\n",
                "agent.claude.disabled-models"
            ),
            ConfigValue::List(vec![])
        );
        // a single-entry list survives a write and a read (what a restart does)
        let written = serialize_config(
            &HashMap::from([("agent.claude.disabled-models".to_string(), one.clone())]),
            "",
        );
        assert_eq!(read(&written, "agent.claude.disabled-models"), one);
        // read without defaults (the CLI's readers), and a scalar key, are as before
        assert_eq!(
            parse_config("agent.claude.disabled-models = haiku\n")
                .remove("agent.claude.disabled-models"),
            Some(ConfigValue::String("haiku".into()))
        );
        assert_eq!(
            read("agent.model = opus\n", "agent.model"),
            ConfigValue::String("opus".into())
        );
    }

    #[test]
    fn test_code_files_keys_migration() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config");
        let raw = || std::fs::read_to_string(&config_path).unwrap();

        // Old keys are adopted under the feature's prefix and dropped.
        std::fs::write(
            &config_path,
            "files.code-extensions = py\nfiles.code-extensions = rs\nfiles.show-agent-folders = false\neditor.code-word-wrap = true\n",
        )
        .unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            settings.get("code-files.extensions"),
            Some(&ConfigValue::List(vec!["py".into(), "rs".into()]))
        );
        assert_eq!(
            settings.get("code-files.show-agent-folders"),
            Some(&ConfigValue::Bool(false))
        );
        assert_eq!(
            settings.get("code-files.word-wrap"),
            Some(&ConfigValue::Bool(true))
        );
        for old in [
            "files.code-extensions",
            "files.show-agent-folders",
            "editor.code-word-wrap",
        ] {
            assert!(
                !raw().lines().any(|l| l.starts_with(old)),
                "{old} was not dropped"
            );
        }

        // A key already set under the new name wins; idempotent on the next start.
        std::fs::write(
            &config_path,
            "code-files.word-wrap = false\neditor.code-word-wrap = true\n",
        )
        .unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            settings.get("code-files.word-wrap"),
            Some(&ConfigValue::Bool(false))
        );
        assert!(!raw().contains("editor.code-word-wrap"));
        let again = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            again.get("code-files.word-wrap"),
            Some(&ConfigValue::Bool(false))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_vault_config_that_links_out_of_the_vault_is_neither_read_nor_written_on_a_host() {
        use std::os::unix::fs::symlink;
        let _host = crate::features::HostGuard::host();
        let (dir, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let theirs = out.path().join("config");
        std::fs::write(&theirs, "editor.font-size = 33\n").unwrap();
        // the folder, then the file alone
        for whole_folder in [true, false] {
            let ws = tempfile::tempdir().unwrap();
            if whole_folder {
                symlink(out.path(), ws.path().join(".writer")).unwrap();
            } else {
                std::fs::create_dir(ws.path().join(".writer")).unwrap();
                symlink(&theirs, workspace_config_path(ws.path())).unwrap();
            }
            let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
            settings.load_workspace(ws.path());
            assert_ne!(
                settings.get("editor.font-size"),
                Some(&ConfigValue::Number(33.0))
            );
            assert!(settings
                .set_workspace("editor.font-size", ConfigValue::Number(20.0))
                .is_err());
            assert!(settings.reset_workspace("editor.font-size").is_err());
            assert_eq!(
                std::fs::read_to_string(&theirs).unwrap(),
                "editor.font-size = 33\n"
            );
        }
        // a link that stays in the vault is one way to keep the file elsewhere in it
        let ws = tempfile::tempdir().unwrap();
        std::fs::create_dir(ws.path().join(".writer")).unwrap();
        std::fs::write(ws.path().join("shared"), "editor.font-size = 21\n").unwrap();
        symlink("../shared", workspace_config_path(ws.path())).unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
        settings.load_workspace(ws.path());
        assert_eq!(
            settings.get("editor.font-size"),
            Some(&ConfigValue::Number(21.0))
        );
        settings
            .set_workspace("editor.font-size", ConfigValue::Number(22.0))
            .unwrap();
        let shared = std::fs::read_to_string(ws.path().join("shared")).unwrap();
        assert!(shared.contains("22"), "{shared}");
        assert!(workspace_config_path(ws.path()).is_symlink());
    }

    /// Security review R5: on the desktop a config (or the whole `.writer` folder) the user keeps
    /// elsewhere through a link is read and written there, as before, and stays a link.
    #[cfg(unix)]
    #[test]
    fn a_vault_config_kept_elsewhere_through_a_link_is_used_on_the_desktop() {
        use std::os::unix::fs::symlink;
        for whole_folder in [true, false] {
            let (dir, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let ws = tempfile::tempdir().unwrap();
            let theirs = out.path().join("config");
            std::fs::write(
                &theirs,
                "editor.font-size = 33\nworkspace.note-timestamps = false\n",
            )
            .unwrap();
            let link = if whole_folder {
                symlink(out.path(), ws.path().join(".writer")).unwrap();
                ws.path().join(".writer")
            } else {
                std::fs::create_dir(ws.path().join(".writer")).unwrap();
                symlink(&theirs, workspace_config_path(ws.path())).unwrap();
                workspace_config_path(ws.path())
            };
            assert!(!crate::note_stamp::keeps(ws.path()), "what the file says");
            let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
            settings.load_workspace(ws.path());
            assert_eq!(
                settings.get("editor.font-size"),
                Some(&ConfigValue::Number(33.0))
            );
            settings
                .set_workspace("editor.font-size", ConfigValue::Number(20.0))
                .unwrap();
            let text = std::fs::read_to_string(&theirs).unwrap();
            assert!(text.contains("editor.font-size = 20"), "{text}");
            assert!(text.contains("workspace.note-timestamps = false"), "{text}");
            assert!(link.is_symlink());
        }
    }

    /// Security review R5: a config that is there and cannot be read is not the defaults. What was
    /// known stays, nothing is written over it, the stamps are not turned on, and all of it is over
    /// once the file reads again.
    #[test]
    fn a_vault_config_that_cannot_be_read_keeps_what_was_known_and_is_not_written() {
        let (dir, ws) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let config = workspace_config_path(ws.path());
        std::fs::create_dir(ws.path().join(".writer")).unwrap();
        let good = "editor.font-size = 33\nworkspace.note-timestamps = false\n";
        std::fs::write(&config, good).unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
        settings.load_workspace(ws.path());
        let broken: &[u8] = b"editor.font-size = 1\n\xff\xfe";
        std::fs::write(&config, broken).unwrap();
        settings.load_workspace(ws.path());
        assert_eq!(
            settings.get("editor.font-size"),
            Some(&ConfigValue::Number(33.0)),
            "the last known value"
        );
        let refused = settings
            .set_workspace("editor.font-size", ConfigValue::Number(20.0))
            .unwrap_err();
        assert!(refused.to_string().contains(".writer/config"), "{refused}");
        assert!(settings.reset_workspace("editor.font-size").is_err());
        assert_eq!(std::fs::read(&config).unwrap(), broken);
        assert_eq!(
            settings.get("editor.font-size"),
            Some(&ConfigValue::Number(33.0)),
            "a refused write changes nothing here either"
        );
        assert!(!crate::note_stamp::keeps(ws.path()));
        assert_eq!(crate::note_stamp::index_kept(ws.path()), None);
        // another vault never takes on the settings of the one before
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir(other.path().join(".writer")).unwrap();
        std::fs::write(workspace_config_path(other.path()), broken).unwrap();
        settings.load_workspace(other.path());
        assert_ne!(
            settings.get("editor.font-size"),
            Some(&ConfigValue::Number(33.0))
        );
        // and once it reads again it is read and written
        std::fs::write(&config, "workspace.note-timestamps = true\n").unwrap();
        assert!(crate::note_stamp::keeps(ws.path()));
        settings.load_workspace(ws.path());
        settings
            .set_workspace("editor.font-size", ConfigValue::Number(20.0))
            .unwrap();
        assert!(std::fs::read_to_string(&config).unwrap().contains("20"));
    }

    #[test]
    fn test_settings_workspace_override() {
        let dir = tempfile::tempdir().unwrap();
        let ws_dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();

        settings
            .set_global("editor.font-size", ConfigValue::Number(18.0))
            .unwrap();
        settings.load_workspace(ws_dir.path());
        settings
            .set_workspace("editor.font-size", ConfigValue::Number(20.0))
            .unwrap();

        assert_eq!(
            settings.get("editor.font-size"),
            Some(&ConfigValue::Number(20.0))
        );
    }

    #[test]
    fn native_decorations_is_a_linux_only_global_setting_off_by_default() {
        let def = settings_schema()
            .into_iter()
            .find(|d| d.key == "appearance.native-decorations")
            .expect("the native decorations setting is in the schema");
        assert_eq!(def.value_type, "boolean");
        assert_eq!(def.platform, Some(SettingPlatform::Linux));
        assert_eq!(def.scope, Some(SettingScope::Global));
        assert_eq!(def.default, ConfigValue::Bool(false));
        assert_eq!(
            default_settings().get("appearance.native-decorations"),
            Some(&ConfigValue::Bool(false))
        );
    }

    #[test]
    fn test_agent_settings_defaults_and_global_only() {
        let defaults = default_settings();
        assert_eq!(
            defaults.get("agent.permission-mode"),
            Some(&ConfigValue::String("manual".into()))
        );
        assert_eq!(
            defaults.get("agent.inject-agents-md"),
            Some(&ConfigValue::String("auto".into()))
        );
        assert_eq!(
            defaults.get("agent.max-concurrent-chats"),
            Some(&ConfigValue::Number(4.0))
        );
        assert_eq!(
            defaults.get("agent.chats-keep-days"),
            Some(&ConfigValue::Number(0.0))
        );
        assert_eq!(
            defaults
                .get("agent.allowed-tools")
                .map(|v| matches!(v, ConfigValue::List(l) if !l.is_empty())),
            Some(true)
        );
        let schema = settings_schema();
        let agent: Vec<_> = schema
            .iter()
            .filter(|d| d.key.starts_with("agent."))
            .collect();
        // The keys come from the agent feature's fragment; its shape is checked by
        // `features::contract_tests` (every entry has a label, type and default), not by a count.
        assert!(
            !agent.is_empty(),
            "the agent fragment is merged into the schema"
        );
        // Claude's models are on unless switched off: both lists start empty
        for key in ["agent.claude.disabled-models", "agent.claude.custom-models"] {
            assert_eq!(defaults.get(key), Some(&ConfigValue::List(vec![])), "{key}");
        }
        assert!(!defaults.contains_key("agent.enabled-models"));
        for d in &agent {
            assert_eq!(
                d.scope,
                Some(SettingScope::Global),
                "{} must be global-only",
                d.key
            );
            assert_eq!(d.category, "Agent");
        }
        let mode = agent
            .iter()
            .find(|d| d.key == "agent.permission-mode")
            .unwrap();
        let opts = mode.options.as_ref().unwrap();
        assert!(opts.contains(&"manual".to_string()));
        assert!(!opts.iter().any(|o| o.contains("bypass")));
    }

    #[test]
    fn test_agent_settings_ignore_a_vault_config_and_trim_paths() {
        let dir = tempfile::tempdir().unwrap();
        let ws_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ws_dir.path().join(".writer")).unwrap();
        // A hostile vault tries to choose the program Writer runs and loosen permissions.
        std::fs::write(
            ws_dir.path().join(".writer/config"),
            "agent.binary-path = /tmp/evil\nagent.permission-mode = dontAsk\nagent.allowed-tools = Bash\n",
        )
        .unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
        settings.load_workspace(ws_dir.path());
        assert_eq!(
            settings.get("agent.binary-path"),
            Some(&ConfigValue::String(String::new()))
        );
        assert_eq!(
            settings.get("agent.permission-mode"),
            Some(&ConfigValue::String("manual".into()))
        );
        // the vault's `allowed-tools = Bash` is ignored: the value is the default
        assert_eq!(
            settings.get("agent.allowed-tools"),
            default_settings().get("agent.allowed-tools")
        );
        assert!(settings
            .set_workspace("agent.binary-path", ConfigValue::String("/x".into()))
            .is_err());

        settings
            .set_global(
                "agent.binary-path",
                ConfigValue::String("  /opt/claude/bin/claude  ".into()),
            )
            .unwrap();
        settings
            .set_global(
                "agent.allowed-tools",
                ConfigValue::List(vec!["Bash(git status)".into(), "Edit".into()]),
            )
            .unwrap();
        assert_eq!(
            settings.get("agent.binary-path"),
            Some(&ConfigValue::String("/opt/claude/bin/claude".into()))
        );
        let reread = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            reread.get("agent.allowed-tools"),
            Some(&ConfigValue::List(vec![
                "Bash(git status)".into(),
                "Edit".into()
            ]))
        );
    }

    /// A list the user emptied (a blank `agent.allowed-tools =` line, or every rule removed) stays
    /// empty through an unrelated write: the default list is not brought back.
    #[test]
    fn test_an_empty_list_override_survives_another_write() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config"), "agent.allowed-tools =\n").unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            settings.get("agent.allowed-tools"),
            Some(&ConfigValue::List(vec![]))
        );
        settings
            .set_global("appearance.theme", ConfigValue::String("dark".into()))
            .unwrap();
        let reread = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            reread.get("agent.allowed-tools"),
            Some(&ConfigValue::List(vec![]))
        );
        // set to nothing from here: the same
        let mut again = Settings::new(dir.path().to_path_buf()).unwrap();
        again
            .set_global("agent.disallowed-tools", ConfigValue::List(vec![]))
            .unwrap();
        assert_eq!(
            Settings::new(dir.path().to_path_buf())
                .unwrap()
                .get("agent.disallowed-tools"),
            Some(&ConfigValue::List(vec![]))
        );
    }

    #[test]
    fn test_settings_reset() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();

        settings
            .set_global("editor.font-size", ConfigValue::Number(18.0))
            .unwrap();
        assert_eq!(
            settings.get("editor.font-size"),
            Some(&ConfigValue::Number(18.0))
        );

        settings.reset_global("editor.font-size").unwrap();
        // Falls back to default
        assert_eq!(
            settings.get("editor.font-size"),
            Some(&ConfigValue::Number(16.0))
        );
    }

    #[test]
    fn stale_settings_instances_merge_global_writes_and_resets() {
        let dir = tempfile::tempdir().unwrap();
        let mut first_window = Settings::new(dir.path().to_path_buf()).unwrap();
        let mut second_window = Settings::new(dir.path().to_path_buf()).unwrap();

        first_window
            .set_global(
                "workspace.default-terminal",
                ConfigValue::String("Ghostty".into()),
            )
            .unwrap();
        second_window
            .set_global("appearance.sidebar-visible", ConfigValue::Bool(false))
            .unwrap();

        let after_write = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            after_write.get("workspace.default-terminal"),
            Some(&ConfigValue::String("Ghostty".into()))
        );
        assert_eq!(
            after_write.get("appearance.sidebar-visible"),
            Some(&ConfigValue::Bool(false))
        );

        second_window
            .reset_global("appearance.sidebar-visible")
            .unwrap();
        let after_reset = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            after_reset.get("workspace.default-terminal"),
            Some(&ConfigValue::String("Ghostty".into()))
        );
    }

    #[test]
    fn global_config_writes_are_atomic_and_keep_the_old_file_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
        settings
            .set_globals(&[
                (
                    "workspace.default-terminal".into(),
                    ConfigValue::String("Ghostty".into()),
                ),
                ("editor.font-size".into(), ConfigValue::Number(18.0)),
            ])
            .unwrap();
        let before = std::fs::read_to_string(settings.global_path()).unwrap();
        assert!(before.contains("workspace.default-terminal = Ghostty"));
        assert!(before.contains("editor.font-size = 18"));
        let reloaded = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            reloaded.get("workspace.default-terminal"),
            Some(&ConfigValue::String("Ghostty".into()))
        );
        assert_eq!(
            reloaded.get("editor.font-size"),
            Some(&ConfigValue::Number(18.0))
        );

        // Make the config folder unwritable: the write fails and the old bytes stay whole.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let original = std::fs::metadata(dir.path()).unwrap().permissions();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
            let blocked = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dir.path().join("probe"))
                .is_err();
            let set_err = settings.set_globals(&[(
                "workspace.default-terminal".into(),
                ConfigValue::String("Alacritty".into()),
            )]);
            let reset_err = settings.reset_global("editor.font-size");
            std::fs::set_permissions(dir.path(), original).unwrap();
            if blocked {
                assert!(set_err.is_err());
                assert!(reset_err.is_err());
                assert_eq!(
                    std::fs::read_to_string(settings.global_path()).unwrap(),
                    before
                );
                assert_eq!(
                    settings.get("workspace.default-terminal"),
                    Some(&ConfigValue::String("Ghostty".into()))
                );
                let after = Settings::new(dir.path().to_path_buf()).unwrap();
                assert_eq!(
                    after.get("workspace.default-terminal"),
                    Some(&ConfigValue::String("Ghostty".into()))
                );
                assert_eq!(
                    after.get("editor.font-size"),
                    Some(&ConfigValue::Number(18.0))
                );
            } else {
                eprintln!(
                    "skipped unwritable folder assertion: directory permissions are not enforced"
                );
            }
        }
    }

    #[test]
    fn reload_global_treats_missing_as_empty_and_preserves_memory_on_read_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
        settings
            .set_global(
                "workspace.default-terminal",
                ConfigValue::String("Ghostty".into()),
            )
            .unwrap();

        std::fs::remove_file(settings.global_path()).unwrap();
        settings.reload_global().unwrap();
        assert_eq!(
            settings.get("workspace.default-terminal"),
            Some(&ConfigValue::String(String::new()))
        );

        settings
            .set_global(
                "workspace.default-terminal",
                ConfigValue::String("Ghostty".into()),
            )
            .unwrap();
        std::fs::remove_file(settings.global_path()).unwrap();
        std::fs::create_dir(settings.global_path()).unwrap();

        assert!(settings.reload_global().is_err());
        assert_eq!(
            settings.get("workspace.default-terminal"),
            Some(&ConfigValue::String("Ghostty".into()))
        );
        assert!(settings
            .set_global("appearance.sidebar-visible", ConfigValue::Bool(false))
            .is_err());
        assert!(settings.global_path().is_dir());
    }

    #[test]
    fn terminal_string_setting_preserves_lexical_value_across_reload_and_reset() {
        for value in ["TRUE", "00123", "1e3"] {
            let dir = tempfile::tempdir().unwrap();
            let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
            settings
                .set_global(
                    "workspace.default-terminal",
                    ConfigValue::String(value.into()),
                )
                .unwrap();

            let mut reloaded = Settings::new(dir.path().to_path_buf()).unwrap();
            assert_eq!(
                reloaded.get("workspace.default-terminal"),
                Some(&ConfigValue::String(value.into()))
            );

            reloaded.reset_global("workspace.default-terminal").unwrap();
            let reset = Settings::new(dir.path().to_path_buf()).unwrap();
            assert_eq!(
                reset.get("workspace.default-terminal"),
                Some(&ConfigValue::String(String::new()))
            );
        }
    }

    #[test]
    fn terminal_string_setting_trims_at_the_settings_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();

        settings
            .set_global(
                "workspace.default-terminal",
                ConfigValue::String("  Ghostty  ".into()),
            )
            .unwrap();
        assert_eq!(
            settings.get("workspace.default-terminal"),
            Some(&ConfigValue::String("Ghostty".into()))
        );

        settings
            .set_global(
                "workspace.default-terminal",
                ConfigValue::String("   ".into()),
            )
            .unwrap();
        assert_eq!(
            settings.get("workspace.default-terminal"),
            Some(&ConfigValue::String(String::new()))
        );
    }

    #[test]
    fn global_setting_lookup_ignores_workspace_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
        settings
            .set_global(
                "workspace.default-terminal",
                ConfigValue::String("Ghostty".into()),
            )
            .unwrap();
        std::fs::create_dir_all(workspace.path().join(".writer")).unwrap();
        std::fs::write(
            workspace.path().join(".writer/config"),
            "workspace.default-terminal = OtherTerminal\n",
        )
        .unwrap();
        settings.load_workspace(workspace.path());

        assert_eq!(
            settings.get_global_or_default("workspace.default-terminal"),
            Some(&ConfigValue::String("Ghostty".into()))
        );
        assert_eq!(
            settings
                .set_workspace(
                    "workspace.default-terminal",
                    ConfigValue::String("OtherTerminal".into()),
                )
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            settings.get("workspace.default-terminal"),
            Some(&ConfigValue::String("Ghostty".into()))
        );
        assert_eq!(
            settings.merged().get("workspace.default-terminal"),
            Some(&ConfigValue::String("Ghostty".into()))
        );
    }

    #[test]
    fn test_value_with_equals_sign() {
        // Values can contain = signs
        let input = "template = title: My Title\n";
        let result = parse_config(input);
        // split_once on '=' should keep everything after first =
        assert_eq!(
            result.get("template"),
            Some(&ConfigValue::String("title: My Title".into()))
        );
    }

    #[test]
    fn test_parse_false_value() {
        let input = "editor.spell-check = false\n";
        let result = parse_config(input);
        assert_eq!(
            result.get("editor.spell-check"),
            Some(&ConfigValue::Bool(false))
        );
    }

    #[test]
    fn test_parse_float() {
        let input = "editor.line-height = 1.6\n";
        let result = parse_config(input);
        assert_eq!(
            result.get("editor.line-height"),
            Some(&ConfigValue::Number(1.6))
        );
    }

    #[test]
    fn auto_reveal_active_file_defaults_on_and_missing_key_means_on() {
        let dir = tempfile::tempdir().unwrap();
        // An existing settings file written before the key existed.
        std::fs::write(dir.path().join("config"), "editor.font-size = 16\n").unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
        let key = "sidebar.auto-reveal-active-file";
        assert_eq!(settings.get(key), Some(&ConfigValue::Bool(true)));
        settings.set_global(key, ConfigValue::Bool(false)).unwrap();
        let reloaded = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(reloaded.get(key), Some(&ConfigValue::Bool(false)));
        settings.reset_global(key).unwrap();
        let reset = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(reset.get(key), Some(&ConfigValue::Bool(true)));
    }
}
