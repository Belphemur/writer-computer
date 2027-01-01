//! The MCP servers a Writer server has from the desktop that set it up (ADR 2026-12-31 "Give a
//! server the desktop's MCP servers"). Tauri-free; names no backend.
//!
//! - [`McpServerDef`]: one server as the desktop's own agent program has it. A value that can be a
//!   secret is never a field of it, only its name ([`SecretRef`]): a header, a variable, the
//!   arguments, the path and query of an address (a key is often in one of those two) and an OAuth
//!   client's secret. So is an OAuth client's id where the desktop's program does not say it.
//! - [`ReadServer`]: what a backend read of the desktop's own (`BackendOps::mcp_definitions`), with
//!   the values it could see beside the definition.
//! - The server's list, `<data dir>/mcp-servers.json`, and its one writer, [`replace`]. The values are
//!   in the server's secret store, under a name made here ([`store_key`]) of the server and of where
//!   the value goes: a list and values of two different times never pair a key with another address.
//! - [`given`]: what a chat is started with. A definition is rendered by the backend's adapter
//!   (`ToolsAdapter::launch_servers`) with references to variables, and the values go in the
//!   environment of the one child.
//!
//! Nothing here logs a name of a server or what it points at: counts only.

use super::mcp_wiring::{server_key, ToolsAdapter};
use crate::cli::mcp::SERVER_NAME;
use crate::plugin_secrets::{NotReplaced, PluginSecrets, SecretValues, MAX_SECRET_BYTES};
use crate::spawn_identity::SpawnIdentity;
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
/// The start of every variable a value travels in to its server, and of no other variable of Writer's.
pub const VAR_PREFIX: &str = "WRITER_MCP_VALUE_";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    Http,
    Sse,
    Stdio,
}

/// The name of one value of a server that can be a secret: `header.<name>`, `env.<name>`, `args`,
/// `path`, `client-secret` or `client-id` (only where the program does not say it). The same text on the wire, in the list and at the end of the name it is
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
const CLIENT_ID: &str = "client-id";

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

    pub fn client_id() -> Self {
        Self(CLIENT_ID.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn of_header(&self) -> Option<&str> {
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
            CLIENT_ID => "the client id",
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
            None => [ARGS, PATH, CLIENT_SECRET, CLIENT_ID].contains(&text.as_str()),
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
    /// The version of the protocol its agent must speak with it, where the agent has such a setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Is it on, where it was read? On the server the backend's own switches say so, set from this.
    pub enabled: bool,
}

/// The starts of what an agent program replaces by a variable or a file (`ToolsAdapter::reference_marks`).
pub type Marks = &'static [&'static str];

/// Text that the agent's program would replace: refused in everything a definition or a value says, so
/// that nothing but Writer's own references is filled in.
fn has_reference(marks: Marks, text: &str) -> bool {
    marks.iter().any(|mark| text.contains(mark))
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
            protocol: None,
            enabled: true,
        }
    }

    /// Can its agent sign in to it at all?
    pub fn takes_sign_in(&self) -> bool {
        self.transport != McpTransport::Stdio && !self.oauth.as_ref().is_some_and(|o| o.off)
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

    /// Can it be given to an agent of `marks` as it is? The sentence says what is wrong with it.
    pub fn check(&self, marks: Marks) -> Result<(), String> {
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
            self.protocol.as_ref(),
        ];
        if texts.into_iter().flatten().any(|t| has_reference(marks, t)) {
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
    if host.contains(['$', '{', '}']) {
        return refused("its address is not a web address");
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
    /// By [`SecretRef`], a value it says in a way that can be read wrong. It is hidden as well, until
    /// the person looked at it.
    pub guesses: SecretValues,
    /// Why it cannot be given to a server.
    pub not_sent: Option<String>,
    marks: Marks,
}

impl ReadServer {
    pub fn new(def: McpServerDef, marks: Marks) -> Self {
        Self {
            def,
            marks,
            values: SecretValues::default(),
            guesses: SecretValues::default(),
            not_sent: None,
        }
    }

    /// `why` can be a sentence of [`McpServerDef::check`], which starts with the name.
    pub fn refused(name: &str, transport: McpTransport, why: impl Into<String>) -> Self {
        let mut server = Self::new(McpServerDef::named(name, transport), &[]);
        server.refuse(&why.into());
        server
    }

    /// The definition needs `name`; `value` is kept beside it, unless the backend hides it or it is
    /// itself a reference to something of this machine.
    pub fn add(&mut self, name: SecretRef, value: Option<&str>) {
        if let Some(value) = value.filter(|v| !has_reference(self.marks, v)) {
            self.values.0.insert(name.0.clone(), value.to_string());
        }
        self.def.values.push(name);
    }

    /// The whole of an address, or why it cannot be used.
    pub fn add_url(&mut self, url: &str) -> Result<(), String> {
        if has_reference(self.marks, url) {
            return Err("its address uses a variable".into());
        }
        let (address, path) = split_url(url)?;
        self.def.address = Some(address);
        if let Some(path) = path {
            self.add(SecretRef::path(), Some(&path));
        }
        Ok(())
    }

    /// The arguments, or why they cannot be used. `exact`: each is known to be one argument; otherwise
    /// they are a guess.
    pub fn add_args(&mut self, args: &[String], exact: bool) -> Result<(), String> {
        if args.iter().any(|a| has_reference(self.marks, a)) {
            return Err("its arguments use a variable".into());
        }
        if args.is_empty() {
            return Ok(());
        }
        let list = serde_json::json!(args).to_string();
        self.add(SecretRef::args(), exact.then_some(&list));
        if !exact {
            self.guesses.0.insert(ARGS.into(), list);
        }
        Ok(())
    }

    pub fn check(&self) -> Result<(), String> {
        self.def.check(self.marks)
    }

    /// It cannot go after all, with nothing of its values left here.
    pub fn refuse(&mut self, why: &str) {
        let bare = why.strip_prefix(&format!("{}: ", self.def.name));
        self.not_sent = Some(bare.unwrap_or(why).to_string());
        self.def.values.clear();
        self.values = SecretValues::default();
        self.guesses = SecretValues::default();
    }

    /// Every value read or guessed that `tools` cannot take refuses the whole server: the others of a
    /// list still go.
    pub fn check_values(&mut self, tools: &dyn ToolsAdapter) {
        let mut read = self.values.0.iter().chain(&self.guesses.0);
        let wrong = read.find_map(|(name, value)| {
            let sent = SentValue {
                server: &self.def.name,
                name: &SecretRef(name.clone()),
                value,
            };
            check_value(&sent, tools).err()
        });
        if let Some(why) = wrong {
            self.refuse(&why);
        }
    }

    /// The value of a hidden `name`, which the person typed.
    pub fn type_in(&mut self, name: &SecretRef, value: &str) {
        self.values.0.insert(name.0.clone(), value.to_string());
    }

    /// Forgets a value that was typed: it is where it was typed for.
    pub fn forget(&mut self, name: &SecretRef) {
        self.values.0.remove(name.as_str());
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

/// The servers `backend` was given; `None` when the list is damaged.
pub fn list(data_dir: &Path, backend: &str) -> Result<Option<Vec<McpServerDef>>, String> {
    let of_it = |mut doc: Doc| doc.servers.remove(backend).unwrap_or_default();
    Ok(read(data_dir)?.map(of_it))
}

/// Where the values of `backend`'s servers are in the store.
fn store_prefix(backend: &str) -> String {
    format!("features.mcp.{backend}.")
}

/// Where `value` of `def` goes, in short: the address or the program, and for a client's secret the
/// client it is of too. It keeps a list and a store that were not written together apart; who may keep a
/// value is decided on the whole address ([`replace`]), never on this.
fn destination(def: &McpServerDef, value: &SecretRef) -> String {
    let to = def.address.as_ref().or(def.command.as_ref());
    let oauth = def.oauth.as_ref().filter(|_| value.0 == CLIENT_SECRET);
    let client = oauth.map(|o| (&o.client_id, &o.metadata_url));
    let of = format!("{:?}\0{to:?}\0{client:?}", def.transport);
    crate::hash::sha256_hex(of.as_bytes())[..16].to_string()
}

/// Where a value of `def` is in the store. No part but the last can have a dot in it.
fn store_key(backend: &str, def: &McpServerDef, value: &SecretRef) -> String {
    format!(
        "{}{}.{}.{}",
        store_prefix(backend),
        server_key(&def.name),
        destination(def, value),
        value.as_str()
    )
}

/// The names of `def`'s values that the store has.
pub fn stored(
    secrets: &PluginSecrets,
    backend: &str,
    def: &McpServerDef,
) -> Result<Vec<SecretRef>, String> {
    let key = |v: &SecretRef| store_key(backend, def, v);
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
/// another address or program than the one it was given for. `ready` runs once all of it is known to be
/// good and before anything is written; `wanted` is asked last, right before the write, with the store
/// locked. One call at a time: the caller sees to it.
pub fn replace(
    data_dir: &Path,
    secrets: &PluginSecrets,
    (backend, tools): (&str, &dyn ToolsAdapter),
    servers: &[McpServerDef],
    sent: &[SentValue<'_>],
    ready: &dyn Fn() -> bool,
    wanted: &dyn Fn() -> bool,
) -> Result<(), Refused> {
    let by_key = check_all(servers, tools.reference_marks()).map_err(Refused::Sent)?;
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    for v in sent {
        let declared = by_key
            .get(&server_key(v.server))
            .filter(|def| def.name == v.server && def.values.contains(v.name));
        let Some(def) = declared else {
            return Err(Refused::Sent(
                "a value is for a server that is not in the list".into(),
            ));
        };
        check_value(v, tools).map_err(Refused::Sent)?;
        let key = store_key(backend, def, v.name);
        if values.insert(key, v.value.to_string()).is_some() {
            return Err(Refused::Sent(format!("{}: a value is twice", v.server)));
        }
    }
    // a damaged list has nothing to keep a value for, and is replaced
    let mut doc = read(data_dir).map_err(Refused::Store)?.unwrap_or_default();
    let had = doc.servers.remove(backend).unwrap_or_default();
    for def in servers {
        let before = had.iter().find(|d| d.name == def.name);
        let missing = |v: &&SecretRef| !values.contains_key(&store_key(backend, def, v));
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
                .feature_get(&store_key(backend, def, v))
                .map_err(Refused::Store)
        };
        // the rest of where a value goes: the path of an address, the arguments of a program
        for place in [SecretRef::path(), SecretRef::args()] {
            let sent = values.get(&store_key(backend, def, &place));
            let goes_on = missing.contains(&&place);
            if !goes_on && of_store(&place)?.as_ref() != sent {
                return Err(ask());
            }
        }
        let mut kept = Vec::new();
        for v in &missing {
            let value = of_store(v)?.ok_or_else(ask)?;
            kept.push((store_key(backend, def, v), value));
        }
        values.extend(kept);
    }
    if !ready() {
        return Err(Refused::GivenUp);
    }
    let (count, secret_count) = (servers.len(), values.len());
    let (prefix, values) = (store_prefix(backend), SecretValues(values));
    // The values first, then the list, then the old values go. Until the list is there the old one
    // starts, so what it has for another place than any of the new servers stays; what it has for the
    // same place is the new server's now, whole, and a value that one does not have is gone with it.
    let places = |defs: &[McpServerDef]| -> BTreeSet<String> {
        let of = |def: &McpServerDef| {
            let values = def.values.iter();
            let keys = values.map(|v| store_key(backend, def, v));
            keys.collect::<Vec<_>>()
        };
        let keys = defs.iter().flat_map(of);
        keys.map(|key| place_of(&prefix, &key).to_string())
            .collect()
    };
    let (old, new) = (places(&had), places(servers));
    let keep = |key: &str| {
        let place = place_of(&prefix, key);
        old.contains(place) && !new.contains(place)
    };
    match secrets.feature_replace(&prefix, &values, &keep, wanted) {
        Ok(true) => {}
        Ok(false) => return Err(Refused::GivenUp),
        Err(NotReplaced::Given(why)) => return Err(Refused::Sent(why)),
        Err(NotReplaced::Store(why)) => return Err(Refused::Store(why)),
    }
    doc.version = FILE_VERSION;
    if !servers.is_empty() {
        doc.servers.insert(backend.to_string(), servers.to_vec());
    }
    let text = serde_json::to_vec_pretty(&doc)
        .map_err(|_| Refused::Store("the MCP servers could not be written".into()))?;
    crate::plugins::write_atomic_private(data_dir, FILE, &text, 0o600)
        .map_err(|_| Refused::Store("the MCP servers could not be written".into()))?;
    // no list names them: a store that fails here keeps them unread until the next change
    if secrets
        .feature_replace(&prefix, &values, &|_| false, &|| true)
        .is_err()
    {
        log::warn!(target: "agent", "the values of replaced mcp servers could not be removed");
    }
    log::info!(target: "agent", "mcp servers replaced (servers={count}, values={secret_count})");
    Ok(())
}

/// The server and the destination in a [`store_key`].
fn place_of<'k>(prefix: &str, key: &'k str) -> &'k str {
    let rest = key.strip_prefix(prefix).unwrap_or(key);
    let mut dots = rest.match_indices('.');
    dots.nth(1).map_or(rest, |(at, _)| &rest[..at])
}

/// Every definition by its key: two of one key are one server to every agent program.
fn check_all(
    servers: &[McpServerDef],
    marks: Marks,
) -> Result<BTreeMap<String, &McpServerDef>, String> {
    if servers.len() > MAX_SERVERS {
        return Err(format!("at most {MAX_SERVERS} servers"));
    }
    let mut by_key = BTreeMap::new();
    for def in servers {
        def.check(marks)?;
        if by_key.insert(server_key(&def.name), def).is_some() {
            return Err(format!("{}: another server has this name", def.name));
        }
    }
    Ok(by_key)
}

/// Can the value be given to an agent as it is? The sentence never has the value.
pub fn check_value(v: &SentValue<'_>, tools: &dyn ToolsAdapter) -> Result<(), String> {
    let refused = |why: &str| Err(format!("{}: {} {why}", v.server, v.name.label()));
    let args = (*v.name == SecretRef::args())
        .then(|| serde_json::from_str::<Vec<String>>(v.value).unwrap_or_default());
    if args.as_ref().is_some_and(Vec::is_empty) {
        return refused(r#"must be a list: ["-y", "two words"]"#);
    }
    let parts = args.unwrap_or_else(|| vec![v.value.to_string()]);
    // a variable can be there to be empty; nothing else can
    if v.value.is_empty() && v.name.of_env().is_none() {
        return refused("is empty");
    }
    if v.value.len() > MAX_SECRET_BYTES {
        return refused("is too long");
    }
    let marks = tools.reference_marks();
    if parts.iter().any(|p| has_reference(marks, p)) {
        return refused("uses a variable");
    }
    let of_header = v.name.fits(McpTransport::Http);
    let broken = |p: &String| p.contains('\0') || (of_header && p.chars().any(char::is_control));
    if parts.iter().any(|p| broken(p) || !tools.takes_value(p)) {
        return refused("has a character this agent cannot take");
    }
    if *v.name == SecretRef::path() && !v.value.starts_with(['/', '?']) {
        return refused("must start with / or ?");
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
    /// What is emptied in its environment. A program inherits the whole environment of the agent that
    /// starts it: the values of every server given with it, and the agent's own keys. It gets what its
    /// definition names, which can be one of those, and can be empty too.
    emptied: Vec<String>,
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
        let emptied = self.emptied.iter().map(|var| (var.clone(), String::new()));
        emptied.chain(self.vars.iter().filter_map(of)).collect()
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
    let of = format!(
        "{}\0{}\0{}",
        def.name,
        destination(def, value),
        value.as_str()
    );
    let hash = crate::hash::sha256_hex(of.as_bytes());
    format!("{VAR_PREFIX}{}", hash[..16].to_ascii_uppercase())
}

/// Does the path of an address look like one with a key in it: a query, or a part as long as a key?
fn has_key(path: &str) -> bool {
    path.contains('?') || path.split('/').any(|part| part.len() >= 20)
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

    /// Is the way into `def` a sign-in, as far as is known here? No agent program says it. A server that
    /// names a client has one; one with a key of its own, in a header or in its address, is taken to have
    /// none.
    pub fn has_sign_in(&self, backend: &str, def: &McpServerDef) -> bool {
        let client = [SecretRef::client_id(), SecretRef::client_secret()];
        let named = def.oauth.as_ref().is_some_and(|o| o.client_id.is_some());
        if !def.takes_sign_in() {
            return false;
        }
        if named || def.values.iter().any(|v| client.contains(v)) {
            return true;
        }
        let path = self
            .secrets
            .feature_get(&store_key(backend, def, &SecretRef::path()));
        let path = path.ok().flatten().unwrap_or_default();
        !def.values.iter().any(|v| v.of_header().is_some()) && !has_key(&path)
    }

    /// What a start of `backend` gets now: the servers that are `on` and can run here. One that is off
    /// is left out, as it would start whatever its tools are allowed. `private`: the variables of the
    /// agent's own process that no program of a server may see. Blocking.
    pub fn given(&self, backend: &str, on: &dyn Fn(&str) -> bool, private: &[String]) -> Given {
        let servers = list(&self.data_dir, backend);
        let servers = servers.and_then(|l| l.ok_or("their list is damaged".into()));
        let servers = match servers {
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
        let vars = out.env.iter().map(|(var, _)| var);
        let vars: Vec<String> = vars.chain(private).cloned().collect();
        for server in &mut out.servers {
            if server.def.transport == McpTransport::Stdio {
                server.emptied.extend_from_slice(&vars);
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
        mut def: McpServerDef,
    ) -> Option<(GivenServer, Vec<(String, String)>)> {
        let (mut vars, mut args, mut env) = (BTreeMap::new(), Vec::new(), Vec::new());
        let (mut emptied, mut client_id) = (Vec::new(), None);
        for name in &def.values {
            let key = store_key(backend, &def, name);
            let value = self.secrets.feature_get(&key).ok().flatten()?;
            let var = var_of(&def, name);
            if *name == SecretRef::client_id() {
                // it is no secret, and no program is known to fill a reference in there
                client_id = Some(value);
            } else if let (Some(own), true) = (name.of_env(), value.is_empty()) {
                emptied.push(own.to_string());
            } else if *name == SecretRef::args() {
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
        if client_id.is_some() {
            def.oauth.get_or_insert_default().client_id = client_id;
        }
        Some((
            GivenServer {
                def,
                vars,
                args,
                emptied,
            },
            env,
        ))
    }
}

#[cfg(test)]
#[path = "mcp_servers_tests.rs"]
pub(crate) mod tests;
