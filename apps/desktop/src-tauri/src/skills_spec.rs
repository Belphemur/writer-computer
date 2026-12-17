//! The one validator of an agent skill (ADR 2026-12-02 "Manage vault and project skills in a
//! Skills feature under Agent", spec `SPECs/agent-skills-spec.md`): the Agent Skills
//! specification (<https://agentskills.io/specification>) as typed findings. The New skill form,
//! the agent's `skill_create` / `skill_update` tools, the Settings list and the loader that
//! decides what a chat is handed all call [`check`]; nothing else in the app, Rust or TypeScript,
//! knows these rules (the web asks a command and shows the findings it gets).
//!
//! Tauri-free. An **error** means the skill is not loaded; a **hint** means it still loads. The
//! rules are pinned by `shared/skills-spec-vectors.json`, read by this file's tests.

use crate::skills_run::{NETWORK_KEY, ONLINE};
use serde::Serialize;
use std::collections::BTreeMap;
use yaml_rust2::{yaml::Hash, Yaml, YamlLoader};

pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_DESCRIPTION_CHARS: usize = 1024;
pub const MAX_COMPATIBILITY_CHARS: usize = 500;
/// A `SKILL.md` larger than this is an error and is not read whole (the cap `agent/skills.rs` always had).
pub const MAX_SKILL_FILE_BYTES: usize = 64 * 1024;

/// The metadata key that lists the secrets a skill's script needs, by name, separated by spaces.
pub const SECRETS_KEY: &str = "writer-secrets";
/// The metadata key that lists the folders of the user's home a skill's script is granted (ADR
/// 2026-12-04), one per line: `~/.aws` or `~/.aws/sso/cache rw`. The grammar and the rules are
/// `pysandbox::grants`, the one validator.
pub const FILES_KEY: &str = "writer-files";
/// The metadata key that says how long each run of a skill's scripts may take, in whole seconds
/// (`"600"`): the one parser and bounds are `pysandbox::parse_timeout`'s (1 to
/// `pysandbox::MAX_TIMEOUT_SECS`); absent is `pysandbox::DEFAULT_TIMEOUT_SECS`. A reviewed
/// property of the skill: `skill_run` takes no timeout of its own.
pub const TIMEOUT_KEY: &str = "writer-timeout";
/// The metadata key (and its value) that marks a skill the agent wrote.
pub const CREATED_BY_KEY: &str = "writer-created-by";
pub const CREATED_BY_AGENT: &str = "agent";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    /// The skill is not loaded.
    Error,
    /// The skill loads; the line says how it would be better.
    Hint,
}

/// One thing the validator found. `code` is stable (the vectors and the web key on it); `message`
/// is the text shown, with the fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub severity: Severity,
    pub code: &'static str,
    /// The front matter field it is about (`name`, `description`, ...), `None` for the file.
    pub field: Option<&'static str>,
    pub message: String,
}

impl Finding {
    fn error(code: &'static str, field: Option<&'static str>, message: impl Into<String>) -> Self {
        Finding {
            severity: Severity::Error,
            code,
            field,
            message: message.into(),
        }
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

/// The front matter of a skill as far as the validator could read it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    pub name: Option<String>,
    pub description: Option<String>,
    pub compatibility: Option<String>,
    /// String keys to string values; a value that is not a string is a finding, not an entry.
    pub metadata: BTreeMap<String, String>,
    /// The Markdown after the front matter.
    pub body: String,
}

impl Parsed {
    /// The secrets the skill declares (`metadata.writer-secrets`), in order, without repeats.
    pub fn secrets(&self) -> Vec<String> {
        parse_secrets(
            self.metadata
                .get(SECRETS_KEY)
                .map(String::as_str)
                .unwrap_or(""),
        )
    }

    /// The folders the skill declares (`metadata.writer-files`) as lines (`~/.aws`,
    /// `~/.aws/sso/cache rw`), sorted; empty when none, or when a line breaks a rule (which
    /// [`check`] reports, and the skill is then not loaded).
    pub fn folders(&self) -> Vec<String> {
        files_of(&self.metadata)
            .map(|lines| crate::pysandbox::grants::texts(&lines))
            .unwrap_or_default()
    }

    /// The skill declares that its scripts use the network (`metadata.writer-network: online`).
    pub fn online(&self) -> bool {
        crate::skills_run::declares_online(&self.metadata)
    }

    /// How long each run of its scripts may take (`metadata.writer-timeout`): the default when
    /// absent, and when the value breaks the rule (which [`check`] reports, and the skill is then
    /// not loaded, so no run ever reads that default).
    pub fn timeout(&self) -> std::time::Duration {
        timeout_of(&self.metadata).unwrap_or(std::time::Duration::from_secs(
            crate::pysandbox::DEFAULT_TIMEOUT_SECS,
        ))
    }

    /// The agent wrote it (`metadata.writer-created-by: agent`).
    pub fn created_by_agent(&self) -> bool {
        self.metadata.get(CREATED_BY_KEY).map(String::as_str) == Some(CREATED_BY_AGENT)
    }
}

/// The grants of `metadata.writer-files`: one per line, the one grammar of `pysandbox::grants`.
/// Read as written, never against the machine: whether a vault ` rw` line counts is the engine's
/// decision for the vault (ADR 2026-12-11, 6), taken where the card and the run are made.
fn files_of(
    metadata: &BTreeMap<String, String>,
) -> Result<Vec<crate::pysandbox::grants::GrantLine>, String> {
    crate::pysandbox::grants::parse_lines(
        metadata
            .get(FILES_KEY)
            .map(String::as_str)
            .unwrap_or("")
            .lines(),
    )
}

/// `metadata.writer-timeout` read by the one parser of a run's timeout (absent: the default).
fn timeout_of(metadata: &BTreeMap<String, String>) -> Result<std::time::Duration, String> {
    crate::pysandbox::parse_timeout(TIMEOUT_KEY, metadata.get(TIMEOUT_KEY).map(String::as_str))
}

/// The value Writer writes for a run's timeout of `secs`: empty (the key is absent) for the default.
pub fn timeout_value(secs: u64) -> String {
    if secs == crate::pysandbox::DEFAULT_TIMEOUT_SECS {
        String::new()
    } else {
        secs.to_string()
    }
}

/// Names separated by whitespace, each once, in order.
pub fn parse_secrets(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in text.split_whitespace() {
        if !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    }
    out
}

/// What [`check`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// `None` when there is no readable front matter.
    pub parsed: Option<Parsed>,
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn has_errors(&self) -> bool {
        self.findings.iter().any(Finding::is_error)
    }

    /// The error findings only, as text for a tool result.
    pub fn error_text(&self) -> String {
        self.findings
            .iter()
            .filter(|f| f.is_error())
            .map(|f| f.message.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// A name per the spec: 1 to 64 characters of `a-z`, `0-9` and single hyphens, none leading or
/// trailing. Returns the first rule it breaks.
pub fn name_problem(name: &str) -> Option<Finding> {
    if name.is_empty() {
        return Some(Finding::error(
            "name-missing",
            Some("name"),
            "Name is required.",
        ));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Some(Finding::error(
            "name-length",
            Some("name"),
            format!("The name is at most {MAX_NAME_CHARS} characters."),
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Some(Finding::error(
            "name-chars",
            Some("name"),
            "The name uses lowercase letters, digits and hyphens only.",
        ));
    }
    if name.starts_with('-') || name.ends_with('-') || name.contains("--") {
        return Some(Finding::error(
            "name-hyphen",
            Some("name"),
            "The name has no leading, trailing or double hyphen.",
        ));
    }
    None
}

fn clean_text(y: &Yaml) -> Option<String> {
    match y {
        Yaml::String(s) => Some(s.trim().to_string()),
        _ => None,
    }
}

/// The front matter boundary of a skill's text, in bytes of it: the one split every reader of a
/// `SKILL.md` uses (the validator, the patcher, `edits`, the card's front matter test).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fences {
    /// The YAML: from after the opening fence line to before the newline that ends it.
    pub yaml: (usize, usize),
    /// Where the closing fence line begins.
    pub close: usize,
    /// Where the body begins: after the closing fence line (the end of the text when that line
    /// has no newline).
    pub body: usize,
}

/// The [`Fences`] of `text`: an optional byte order mark, a first line of exactly `---`, YAML of
/// at least one line, and the next line of exactly `---` (a line ends with `\n` or `\r\n`; a
/// `...` or `--- ` line is YAML, not a fence). `None` without a closed block.
pub fn fences(text: &str) -> Option<Fences> {
    let start = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let open = ["---\n", "---\r\n"]
        .into_iter()
        .find(|f| text[start..].starts_with(f))?;
    let yaml_start = start + open.len();
    let mut at = yaml_start;
    while at < text.len() {
        let end = text[at..].find('\n').map(|i| at + i);
        let line = &text[at..end.unwrap_or(text.len())];
        let line = match end {
            Some(_) => line.strip_suffix('\r').unwrap_or(line),
            None => line,
        };
        if line == "---" && at > yaml_start {
            let yaml_end = if text[..at].ends_with("\r\n") {
                at - 2
            } else {
                at - 1
            };
            return Some(Fences {
                yaml: (yaml_start, yaml_end.max(yaml_start)),
                close: at,
                body: end.map_or(text.len(), |e| e + 1),
            });
        }
        match end {
            Some(e) => at = e + 1,
            None => break,
        }
    }
    None
}

/// Splits `SKILL.md` into its YAML front matter and the body ([`fences`]), line ends as `\n`.
/// `None` without a closed block.
fn split(text: &str) -> Option<(String, String)> {
    let f = fences(text)?;
    let lf = |t: &str| t.replace("\r\n", "\n");
    Some((lf(&text[f.yaml.0..f.yaml.1]), lf(&text[f.body..])))
}

fn metadata_of(map: &Hash, findings: &mut Vec<Finding>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(meta) = map.get(&Yaml::String("metadata".into())) else {
        return out;
    };
    let Some(entries) = meta.as_hash() else {
        findings.push(Finding::error(
            "metadata-type",
            Some("metadata"),
            "metadata is a map of text keys to text values.",
        ));
        return out;
    };
    for (k, v) in entries {
        match (k, v) {
            (Yaml::String(k), Yaml::String(v)) => {
                out.insert(k.clone(), v.clone());
            }
            _ => {
                findings.push(Finding::error(
                    "metadata-type",
                    Some("metadata"),
                    "Every metadata key and value is text: put numbers and booleans in quotes.",
                ));
                break;
            }
        }
    }
    out
}

/// A token of a vault file shown in a message: whole when it is at most 40 characters of
/// `[A-Za-z0-9_]`, otherwise not at all. The message is read by people and by an agent, so a long
/// or odd token (zero-width joiners, a sentence) never travels in it.
fn echoed_token(token: &str) -> String {
    let plain = !token.is_empty()
        && token.chars().count() <= 40
        && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain {
        token.to_string()
    } else {
        "A secret name in metadata".to_string()
    }
}

/// Checks one `SKILL.md`. `folder` is the name of the skill's folder (the name must equal it),
/// `has_scripts` says whether the skill has a `scripts/` folder (a hint when it has none).
pub fn check(folder: &str, text: &str, has_scripts: bool) -> Report {
    let mut findings = Vec::new();
    if text.len() > MAX_SKILL_FILE_BYTES {
        findings.push(Finding::error(
            "too-large",
            None,
            format!(
                "SKILL.md is over {} KB: move detail into references/.",
                MAX_SKILL_FILE_BYTES / 1024
            ),
        ));
    }
    let Some((yaml, body)) = split(text) else {
        findings.push(Finding::error(
            "no-frontmatter",
            None,
            "SKILL.md starts with a --- block holding name and description.",
        ));
        return Report {
            parsed: None,
            findings,
        };
    };
    let docs = match YamlLoader::load_from_str(&yaml) {
        Ok(d) => d,
        Err(_) => {
            findings.push(Finding::error(
                "frontmatter-yaml",
                None,
                "The front matter is not valid YAML.",
            ));
            return Report {
                parsed: None,
                findings,
            };
        }
    };
    let Some(map) = docs.first().and_then(Yaml::as_hash) else {
        findings.push(Finding::error(
            "frontmatter-yaml",
            None,
            "The front matter is a list of fields, name: value.",
        ));
        return Report {
            parsed: None,
            findings,
        };
    };
    let get = |key: &str| map.get(&Yaml::String(key.into()));

    let name = get("name").and_then(clean_text).filter(|n| !n.is_empty());
    match &name {
        None => findings.push(Finding::error(
            "name-missing",
            Some("name"),
            "Name is required.",
        )),
        Some(n) => {
            if let Some(f) = name_problem(n) {
                findings.push(f);
            } else if n != folder {
                findings.push(Finding::error(
                    "name-folder",
                    Some("name"),
                    format!("The name must equal its folder, {folder}."),
                ));
            }
        }
    }

    let description = get("description")
        .and_then(clean_text)
        .filter(|d| !d.is_empty());
    match &description {
        None => findings.push(Finding::error(
            "description-missing",
            Some("description"),
            "Description is required: what the skill does and when to use it.",
        )),
        Some(d) if d.chars().count() > MAX_DESCRIPTION_CHARS => findings.push(Finding::error(
            "description-length",
            Some("description"),
            format!("The description is at most {MAX_DESCRIPTION_CHARS} characters."),
        )),
        Some(_) => {}
    }

    let compatibility = match get("compatibility") {
        None => None,
        Some(y) => match clean_text(y).filter(|c| !c.is_empty()) {
            Some(c) if c.chars().count() <= MAX_COMPATIBILITY_CHARS => Some(c),
            Some(_) => {
                findings.push(Finding::error(
                    "compatibility-length",
                    Some("compatibility"),
                    format!("compatibility is at most {MAX_COMPATIBILITY_CHARS} characters."),
                ));
                None
            }
            None => {
                findings.push(Finding::error(
                    "compatibility-length",
                    Some("compatibility"),
                    "compatibility is 1 to 500 characters when given.",
                ));
                None
            }
        },
    };
    for field in ["license", "allowed-tools"] {
        if get(field).is_some_and(|y| !matches!(y, Yaml::String(_))) {
            findings.push(Finding::error(
                "field-type",
                Some(if field == "license" {
                    "license"
                } else {
                    "allowed-tools"
                }),
                format!("{field} is text."),
            ));
        }
    }
    let metadata = metadata_of(map, &mut findings);
    let secrets = parse_secrets(metadata.get(SECRETS_KEY).map(String::as_str).unwrap_or(""));
    // the one rule of a name an agent may use (`shared/secret-rules.json`)
    if let Some(bad) = secrets.iter().find(|s| !is_secret_name(s)) {
        findings.push(Finding::error(
            "secret-name",
            Some("metadata"),
            format!(
                "{} is not a secret name: capitals, digits and underscores, like JIRA_TOKEN, and not one the sandbox sets itself.",
                echoed_token(bad)
            ),
        ));
    }
    // the folders a script is granted: checked here, where they are declared, with the rules the
    // card and the run check again
    match files_of(&metadata) {
        Err(why) => findings.push(Finding::error(
            "folder-grant",
            Some("metadata"),
            // the refusal names the folder as normalised; a long one is cut, never echoed whole
            format!(
                "writer-files: {}.",
                why.chars()
                    .take(200)
                    .collect::<String>()
                    .trim_end_matches('.')
            ),
        )),
        // the skill still runs: where scripts get a copy-on-write vault the line is ignored
        Ok(lines)
            if lines
                .iter()
                .any(|l| l.root() == crate::pysandbox::grants::Root::Vault) =>
        {
            findings.push(Finding {
                severity: Severity::Hint,
                code: "vault-write-line",
                field: Some("metadata"),
                message: format!(
                    "writer-files: {}. Keep the line only for a machine without that layer, where it still grants the write.",
                    crate::pysandbox::grants::vault_copy().vault_line_rule
                ),
            })
        }
        Ok(_) => {}
    }
    // how long a run may take: refused here, never clamped, so a run never gets other than declared
    if let Err(why) = timeout_of(&metadata) {
        findings.push(Finding::error(
            "timeout",
            Some("metadata"),
            format!("{why}."),
        ));
    }
    if !has_scripts && !findings.iter().any(Finding::is_error) {
        findings.push(Finding {
            severity: Severity::Hint,
            code: "no-script",
            field: None,
            message: "Instructions only: a script would make it repeatable.".into(),
        });
    }
    Report {
        parsed: Some(Parsed {
            name,
            description,
            compatibility,
            metadata,
            body,
        }),
        findings,
    }
}

/// A name a skill may declare as a secret: what an agent may use (`secret_consumers`, the one
/// rule), so a skill never declares what the Keychain would refuse to grant.
pub fn is_secret_name(name: &str) -> bool {
    crate::secret_consumers::is_env_name(name) && !crate::secret_consumers::is_reserved_name(name)
}

/// A YAML double-quoted scalar for `s` (a JSON string is one).
fn quoted(s: &str) -> String {
    serde_json::to_string(s).expect("a string is JSON")
}

/// The metadata of a skill Writer writes: `base` (what the file already had, for an update) with
/// the keys Writer owns set from `secrets`, `folders` (lines of `metadata.writer-files`), `online`
/// (`metadata.writer-network`), `timeout` (seconds, `metadata.writer-timeout`; `None` or the
/// default: absent) and `created_by_agent`.
pub fn metadata_with(
    base: &BTreeMap<String, String>,
    secrets: &[String],
    folders: &[String],
    online: bool,
    timeout: Option<u64>,
    created_by_agent: bool,
) -> BTreeMap<String, String> {
    let mut meta = base.clone();
    meta.remove(SECRETS_KEY);
    meta.remove(FILES_KEY);
    meta.remove(NETWORK_KEY);
    meta.remove(TIMEOUT_KEY);
    if let Some(v) = timeout.map(timeout_value).filter(|v| !v.is_empty()) {
        meta.insert(TIMEOUT_KEY.into(), v);
    }
    if online {
        meta.insert(NETWORK_KEY.into(), ONLINE.into());
    }
    if !secrets.is_empty() {
        meta.insert(SECRETS_KEY.into(), secrets.join(" "));
    }
    if !folders.is_empty() {
        meta.insert(FILES_KEY.into(), folders.join("\n"));
    }
    if created_by_agent {
        meta.insert(CREATED_BY_KEY.into(), CREATED_BY_AGENT.into());
    }
    meta
}

/// The text of a `SKILL.md`: the one writer, so what the form and the tools save is what
/// [`check`] reads.
pub fn render(
    name: &str,
    description: &str,
    metadata: &BTreeMap<String, String>,
    body: &str,
) -> String {
    let meta = if metadata.is_empty() {
        String::new()
    } else {
        let rows: Vec<String> = metadata
            .iter()
            .map(|(k, v)| format!("  {}: {}", quoted(k), quoted(v)))
            .collect();
        format!("metadata:\n{}\n", rows.join("\n"))
    };
    format!(
        "---\nname: {}\ndescription: {}\n{meta}---\n\n{}\n",
        quoted(name),
        quoted(description.trim()),
        body.trim_matches('\n')
    )
}

/// The text of an existing `SKILL.md` with only what changed rewritten (ADR 2026-12-02 point 8:
/// an update keeps every other byte). The description and the secrets list are surgical front
/// matter edits (`index::patch`, which keeps comments, key order, quoting, `allowed-tools`,
/// `license` and every key Writer does not know); the body replaces what follows the closing
/// fence. `None` leaves a part alone. An error is a front matter this cannot edit without
/// altering other keys: the caller says to edit by hand.
pub fn patch_text(
    old: &str,
    description: Option<&str>,
    body: Option<&str>,
    secrets: Option<&[String]>,
    folders: Option<&[String]>,
    online: Option<bool>,
    timeout: Option<u64>,
) -> Result<String, String> {
    use crate::index::patch;
    use serde_json::Value;
    if description.is_some()
        || secrets.is_some()
        || folders.is_some()
        || online.is_some()
        || timeout.is_some()
    {
        one_boundary(old)?;
    }
    let mut text = old.to_string();
    if let Some(d) = description {
        text = patch::set_property(&text, "description", &Value::String(d.trim().into()), None)
            .map_err(|e| e.to_string())?;
    }
    if let Some(list) = secrets {
        text = patch_metadata(&text, SECRETS_KEY, &list.join(" "))?;
    }
    if let Some(lines) = folders {
        text = patch_metadata(&text, FILES_KEY, &lines.join("\n"))?;
    }
    if let Some(on) = online {
        // offline is the absence of the key
        text = patch_metadata(&text, NETWORK_KEY, if on { ONLINE } else { "" })?;
    }
    if let Some(secs) = timeout {
        // the default is the absence of the key
        text = patch_metadata(&text, TIMEOUT_KEY, &timeout_value(secs))?;
    }
    if let Some(b) = body {
        // the closing fence line stays as it is, the body is what follows it
        let fence_end =
            body_start(&text).ok_or_else(|| "its SKILL.md has no front matter".to_string())?;
        let eol = if text[..fence_end].contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut out = text[..fence_end].to_string();
        if !out.ends_with('\n') {
            out.push_str(eol);
        }
        out.push_str(eol);
        out.push_str(b.trim_matches('\n'));
        out.push_str(eol);
        text = out;
    }
    Ok(text)
}

/// Where the body of a `SKILL.md` begins: the byte after its closing front matter fence line (the
/// end of the text when that line has no newline). `None` with no front matter. The one split of a
/// skill's text into its front matter and its body (`patch_text`, `skills_edit`).
pub fn body_start(text: &str) -> Option<usize> {
    fences(text).map(|f| f.body)
}

/// The front matter keys are patched by the notes' patcher (`index::patch`, over
/// `index::frontmatter::fm_span`), whose block also ends at a `...` line, a `---` line with
/// trailing spaces or a first empty block; a skill's block ends only where [`fences`] says. A text
/// where the two disagree is refused before any key is read or written, so a patch never lands
/// where the validator does not read.
fn one_boundary(text: &str) -> Result<(), String> {
    let notes = crate::index::frontmatter::fm_span(text).map(|s| s.fm_end);
    if notes != fences(text).map(|f| f.close) {
        return Err(
            "SKILL.md's front matter holds a line read as its end (`...`, or `---` with spaces after it): remove it, then change the skill"
                .into(),
        );
    }
    Ok(())
}

/// Sets, replaces or removes (an empty `value`) one `metadata` key Writer owns, adding the
/// `metadata:` block when the file has none. The text is [`one_boundary`]'s.
fn patch_metadata(text: &str, name: &str, value: &str) -> Result<String, String> {
    use crate::index::patch;
    use serde_json::Value;
    let has_metadata = patch::read_property(text, "metadata")
        .map_err(|e| e.to_string())?
        .is_some();
    let key = format!("metadata.{name}");
    let has_key = has_metadata
        && patch::read_property(text, &key)
            .map(|p| p.is_some())
            .unwrap_or(false);
    if value.is_empty() {
        return if has_key {
            patch::remove_property(text, &key).map_err(|e| e.to_string())
        } else {
            Ok(text.to_string())
        };
    }
    if has_metadata {
        return patch::set_property(text, &key, &Value::String(value.to_string()), None)
            .map_err(|e| e.to_string());
    }
    let close = fences(text)
        .ok_or_else(|| "its SKILL.md has no front matter".to_string())?
        .close;
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = text[..close].to_string();
    out.push_str(&format!(
        "metadata:{eol}  {}: {}{eol}",
        quoted(name),
        quoted(value)
    ));
    out.push_str(&text[close..]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// One boundary for the skill patcher: a `--- ` line (or `...`) inside the YAML ends the
    /// notes' block but not the skill's, so a patch there would land where the validator does not
    /// read. Such a text is refused, or the result declares what was asked.
    #[test]
    fn a_patch_never_lands_outside_the_front_matter_the_validator_reads() {
        for line in ["--- ", "..."] {
            let text = format!(
                "---\nname: tool\ndescription: Use when testing.\n{line}\nx: 1\n---\nBody\n"
            );
            match patch_text(
                &text,
                None,
                None,
                Some(&["A_KEY".to_string()]),
                None,
                None,
                None,
            ) {
                Ok(out) => {
                    let parsed = check("tool", &out, false).parsed.expect("it parses");
                    assert_eq!(parsed.secrets(), ["A_KEY"], "{out}");
                }
                Err(e) => assert!(e.contains("read as its end"), "{e}"),
            }
        }
    }

    const VECTORS: &str = include_str!("../../shared/skills-spec-vectors.json");

    /// Every vector of the shared file: the skill text, its folder, whether it has scripts, and the
    /// codes it must give (errors first, then hints), in order.
    #[test]
    fn the_vectors_hold() {
        let v: Value = serde_json::from_str(VECTORS).unwrap();
        let cases = v["cases"].as_array().unwrap();
        assert!(cases.len() >= 20);
        for c in cases {
            let id = c["id"].as_str().unwrap();
            let report = check(
                c["folder"].as_str().unwrap(),
                c["text"].as_str().unwrap(),
                c["scripts"].as_bool().unwrap_or(true),
            );
            let got: Vec<&str> = report.findings.iter().map(|f| f.code).collect();
            let want: Vec<&str> = c["codes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap())
                .collect();
            assert_eq!(got, want, "vector {id}");
            for f in &report.findings {
                let sev = if f.is_error() { "error" } else { "hint" };
                assert_eq!(
                    v["severities"][f.code].as_str(),
                    Some(sev),
                    "severity of {} in {id}",
                    f.code
                );
            }
        }
    }

    /// `metadata.writer-timeout`: absent is the default; the bounds are the one parser's, read
    /// from the constant (the most is accepted, one more is a finding); the default is written as
    /// no key, any other value as its number, and both read back as what was asked.
    #[test]
    fn a_skills_timeout_is_checked_by_the_one_parser_and_written_back_as_asked() {
        use crate::pysandbox::{DEFAULT_TIMEOUT_SECS, MAX_TIMEOUT_SECS};
        let md = |v: &str| {
            format!("---\nname: x\ndescription: Does a thing. Use when asked.\nmetadata:\n  writer-timeout: \"{v}\"\n---\n\nBody.\n")
        };
        let plain = "---\nname: x\ndescription: Does a thing. Use when asked.\n---\n\nBody.\n";
        let parsed = check("x", plain, true).parsed.unwrap();
        assert_eq!(parsed.timeout().as_secs(), DEFAULT_TIMEOUT_SECS);
        let max = check("x", &md(&MAX_TIMEOUT_SECS.to_string()), true);
        assert!(!max.has_errors(), "{:?}", max.findings);
        assert_eq!(max.parsed.unwrap().timeout().as_secs(), MAX_TIMEOUT_SECS);
        for bad in [(MAX_TIMEOUT_SECS + 1).to_string(), "0".into(), "ten".into()] {
            let r = check("x", &md(&bad), true);
            let f = r.findings.iter().find(|f| f.code == "timeout").expect(&bad);
            assert!(
                f.message.contains(&MAX_TIMEOUT_SECS.to_string()),
                "{}",
                f.message
            );
        }
        for secs in [DEFAULT_TIMEOUT_SECS, 600] {
            let meta = metadata_with(&BTreeMap::new(), &[], &[], false, Some(secs), false);
            assert_eq!(meta.contains_key(TIMEOUT_KEY), secs != DEFAULT_TIMEOUT_SECS);
            let t = render("x", "Does a thing. Use when asked.", &meta, "Body.");
            assert_eq!(
                check("x", &t, true).parsed.unwrap().timeout().as_secs(),
                secs
            );
            let patched = patch_text(plain, None, None, None, None, None, Some(secs)).unwrap();
            assert_eq!(patched.contains(TIMEOUT_KEY), secs != DEFAULT_TIMEOUT_SECS);
            assert_eq!(
                check("x", &patched, true)
                    .parsed
                    .unwrap()
                    .timeout()
                    .as_secs(),
                secs
            );
        }
        // back to the default takes the key away
        let back = patch_text(
            &md("600"),
            None,
            None,
            None,
            None,
            None,
            Some(DEFAULT_TIMEOUT_SECS),
        )
        .unwrap();
        assert!(!back.contains(TIMEOUT_KEY), "{back}");
    }

    #[test]
    fn render_reads_back_clean() {
        let meta = metadata_with(
            &BTreeMap::new(),
            &["JIRA_TOKEN".into(), "JIRA_SITE".into()],
            &[],
            false,
            None,
            true,
        );
        let t = render(
            "jira-sprint",
            "Moves tickets. Use when asked: \"plan a sprint\".",
            &meta,
            "## Steps\n1. Run it.",
        );
        let r = check("jira-sprint", &t, true);
        assert!(r.findings.is_empty(), "{:?}", r.findings);
        let p = r.parsed.unwrap();
        assert_eq!(p.secrets(), ["JIRA_TOKEN", "JIRA_SITE"]);
        assert!(p.created_by_agent());
        assert_eq!(p.body.trim(), "## Steps\n1. Run it.");
        assert!(p.description.unwrap().contains("\"plan a sprint\""));
    }

    #[test]
    fn an_update_keeps_the_other_metadata_and_the_agent_mark() {
        let t = "---\nname: a\ndescription: d\nmetadata:\n  author: me\n  writer-created-by: agent\n---\n\nbody\n";
        let p = check("a", t, true).parsed.unwrap();
        let meta = metadata_with(&p.metadata, &["X_KEY".to_string()], &[], false, None, false);
        let out = render("a", "d", &meta, &p.body);
        let again = check("a", &out, true);
        assert!(again.findings.is_empty(), "{:?} in {out}", again.findings);
        let q = again.parsed.unwrap();
        assert_eq!(q.metadata.get("author").map(String::as_str), Some("me"));
        assert!(q.created_by_agent());
        assert_eq!(q.secrets(), ["X_KEY"]);
        assert_eq!(q.body.trim(), "body");
    }

    #[test]
    fn the_folders_a_skill_declares_are_read_with_the_one_grammar() {
        let text = |files: &str| {
            render(
                "x",
                "Does a thing. Use when asked.",
                &BTreeMap::from([(FILES_KEY.to_string(), files.to_string())]),
                "Body.",
            )
        };
        let ok = check("x", &text("~/.kube\n~/.aws/sso/cache rw\n~/.aws"), true);
        assert!(!ok.has_errors(), "{:?}", ok.findings);
        assert_eq!(
            ok.parsed.unwrap().folders(),
            ["~/.aws", "~/.aws/sso/cache rw", "~/.kube"]
        );
        for bad in [
            "~/.ssh",
            "~/.config/gh rw",
            "~",
            "~/a/../b",
            "/etc",
            "elsewhere",
            // a chat's saved tool results are its own runs', never a skill's declaration
            "~/.claude/projects/-Users-u-V/0b5f4c1e-6e7b-4c1a-9d2e-3f4a5b6c7d8e/tool-results",
        ] {
            let r = check("x", &text(bad), true);
            assert!(r.has_errors(), "{bad}");
            assert_eq!(r.findings[0].code, "folder-grant", "{bad}");
            // an invalid declaration grants nothing
            assert!(r.parsed.unwrap().folders().is_empty(), "{bad}");
        }
        // no declaration, no folders
        assert!(check("x", &text(""), true)
            .parsed
            .unwrap()
            .folders()
            .is_empty());
    }

    /// ADR 2026-12-11: an old vault ` rw` line loads and the skill says it is not needed; reading it
    /// asks nothing of the machine (the engine decides, where the card and the run are made).
    #[test]
    fn an_old_vault_write_line_loads_with_a_hint_and_is_read_as_written() {
        let text = render(
            "x",
            "Does a thing. Use when asked.",
            &BTreeMap::from([(FILES_KEY.to_string(), "Reports/ rw\n~/.kube".to_string())]),
            "Body.",
        );
        let r = check("x", &text, true);
        assert!(!r.has_errors(), "{:?}", r.findings);
        let hint = r
            .findings
            .iter()
            .find(|f| f.code == "vault-write-line")
            .unwrap();
        // not advice to delete: where there is no layer the line still grants the write
        assert!(
            hint.message.contains("still grants the write"),
            "{}",
            hint.message
        );
        assert!(
            !hint.message.contains("Remove the line"),
            "{}",
            hint.message
        );
        assert_eq!(r.parsed.unwrap().folders(), ["Reports/ rw", "~/.kube"]);
    }

    #[test]
    fn secrets_parse_once_in_order() {
        assert_eq!(parse_secrets(" A  B A\nC"), ["A", "B", "C"]);
        assert!(is_secret_name("JIRA_TOKEN") && !is_secret_name("jira") && !is_secret_name("1A"));
    }

    #[test]
    fn a_long_or_odd_secret_token_never_travels_in_the_message() {
        let token = "A\u{200d}".repeat(250);
        let text = format!(
            "---\nname: x\ndescription: d\nmetadata:\n  writer-secrets: \"{token}\"\n---\n"
        );
        let report = check("x", &text, true);
        let f = report
            .findings
            .iter()
            .find(|f| f.code == "secret-name")
            .unwrap();
        assert!(
            f.message.is_ascii() && f.message.len() < 200,
            "{}",
            f.message
        );
        assert!(f.message.starts_with("A secret name in metadata is not"));
        // a plain short token is still named
        let ok = text.replace(&token, "9JIRA_TOKEN");
        let f = check("x", &ok, true)
            .findings
            .into_iter()
            .find(|f| f.code == "secret-name")
            .unwrap();
        assert!(f.message.starts_with("9JIRA_TOKEN is not a secret name"));
        let long = text.replace(&token, &"a".repeat(41));
        let f = check("x", &long, true)
            .findings
            .into_iter()
            .find(|f| f.code == "secret-name")
            .unwrap();
        assert!(f.message.starts_with("A secret name in metadata"));
    }
}
