//! The MCP servers a Writer server has from the desktop that set it up (ADR 2026-12-31 "Give a
//! server the desktop's MCP servers"). Tauri-free; names no backend.
//!
//! - [`McpServerDef`]: one server as the desktop's own agent program has it. A value that can be a
//!   secret is never a field of it, only its name ([`SecretRef`]): a header, a variable, the
//!   arguments, the path and query of an address (a key is often in one of those two) and an OAuth
//!   client's secret.
//! - [`ReadServer`]: what a backend read of the desktop's own (`BackendOps::mcp_definitions`), with
//!   the values it could see beside the definition.
//! - The server's list, `<data dir>/mcp-servers.json`, and its one writer, [`replace`]. The values are
//!   in the server's secret store, under a name made here ([`store_key`]).
//! - [`given`]: what a chat is started with. A definition is rendered by the backend's adapter
//!   (`ToolsAdapter::launch_servers`) with references to variables, and the values go in the
//!   environment of the one child.
//!
//! Nothing here logs a name of a server or what it points at: counts only.

use super::mcp_wiring::server_key;
use crate::cli::mcp::SERVER_NAME;
use crate::plugin_secrets::{PluginSecrets, SecretValues, MAX_SECRET_BYTES};
use crate::spawn_identity::SpawnIdentity;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The list, in the server's data folder (closed to the agents).
pub const FILE: &str = "mcp-servers.json";
const FILE_VERSION: u32 = 1;
/// The most servers one backend can be given.
pub const MAX_SERVERS: usize = 100;
/// A server's or a value's name; the store's own limit holds for the key made of both.
const MAX_NAME: usize = 100;
/// The start of every variable a value travels in to its server.
pub const VAR_PREFIX: &str = "WRITER_MCP_";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    Http,
    Sse,
    Stdio,
}

/// The name of one value of a server that can be a secret: `header.<name>`, `env.<name>`, `args`,
/// `path` or `client-secret`. The same text on the wire, in the list and at the end of the name it is
/// stored under. `args` is the JSON array of the arguments.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, specta::Type,
)]
#[serde(try_from = "String", into = "String")]
pub struct SecretRef(String);

const HEADER: &str = "header.";
const ENV: &str = "env.";
const ARGS: &str = "args";
const PATH: &str = "path";
const CLIENT_SECRET: &str = "client-secret";

impl SecretRef {
    pub fn header(name: &str) -> Result<Self, String> {
        Self::try_from(format!("{HEADER}{name}"))
    }

    pub fn env(name: &str) -> Result<Self, String> {
        Self::try_from(format!("{ENV}{name}"))
    }

    pub fn args() -> Self {
        Self(ARGS.into())
    }

    pub fn path() -> Self {
        Self(PATH.into())
    }

    pub fn client_secret() -> Self {
        Self(CLIENT_SECRET.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn of_header(&self) -> Option<&str> {
        self.0.strip_prefix(HEADER)
    }

    fn of_env(&self) -> Option<&str> {
        self.0.strip_prefix(ENV)
    }

    /// What a person calls it.
    pub fn label(&self) -> &str {
        match self.0.as_str() {
            ARGS => "the arguments",
            PATH => "the address",
            CLIENT_SECRET => "the client secret",
            named => named.split_once('.').map_or(named, |(_, name)| name),
        }
    }

    /// Does a server of `transport` have such a value?
    fn fits(&self, transport: McpTransport) -> bool {
        let of_program = self.0 == ARGS || self.of_env().is_some();
        of_program == (transport == McpTransport::Stdio)
    }

    /// Two headers that differ in case are one header.
    fn identity(&self) -> String {
        match self.of_header() {
            Some(name) => format!("{HEADER}{}", name.to_ascii_lowercase()),
            None => self.0.clone(),
        }
    }
}

impl TryFrom<String> for SecretRef {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let name = text
            .strip_prefix(HEADER)
            .or_else(|| text.strip_prefix(ENV))
            .filter(|n| !n.is_empty() && n.len() <= MAX_NAME);
        let ok = match name {
            // a variable's name is a shell's, a header's the letters a header has in practice
            Some(name) if text.starts_with(ENV) => {
                !name.starts_with(|c: char| c.is_ascii_digit())
                    && !name.starts_with("WRITER_")
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            }
            Some(name) => name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
            None => [ARGS, PATH, CLIENT_SECRET].contains(&text.as_str()),
        };
        if ok {
            Ok(Self(text))
        } else {
            Err("a header or variable has a name that cannot be used".into())
        }
    }
}

impl From<SecretRef> for String {
    fn from(r: SecretRef) -> String {
        r.0
    }
}

/// The OAuth options of a server that are not secret.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(deny_unknown_fields)]
pub struct McpOauth {
    /// The server takes no sign-in, and its agent must not try one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_url: Option<String>,
}

/// One MCP server of one backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(deny_unknown_fields)]
pub struct McpServerDef {
    pub name: String,
    pub transport: McpTransport,
    /// Scheme, host and port: what follows is the value [`SecretRef::path`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The values it needs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<SecretRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<McpOauth>,
    /// Is it on, where it was read? On the server the backend's own switches say so, set from this.
    pub enabled: bool,
}

/// Text that one of the agent programs would replace by a variable or a file: refused in everything a
/// definition or a value says, so that nothing but Writer's own references is filled in.
pub fn has_reference(text: &str) -> bool {
    ["${", "{env:", "{file:"].iter().any(|r| text.contains(r))
}

impl McpServerDef {
    /// A server of which only the name is known.
    pub fn named(name: &str, transport: McpTransport) -> Self {
        Self {
            name: name.to_string(),
            transport,
            address: None,
            command: None,
            values: Vec::new(),
            oauth: None,
            enabled: true,
        }
    }

    /// What it is, for a person: the host, or the command.
    pub fn target(&self) -> String {
        let address = self.address.as_deref();
        address
            .map(|a| a.split_once("://").map_or(a, |(_, host)| host))
            .or(self.command.as_deref())
            .unwrap_or_default()
            .to_string()
    }

    /// Can it be given to an agent as it is? The sentence says what is wrong with it.
    pub fn check(&self) -> Result<(), String> {
        let name = &self.name;
        let key = server_key(name);
        if name.trim().is_empty() || name.len() > MAX_NAME || name.chars().any(char::is_control) {
            return Err("a server has a name that cannot be used".into());
        }
        if key == SERVER_NAME || key.starts_with(&format!("{SERVER_NAME}_")) {
            return Err(format!("{name}: the name is Writer's own"));
        }
        match (self.transport, &self.address, &self.command) {
            (McpTransport::Stdio, None, Some(command)) => {
                if command.trim().is_empty() || command.chars().any(char::is_control) {
                    return Err(format!("{name}: the command cannot be used"));
                }
            }
            (McpTransport::Http | McpTransport::Sse, Some(address), None) => {
                if split_url(address) != Ok((address.clone(), None)) {
                    return Err(format!("{name}: the address cannot be used"));
                }
            }
            _ => return Err(format!("{name}: it has no address or command")),
        }
        let mut seen = BTreeSet::new();
        for value in &self.values {
            if !value.fits(self.transport) || !seen.insert(value.identity()) {
                return Err(format!(
                    "{name}: {} is there twice or out of place",
                    value.label()
                ));
            }
        }
        let oauth = self.oauth.clone().unwrap_or_default();
        let texts = [
            Some(name),
            self.address.as_ref(),
            self.command.as_ref(),
            oauth.client_id.as_ref(),
            oauth.scope.as_ref(),
            oauth.redirect_uri.as_ref(),
            oauth.metadata_url.as_ref(),
        ];
        if texts.into_iter().flatten().any(|t| has_reference(t)) {
            return Err(format!("{name}: it uses a variable"));
        }
        Ok(())
    }
}

/// An address as [`McpServerDef::address`] and the value of [`SecretRef::path`] (`None`: the root).
pub fn split_url(url: &str) -> Result<(String, Option<String>), String> {
    let refused = |why: &str| Err(why.to_string());
    let Some((scheme, rest)) = url.split_once("://") else {
        return refused("its address is not a web address");
    };
    let at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, tail) = rest.split_at(at);
    if has_reference(host) {
        return refused("its address uses a variable");
    }
    let Ok(parsed) = url::Url::parse(&format!("{scheme}://{host}/")) else {
        return refused("its address is not a web address");
    };
    if !["http", "https"].contains(&parsed.scheme()) || parsed.host_str().is_none() {
        return refused("its address is not a web address");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return refused("its address has a password in it");
    }
    let origin = parsed.as_str().trim_end_matches('/').to_string();
    let tail = tail.split('#').next().unwrap_or_default();
    Ok((
        origin,
        (!tail.is_empty() && tail != "/").then(|| tail.to_string()),
    ))
}

/// One server as a backend has it on this machine.
#[derive(Debug)]
pub struct ReadServer {
    pub def: McpServerDef,
    /// By [`SecretRef`], the values the backend says. One it hides is in `def.values` only.
    pub values: SecretValues,
    /// Why it cannot be given to a server.
    pub not_sent: Option<String>,
}

impl ReadServer {
    pub fn new(def: McpServerDef) -> Self {
        Self {
            def,
            values: SecretValues::default(),
            not_sent: None,
        }
    }

    /// `why` can be a sentence of [`McpServerDef::check`], which starts with the name.
    pub fn refused(name: &str, transport: McpTransport, why: impl Into<String>) -> Self {
        let why = why.into();
        let bare = why.strip_prefix(&format!("{name}: "));
        Self {
            not_sent: Some(bare.unwrap_or(&why).to_string()),
            ..Self::new(McpServerDef::named(name, transport))
        }
    }

    /// The definition needs `name`; `value` is kept beside it, unless the backend hides it or it is
    /// itself a reference to something of this machine.
    pub fn add(&mut self, name: SecretRef, value: Option<&str>) {
        if let Some(value) = value.filter(|v| !has_reference(v)) {
            self.values.0.insert(name.0.clone(), value.to_string());
        }
        self.def.values.push(name);
    }

    /// The whole of an address, or why it cannot be used.
    pub fn add_url(&mut self, url: &str) -> Result<(), String> {
        let (address, path) = split_url(url)?;
        self.def.address = Some(address);
        if let Some(path) = path {
            self.add(SecretRef::path(), Some(&path));
        }
        Ok(())
    }

    /// The arguments, or why they cannot be used: nobody types a list of them.
    pub fn add_args(&mut self, args: &[String]) -> Result<(), String> {
        if args.iter().any(|a| has_reference(a)) {
            return Err("its arguments use a variable".into());
        }
        if !args.is_empty() {
            self.add(
                SecretRef::args(),
                Some(&serde_json::json!(args).to_string()),
            );
        }
        Ok(())
    }

    /// The value of a hidden `name`, which the person typed.
    pub fn type_in(&mut self, name: &SecretRef, value: &str) {
        self.values.0.insert(name.0.clone(), value.to_string());
    }

    /// The values there are, by name.
    pub fn values(&self) -> impl Iterator<Item = (&SecretRef, &str)> {
        let names = self.def.values.iter();
        names.filter_map(|name| Some((name, self.values.0.get(name.as_str())?.as_str())))
    }

    /// The names of the values the backend hid.
    pub fn hidden(&self) -> Vec<SecretRef> {
        let values = self.def.values.iter();
        values
            .filter(|v| !self.values.0.contains_key(v.as_str()))
            .cloned()
            .collect()
    }
}

// ------------------------------------------------------------------------------- the server's list

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Doc {
    version: u32,
    /// By backend.
    servers: BTreeMap<String, Vec<McpServerDef>>,
}

/// One at a time: the list and its values are written together.
static WRITING: Mutex<()> = Mutex::new(());

/// The list; `None` when it is damaged.
fn read(data_dir: &Path) -> Result<Option<Doc>, String> {
    let text = match std::fs::read(data_dir.join(FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Some(Doc::default())),
        Err(e) => {
            return Err(format!(
                "the MCP servers could not be read ({:?})",
                e.kind()
            ))
        }
    };
    let doc = serde_json::from_slice::<Doc>(&text).ok();
    Ok(doc.filter(|doc| doc.version == FILE_VERSION))
}

/// The servers `backend` was given.
pub fn list(data_dir: &Path, backend: &str) -> Result<Vec<McpServerDef>, String> {
    let doc = read(data_dir)?;
    let mut doc = doc.ok_or("the list of MCP servers is damaged: send it again")?;
    Ok(doc.servers.remove(backend).unwrap_or_default())
}

/// Where the values of `backend`'s servers are in the store.
fn store_prefix(backend: &str) -> String {
    format!("features.mcp.{backend}.")
}

/// Where a value of `server` is in the store. No part but the last can have a dot in it.
fn store_key(backend: &str, server: &str, value: &SecretRef) -> String {
    format!(
        "{}{}.{}",
        store_prefix(backend),
        server_key(server),
        value.as_str()
    )
}

/// The names of `def`'s values that the store has.
pub fn stored(
    secrets: &PluginSecrets,
    backend: &str,
    def: &McpServerDef,
) -> Result<Vec<SecretRef>, String> {
    let key = |v: &SecretRef| store_key(backend, &def.name, v);
    let keys: Vec<String> = def.values.iter().map(key).collect();
    let has = secrets.feature_keys_set(&keys)?;
    let values = def.values.iter();
    Ok(values.filter(|v| has.contains(&key(v))).cloned().collect())
}

/// One value a desktop sends, for the server and the name its definition says.
pub struct SentValue<'a> {
    pub server: &'a str,
    pub name: &'a SecretRef,
    pub value: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// What was sent cannot be used: the sentence says which server.
    Sent(String),
    /// The list or the store cannot be read or written. Nothing changed, or the values only.
    Store(String),
    /// It was no longer wanted, right before the write. Nothing changed.
    GivenUp,
}

/// Gives `backend` the servers `servers`, in place of those it had, with their values. A value that is
/// not sent is the one the server has, while what it is for stayed the same: a key is never handed to
/// another address or program than the one it was given for. `fits`: can the backend take such a
/// value? `wanted` is asked last, right before the write. Returns the names of those it had.
pub fn replace(
    data_dir: &Path,
    secrets: &PluginSecrets,
    backend: &str,
    servers: &[McpServerDef],
    sent: &[SentValue<'_>],
    fits: &dyn Fn(&str) -> bool,
    wanted: &dyn Fn() -> bool,
) -> Result<Vec<String>, Refused> {
    let _one = WRITING.lock();
    let by_key = check_all(servers).map_err(Refused::Sent)?;
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    for v in sent {
        let declared = by_key
            .get(&server_key(v.server))
            .filter(|def| def.name == v.server && def.values.contains(v.name));
        if declared.is_none() {
            return Err(Refused::Sent(
                "a value is for a server that is not in the list".into(),
            ));
        }
        check_value(v, fits).map_err(Refused::Sent)?;
        let key = store_key(backend, v.server, v.name);
        if values.insert(key, v.value.to_string()).is_some() {
            return Err(Refused::Sent(format!("{}: a value is twice", v.server)));
        }
    }
    // a damaged list has nothing to keep a value for, and is replaced
    let mut doc = read(data_dir).map_err(Refused::Store)?.unwrap_or_default();
    let had = doc.servers.remove(backend).unwrap_or_default();
    for def in servers {
        let before = had.iter().find(|d| d.name == def.name);
        let missing = |v: &&SecretRef| !values.contains_key(&store_key(backend, &def.name, v));
        let missing: Vec<&SecretRef> = def.values.iter().filter(missing).collect();
        let Some(first) = missing.first() else {
            continue;
        };
        let ask = || Refused::Sent(format!("{}: enter {}", def.name, first.label()));
        let same = before.is_some_and(|b| {
            (b.transport, &b.address, &b.command) == (def.transport, &def.address, &def.command)
        });
        if !same {
            return Err(ask());
        }
        let of_store = |v: &SecretRef| {
            secrets
                .feature_get(&store_key(backend, &def.name, v))
                .map_err(Refused::Store)
        };
        // the rest of where a value goes: the path of an address, the arguments of a program
        for place in [SecretRef::path(), SecretRef::args()] {
            let sent = values.get(&store_key(backend, &def.name, &place));
            let goes_on = missing.contains(&&place);
            if !goes_on && of_store(&place)?.as_ref() != sent {
                return Err(ask());
            }
        }
        let mut kept = Vec::new();
        for v in &missing {
            let value = of_store(v)?.ok_or_else(ask)?;
            kept.push((store_key(backend, &def.name, v), value));
        }
        values.extend(kept);
    }
    let (count, secret_count) = (servers.len(), values.len());
    // the values first, in one write: a chat that starts before the list is there finds the old list,
    // and a server of it whose value is gone is left out
    match secrets.feature_replace(&store_prefix(backend), &SecretValues(values), wanted) {
        Ok(true) => {}
        Ok(false) => return Err(Refused::GivenUp),
        Err(why) => return Err(Refused::Store(why)),
    }
    doc.version = FILE_VERSION;
    if !servers.is_empty() {
        doc.servers.insert(backend.to_string(), servers.to_vec());
    }
    let text = serde_json::to_vec_pretty(&doc)
        .map_err(|_| Refused::Store("the MCP servers could not be written".into()))?;
    crate::plugins::write_atomic_private(data_dir, FILE, &text, 0o600)
        .map_err(|_| Refused::Store("the MCP servers could not be written".into()))?;
    log::info!(target: "agent", "mcp servers replaced (servers={count}, values={secret_count})");
    Ok(had.into_iter().map(|d| d.name).collect())
}

/// Every definition by its key: two of one key are one server to every agent program.
fn check_all(servers: &[McpServerDef]) -> Result<BTreeMap<String, &McpServerDef>, String> {
    if servers.len() > MAX_SERVERS {
        return Err(format!("at most {MAX_SERVERS} servers"));
    }
    let mut by_key = BTreeMap::new();
    for def in servers {
        def.check()?;
        if by_key.insert(server_key(&def.name), def).is_some() {
            return Err(format!("{}: another server has this name", def.name));
        }
    }
    Ok(by_key)
}

/// Can the value be given to an agent as it is? The sentence never has the value.
pub fn check_value(v: &SentValue<'_>, fits: &dyn Fn(&str) -> bool) -> Result<(), String> {
    let refused = |why: &str| Err(format!("{}: {} {why}", v.server, v.name.label()));
    let args = (*v.name == SecretRef::args())
        .then(|| serde_json::from_str::<Vec<String>>(v.value).unwrap_or_default());
    if args.as_ref().is_some_and(Vec::is_empty) {
        return refused("cannot be read");
    }
    let parts = args.unwrap_or_else(|| vec![v.value.to_string()]);
    if v.value.is_empty() {
        return refused("is empty");
    }
    if v.value.len() > MAX_SECRET_BYTES {
        return refused("is too long");
    }
    if parts.iter().any(|p| has_reference(p)) {
        return refused("uses a variable");
    }
    let of_header = v.name.fits(McpTransport::Http);
    let broken = |p: &String| p.contains('\0') || (of_header && p.chars().any(char::is_control));
    if parts.iter().any(|p| broken(p) || !fits(p)) {
        return refused("has a character this agent cannot take");
    }
    if *v.name == SecretRef::path() && !v.value.starts_with(['/', '?']) {
        return refused("starts with / or ?");
    }
    Ok(())
}

// ------------------------------------------------------------------------------------- at a start

/// A server with every value named by the variable it travels in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GivenServer {
    pub def: McpServerDef,
    vars: BTreeMap<SecretRef, String>,
    args: Vec<String>,
    /// The variables of every server given with it. A program inherits the whole environment of the
    /// agent that starts it, so each is emptied in its own: it gets what its definition names.
    others: Vec<String>,
}

/// A reference to a variable, as an agent program writes it.
pub type Reference = fn(&str) -> String;

impl GivenServer {
    pub fn url(&self, reference: Reference) -> String {
        let path = self.vars.get(&SecretRef::path());
        let mut url = self.def.address.clone().unwrap_or_default();
        url.extend(path.map(|var| reference(var)));
        url
    }

    pub fn args(&self, reference: Reference) -> Vec<String> {
        self.args.iter().map(|var| reference(var)).collect()
    }

    pub fn headers(&self, reference: Reference) -> BTreeMap<String, String> {
        let of = |(name, var): (&SecretRef, &String)| {
            Some((name.of_header()?.to_string(), reference(var)))
        };
        self.vars.iter().filter_map(of).collect()
    }

    pub fn env(&self, reference: Reference) -> BTreeMap<String, String> {
        let of =
            |(name, var): (&SecretRef, &String)| Some((name.of_env()?.to_string(), reference(var)));
        let emptied = self.others.iter().map(|var| (var.clone(), String::new()));
        self.vars.iter().filter_map(of).chain(emptied).collect()
    }

    pub fn client_secret(&self, reference: Reference) -> Option<String> {
        self.vars
            .get(&SecretRef::client_secret())
            .map(|var| reference(var))
    }
}

/// The servers a chat starts with. The values are in `env` and nowhere else.
#[derive(Default)]
pub struct Given {
    pub servers: Vec<GivenServer>,
    pub env: Vec<(String, String)>,
}

/// How a process of a backend is handed its servers: a file, and the arguments that name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServersLaunch {
    pub text: String,
    pub args: Vec<String>,
}

/// The variable of a value: of its name and of where it goes, so a file and an environment of two
/// different lists never pair a value with another server.
fn var_of(def: &McpServerDef, value: &SecretRef) -> String {
    let (to, name) = (def.address.as_ref().or(def.command.as_ref()), &def.name);
    let of = format!("{name}\0{to:?}\0{}", value.as_str());
    let hash = crate::hash::sha256_hex(of.as_bytes());
    format!("{VAR_PREFIX}{}", hash[..16].to_ascii_uppercase())
}

/// Where a server's list and values are.
pub struct Store<'a> {
    pub data_dir: PathBuf,
    pub secrets: &'a PluginSecrets,
    pub identity: Option<SpawnIdentity>,
}

impl<'a> Store<'a> {
    /// `None` where there is no data folder or no store.
    pub fn of(host: &'a dyn crate::features::Host) -> Option<Self> {
        Some(Self {
            data_dir: host.app_data_dir()?,
            secrets: host.secrets()?,
            identity: host.spawn_identity(),
        })
    }

    /// Why `def` cannot run here, if it cannot. Blocking: it may ask the login shell for the path.
    pub fn unavailable(&self, backend: &str, def: &McpServerDef) -> Option<String> {
        if let Some(command) = &def.command {
            let env = super::env::current_with(self.identity.as_ref(), &[], None);
            let path = env.iter().find(|(k, _)| k == "PATH");
            let dirs: Vec<PathBuf> = path
                .map(|(_, v)| std::env::split_paths(v).collect())
                .unwrap_or_default();
            if !matches!(crate::plugin_env::which_in(command, &dirs), Ok(Some(_))) {
                return Some("Not on this server".into());
            }
        }
        match stored(self.secrets, backend, def) {
            Err(_) => Some("Its secrets could not be read".into()),
            Ok(has) => {
                let missing = def.values.iter().find(|v| !has.contains(v))?;
                Some(format!("Missing {}", missing.label()))
            }
        }
    }

    /// What a start of `backend` gets now: the servers that are `on` and can run here. One that is off
    /// is left out, as it would start whatever its tools are allowed. Blocking.
    pub fn given(&self, backend: &str, on: &dyn Fn(&str) -> bool) -> Given {
        let servers = match list(&self.data_dir, backend) {
            Ok(servers) => servers,
            Err(why) => {
                log::warn!(target: "agent", "agent: no MCP servers for this start: {why}");
                return Given::default();
            }
        };
        let mut out = Given::default();
        let mut left_out = 0;
        for def in servers.into_iter().filter(|d| on(&d.name)) {
            let whole = self.unavailable(backend, &def).is_none();
            match whole.then(|| self.with_values(backend, def)).flatten() {
                Some((server, env)) => {
                    out.servers.push(server);
                    out.env.extend(env);
                }
                None => left_out += 1,
            }
        }
        let vars: Vec<String> = out.env.iter().map(|(var, _)| var.clone()).collect();
        for server in &mut out.servers {
            if server.def.transport == McpTransport::Stdio {
                server.others.clone_from(&vars);
            }
        }
        if left_out > 0 {
            log::info!(target: "agent", "agent: {left_out} MCP servers cannot run here");
        }
        out
    }

    fn with_values(
        &self,
        backend: &str,
        def: McpServerDef,
    ) -> Option<(GivenServer, Vec<(String, String)>)> {
        let (mut vars, mut args, mut env) = (BTreeMap::new(), Vec::new(), Vec::new());
        for name in &def.values {
            let key = store_key(backend, &def.name, name);
            let value = self.secrets.feature_get(&key).ok().flatten()?;
            let var = var_of(&def, name);
            if *name == SecretRef::args() {
                // one variable each, so an argument with a space in it stays one
                let list: Vec<String> = serde_json::from_str(&value).ok()?;
                for (n, arg) in list.into_iter().enumerate() {
                    args.push(format!("{var}_{n}"));
                    env.push((format!("{var}_{n}"), arg));
                }
            } else {
                env.push((var.clone(), value));
                vars.insert(name.clone(), var);
            }
        }
        let others = Vec::new();
        Some((
            GivenServer {
                def,
                vars,
                args,
                others,
            },
            env,
        ))
    }
}

#[cfg(test)]
#[path = "mcp_servers_tests.rs"]
pub(crate) mod tests;
