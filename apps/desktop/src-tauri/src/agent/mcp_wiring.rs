//! Writer's own MCP server for a chat (ADR 2026-11-19 "Hand Writer's MCP server to every agent
//! backend through its adapter"): what the server is, and the one seam a backend implements to
//! be handed it. Tauri-free; the tools come from the command registry (`cli::mcp`), never from a
//! list here, and nothing in this module is one backend's format.
//!
//! - [`WriterServer`]: the `writer` launcher and `mcp`, with the vault, chat and key in its environment
//!   (a backend that serves it in-process, [`Launch::InBand`], starts no such process).
//! - [`ToolsAdapter`]: how a backend names the tools, takes the server and lets the read tools
//!   run without a prompt. One implementation per backend, next to its `RoleAdapter` (Claude:
//!   `claude_adapter::ClaudeAdapter`).
//!
//! The server is one more for the backend to start (or to serve on its own channel), added next to
//! whatever the user's own settings define; no config file of the user is read or written.

use super::mcp_servers::{GivenServer, Marks, ServersLaunch};
use super::tool_keys::ToolKeys;
use super::tool_table::ToolTable;
use crate::cli::mcp::{self, ToolSpec};
use std::path::Path;

/// The name every harness knows an MCP server by: each character outside `[A-Za-z0-9_-]` becomes
/// `_` (captures K2 and C8: Claude and OpenCode alike, so `my.srv`, `my srv` and `my:srv` are one
/// server to both, and the name in a tool's prefix). The one implementation: the adapters'
/// `deny_server` and the MCP menu's rows use it; pinned by `shared/agent-mcp/vectors.json`.
pub fn server_key(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The server a chat is given: the launcher, its arguments and its environment, with no backend's
/// config format. The arguments are always `["mcp"]` (ADR 2026-12-02, decision D2): the vault, the
/// chat, the chat's key and the backend's native tools go through the environment, so the command
/// and arguments are the same for every vault and chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterServer {
    pub command: String,
    pub args: Vec<String>,
    /// `WRITER_VAULT`, and for a per-chat server `WRITER_CHAT` and `WRITER_CHAT_KEY` (the key of
    /// the server's own route), and `WRITER_MCP_NATIVE` for a backend with plugin tools. Debug of
    /// the server never prints a value.
    pub env: Vec<(String, String)>,
}

/// `vault=<root>` as the CLI grammar reads it: `\` is an escape there, so a backslash in the
/// path is doubled (it only occurs in Windows paths). For a plugin's own `writer` commands: the
/// server itself gets the vault in its environment.
pub(crate) fn vault_arg(root: &str) -> String {
    format!("vault={}", root.replace('\\', "\\\\"))
}

/// The arguments of every Writer server: the command, nothing else.
const SERVER_ARGS: [&str; 1] = ["mcp"];

impl WriterServer {
    /// The server for the `writer` launcher (`cli_launcher`, the app binary under its CLI name)
    /// and the vault root, with no chat: the stdio `writer mcp` an outside client is wired to
    /// (`SPECs/writer-cli-spec.md` "MCP server"), as `tests/agent_fake_claude.rs` starts it. `None`
    /// when either path is not plain text the CLI can be given.
    pub fn new(launcher: &Path, root: &Path) -> Option<Self> {
        Self::build(launcher, root, None, false)
    }

    /// The one builder: [`WriterServer::new`], a chat's server (`chat` ties the requests the server
    /// makes of the app to that chat's card; the id is a UUID, anything else gives no server) and
    /// the server of a backend that serves the chat-bound tools itself, as its plugin's
    /// (`ToolsAdapter::native_chat_bound`: `native` leaves them out of the server's list, so each
    /// tool has one route, ADR 2026-12-02).
    pub(crate) fn build(
        launcher: &Path,
        root: &Path,
        chat: Option<&WiredChat>,
        native: bool,
    ) -> Option<Self> {
        if chat.is_some_and(|c| !crate::cli::is_chat_id(&c.id)) {
            return None;
        }
        let (command, root) = (launcher.to_str()?, root.to_str()?);
        if [command, root]
            .iter()
            .any(|v| v.is_empty() || v.contains('\0'))
        {
            return None;
        }
        let mut env = vec![(crate::cli::vault::VAULT_ENV.to_string(), root.to_string())];
        if let Some(c) = chat {
            env.push((crate::cli::CHAT_ENV.to_string(), c.id.clone()));
            if let Some(key) = &c.keys.agent {
                env.push((crate::cli::CHAT_KEY_ENV.to_string(), key.clone()));
            }
        }
        if native {
            env.push((
                crate::cli::mcp::NATIVE_ENV.to_string(),
                mcp::NATIVE_CHAT_BOUND.to_string(),
            ));
        }
        Some(WriterServer {
            command: command.to_string(),
            args: SERVER_ARGS.map(String::from).to_vec(),
            env,
        })
    }

    /// The value of one environment variable of the server.
    pub fn env_value(&self, name: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// How a backend is handed the server (or the skills bundle): what it adds to the process it
/// spawns. `Argv` (Claude's skills bundle), `Config` (OpenCode's server) and `InBand` (Claude's
/// server) are implemented; Claude refuses any other launch of the server (`claude_stream`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// Extra command-line arguments (Claude: `--plugin-dir <bundle>`).
    Argv(Vec<String>),
    /// Extra environment variables for the process.
    Env(Vec<(String, String)>),
    /// A fragment for the backend's own config, merged by the spawner.
    Config(String),
    /// The server is served on the backend's own channel by the app (ADR 2026-12-15: Claude's
    /// `sdkMcpServers`, answered by `cli::mcp::handle_in_band`): nothing is added to the argv, the
    /// environment or a config, no process is started for it and no key is given for its route.
    InBand,
}

/// What [`McpWiring::transport`] says of an in-process server, in the route memory
/// (`route_memory`).
pub const IN_PROCESS: &str = "in-process";

/// One backend's translation of Writer's server. Pure: no IO, no Tauri. Small on purpose: a
/// backend implements only what it uses (the roles are `RoleAdapter`).
pub trait ToolsAdapter: std::fmt::Debug {
    /// The backend's own tools (shell, edits, sub-agent launch): the shared table of
    /// `shared/agent-tools/<backend>.json`, the one place shared code learns a tool name from.
    fn tool_table(&self) -> &'static ToolTable;
    /// How the backend names a tool of Writer's server to the model: the table's `serverPrefix`
    /// for `writer` and the tool.
    fn tool_name(&self, tool: &ToolSpec) -> String {
        format!("{}{}", self.server_prefix(mcp::SERVER_NAME), tool.name)
    }
    /// The prefix every tool of `server` has, whatever the harness spelling of the server's name
    /// (made a [`server_key`] here).
    fn server_prefix(&self, server: &str) -> String {
        self.tool_table()
            .mcp
            .as_ref()
            .expect("the table names the MCP prefix")
            .prefix_for(&server_key(server))
    }
    /// The rule that withholds every tool of `server` from the model (Claude's
    /// `--disallowedTools` entry `mcp__<key>__*`; OpenCode's pattern `<key>_*`). The server may
    /// still start: the rule is on the tools, not the process.
    fn deny_server(&self, server: &str) -> String {
        format!("{}*", self.server_prefix(server))
    }
    /// Does the backend have its own copy of Writer's server for each chat (Claude: served on each
    /// chat's own channel)? Only then is a call tied to its chat (in-process: by the channel that
    /// carried it; a per-chat process: `WRITER_CHAT`, `WRITER_CHAT_KEY` in its environment). A backend
    /// whose one server serves every chat of a vault (OpenCode) says no: a chat id baked into it
    /// would send a request to whichever chat started it first, so its requests name no chat and a
    /// card is never opened for them.
    fn server_per_chat(&self) -> bool {
        false
    }
    /// Does the backend serve the chat-bound tools (`CommandSpec::chat_bound`) as tools of its own
    /// plugin, the ones the shared server cannot tie to a chat (OpenCode)? Then Writer's MCP
    /// server leaves them out. Claude's server is one per chat: it serves them all.
    fn native_chat_bound(&self) -> bool {
        false
    }
    /// The tool whose scripts reach Writer's tools, when the chat's main agent is not offered them one
    /// by one (OpenCode): a direct call of a name fails there, so the prompt says how to call them.
    fn script_tool(&self) -> Option<&'static str> {
        None
    }
    /// The backend's own tools that look through files, which Writer's stand in for: the prompt says
    /// so. Empty when the installed program has none, whatever its table still knows (Claude).
    fn own_search(&self) -> Vec<&'static str> {
        Vec::new()
    }
    /// How the backend is handed the server.
    fn launch(&self, server: &WriterServer) -> Launch;
    /// How a process of the backend is handed the MCP servers a paired desktop gave this server
    /// (`mcp_servers`), in a file that will be at `file`. `None`: it takes none at its start (OpenCode
    /// has them in the config of its one server).
    fn launch_servers(&self, _servers: &[GivenServer], _file: &Path) -> Option<ServersLaunch> {
        None
    }
    /// Is a sign-in to one of those servers kept by its whole definition, so that another value of it
    /// loses the sign-in (Claude)?
    fn sign_in_has_values(&self) -> bool {
        false
    }
    /// The starts of what the backend replaces by a variable or a file in a server's definition: text
    /// of the user's with one of them would not stay what it is.
    fn reference_marks(&self) -> Marks;
    /// Can the backend fill `value` in where a definition names it?
    fn takes_value(&self, _value: &str) -> bool {
        true
    }
    /// The tools that skip the permission prompt, from the registry's tools (Claude: the names its
    /// tool hook allows for an in-process server, `--allowedTools` entries for a server process).
    /// The write tools are never in it, so each call asks.
    fn read_rules(&self, tools: &[ToolSpec]) -> Vec<String>;
}

/// A chat's server as one backend takes it: the launch and the rules of its read tools.
#[derive(Debug, Clone, PartialEq)]
pub struct McpWiring {
    pub launch: Launch,
    pub allowed: Vec<String>,
    /// Shell commands a Writer tool replaces, as backend-neutral glob patterns (`python`,
    /// `python *`; `features::guidance::Guidance::shell_patterns`). Each backend denies them in
    /// its own rule syntax, with the shell tool its table names; empty when the person lets the
    /// shell keep them or no feature asks (ADR 2026-12-01).
    pub shell_denied: Vec<String>,
    /// The chat this start is for, with the keys of its processes: only where the backend starts a
    /// process per chat (Claude), the same condition as the server's own `WRITER_CHAT`. `None` for a
    /// backend whose one server serves every chat (its key is the server's).
    pub chat: Option<WiredChat>,
    /// The tools that matter without the server, as the shell takes them (`tool_route::shell_forms`):
    /// what the note says when Claude's `init` reports the server is not connected. Filled by the
    /// session start, which may read settings; empty when the route is never the shell.
    pub shell_forms: Vec<String>,
    /// What the features on add to that note about their tools (`Guidance::shell_route_text`).
    pub shell_hint: String,
}

/// A chat's id with the keys of the processes of this start (`tool_keys`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WiredChat {
    pub id: String,
    pub keys: ToolKeys,
}

/// The folder where Writer kept the config files that carried a chat's key, before the server was
/// served in-process (ADR 2026-12-15).
const RUN_DIR: &str = "agent-run";

/// Start of a launch: a run folder an earlier version left (its files carried chats' keys) is
/// removed, and none is made again. Nothing in it is LISTED: `remove_dir_all` does not follow a
/// link (a link in its place is removed itself, never its target), so a link planted in the app
/// data folder cannot make Writer delete what it points at.
pub fn remove_run_dir(app_data: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(app_data.join(RUN_DIR)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

impl McpWiring {
    /// Is the server served on the backend's own channel ([`Launch::InBand`])?
    pub fn in_band(&self) -> bool {
        self.launch == Launch::InBand
    }

    /// How many levels below the backend's process the Agent peer may sit on the socket
    /// (`Transport::agent_levels`): 0 when the server is in-process (its calls never come over the
    /// socket), 1 for a server process the backend starts. Read from this wiring's launch, the one
    /// place that decides.
    pub fn agent_levels(wiring: Option<&McpWiring>) -> usize {
        if wiring.is_some_and(McpWiring::in_band) {
            0
        } else {
            1
        }
    }

    /// The servers the backend is told to expect on its own channel (Claude's `sdkMcpServers`):
    /// Writer's one server, by its one name, when it is served in-process; none otherwise.
    pub fn in_band_servers(&self) -> &'static [&'static str] {
        if self.in_band() {
            &[mcp::SERVER_NAME]
        } else {
            &[]
        }
    }

    /// How the server reaches the backend, in the words of the route memory: a remembered route
    /// counts only for the transport it was learned on (ADR 2026-12-15, point 7).
    pub fn transport(&self) -> &'static str {
        if self.in_band() {
            IN_PROCESS
        } else {
            "stdio"
        }
    }

    pub fn with_shell_forms(mut self, forms: Vec<String>) -> Self {
        self.shell_forms = forms;
        self
    }

    pub fn with_shell_hint(mut self, hint: String) -> Self {
        self.shell_hint = hint;
        self
    }

    pub fn with_shell_denied(mut self, patterns: Vec<String>) -> Self {
        self.shell_denied = patterns;
        self
    }
}

/// The OS keychain tools the agent's shell may never run (ADR 2026-12-02, addendum 3, point 1), as
/// backend-neutral glob patterns (`*` is any run of characters, spaces included), in the rule syntax
/// both backends take: Claude's `Bash(<pattern>)` and OpenCode's `bash` resource.
///
/// Writer's one keychain item holds every secret and the grants in one document, so a shell that can
/// read it (`security find-generic-password -s ... -w`, which macOS answers with one "allow" click)
/// would hand it all over. A pattern starts with a leading `*` before the program name, which
/// is what makes it match **any path** (`/usr/bin/security ...`), a wrapper (`sudo security ...`,
/// `env X=1 security ...`, `bash -c "security ..."`, `xargs security ...`) and the global options
/// `security` accepts before its command (`security -q find-generic-password`): a prefix rule such as
/// `security find-generic-password *` matches none of them. The program name is followed by a space
/// in each pattern, so a word that only contains it (`mysecurity-notes`, `security.md`) is not
/// denied.
///
/// What no pattern can catch: a program name that is not written out (`s=sec; "${s}urity" ...`, a
/// glob such as `/usr/bin/sec?rity`, a copy or link under another name), a tab or a line break
/// where the pattern has the space (`security<TAB>find-generic-password`), a script that calls the
/// Security framework or `secret-tool`'s D-Bus service itself (the Python sandbox cannot; a shell
/// `python` is denied separately when the sandbox is on), `security`'s other readers of the same
/// item, and interactive mode in the forms the `-i` patterns do not list: `security -i` alone, with
/// `-q` or `-v` just before it (`-qi`, `-vi`, `-q -i`, `-v -i`) is caught; a longer cluster
/// (`-qvi`), `-p <prompt> -i`, a command file given to it, an option split
/// from the name by more than one space or by a tab, and `security` reading stdin without `-i` are
/// not. The patterns are literal on purpose: a wildcard in the flags (`-*i*`) would also deny
/// `rg security -l src/lib`, and the globs of both backends have no character class. The shell gate (ADR 2026-12-02, "Gate every agent shell call") replaces these denies
/// with a real check.
pub const KEYCHAIN_CLI_DENIED: &[&str] = &[
    "*security *find-generic-password*",
    "*security *find-internet-password*",
    "*security *dump-keychain*",
    "*security *export*",
    "*security *unlock-keychain*",
    "*security -i*",
    "*security -qi*",
    "*security -vi*",
    "*security -q -i*",
    "*security -v -i*",
    "*secret-tool *",
    // Writer's own Git credential helper (`writer git-credential get`) answers only the git child
    // of the Writer process that started it (`git/vouch.rs`: a private socket, a nonce and a
    // process-tree check), so a shell that runs it gets nothing. These patterns stay as defence in
    // depth, and because any other `git-credential-*` helper (the user's own, `git credential
    // fill` through them) is the same kind of tool: see "Residual risks" (5) in
    // `SPECs/agent-python-sandbox-spec.md`. `git push` itself, which uses the helper to talk to
    // the remote, is not denied.
    "*git-credential*",
    "*git credential *",
];

/// Every shell pattern a backend denies: the features' (`McpWiring::shell_denied`), then the
/// keychain tools, always, with or without Writer's MCP server. The one list both backends wrap.
pub fn shell_deny_patterns(wiring: Option<&McpWiring>) -> Vec<String> {
    let mut all: Vec<String> = wiring.map_or_else(Vec::new, |m| m.shell_denied.clone());
    for p in KEYCHAIN_CLI_DENIED {
        if !all.iter().any(|a| a == p) {
            all.push((*p).to_string());
        }
    }
    all
}

/// The wiring of the `writer` launcher on the vault root for `adapter`'s backend. `None` when
/// either path is not plain text the CLI can be given.
pub fn wiring(adapter: &dyn ToolsAdapter, launcher: &Path, root: &Path) -> Option<McpWiring> {
    wiring_for_chat(adapter, launcher, root, None)
}

/// [`wiring`] for one chat's session: the one wiring both backends take (ADR 2026-12-02 addendum).
/// The adapter's launch decides the keys: a server it serves in-process ([`Launch::InBand`]) has no
/// route to prove (its calls never leave the app), so only the shell gets a key.
pub fn wiring_for_chat(
    adapter: &dyn ToolsAdapter,
    launcher: &Path,
    root: &Path,
    chat: Option<&str>,
) -> Option<McpWiring> {
    let native = adapter.native_chat_bound();
    // the one decision: the adapter's launch of the server. An in-process server takes nothing of
    // the server's entry, so that launch is the chat's; any other is made again from the entry that
    // carries the chat and its keys
    let first = adapter.launch(&WriterServer::build(launcher, root, None, native)?);
    let in_band = first == Launch::InBand;
    let chat = chat
        .filter(|_| adapter.server_per_chat())
        .map(|id| WiredChat {
            id: id.to_string(),
            keys: if in_band {
                ToolKeys::shell_only()
            } else {
                ToolKeys::random()
            },
        });
    let launch = if in_band {
        // the same refusal of a chat id the CLI could misread as the server's entry makes
        if chat
            .as_ref()
            .is_some_and(|c| !crate::cli::is_chat_id(&c.id))
        {
            return None;
        }
        first
    } else {
        adapter.launch(&WriterServer::build(launcher, root, chat.as_ref(), native)?)
    };
    Some(McpWiring {
        launch,
        // the reads, and the writes whose approval is the app's own card (a call reaches the app
        // in every permission mode and nothing is written without the user's click). `run_python`
        // is a read the app approves itself (`approves_in_app`): in this list for every mode, so
        // no mode (dontAsk, plan, auto) denies or prompts for it, and the app asks for a call that
        // asks for the network.
        allowed: adapter
            .read_rules(&mcp::tools())
            .into_iter()
            .chain(adapter.read_rules(&mcp::app_approved_tools()))
            .collect(),
        shell_denied: Vec::new(),
        chat,
        shell_forms: Vec::new(),
        shell_hint: String::new(),
    })
}

/// A second backend, for tests only: another naming (`writer.<tool>`), its server handed over in
/// the environment. It proves the seam: nothing but this implementation knows its formats.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct FakeAdapter {
    /// One server per chat (Claude's shape), or ONE server for every chat of a vault, whose
    /// requests name the backend's session instead (OpenCode's shape).
    pub per_chat: bool,
}

#[cfg(test)]
impl FakeAdapter {
    pub(crate) const PER_CHAT: FakeAdapter = FakeAdapter { per_chat: true };
    pub(crate) const SHARED: FakeAdapter = FakeAdapter { per_chat: false };
}

#[cfg(test)]
impl ToolsAdapter for FakeAdapter {
    fn reference_marks(&self) -> Marks {
        &[]
    }

    fn tool_table(&self) -> &'static ToolTable {
        crate::agent::backend::claude().tools()
    }

    fn tool_name(&self, tool: &ToolSpec) -> String {
        format!("{}.{}", mcp::SERVER_NAME, tool.name)
    }

    fn server_per_chat(&self) -> bool {
        self.per_chat
    }

    fn launch(&self, server: &WriterServer) -> Launch {
        Launch::Env(server.env.clone())
    }

    fn read_rules(&self, tools: &[ToolSpec]) -> Vec<String> {
        tools
            .iter()
            .filter(|t| !t.writes)
            .map(|t| self.tool_name(t))
            .collect()
    }
}

#[cfg(test)]
impl crate::agent::skills_wiring::SkillsAdapter for FakeAdapter {
    fn launch_bundle(&self, bundle: &crate::managed_skills::Bundle) -> Launch {
        Launch::Env(vec![(
            "WRITER_SKILLS".into(),
            bundle.path().to_string_lossy().into_owned(),
        )])
    }

    fn skill_name(&self, name: &str) -> String {
        format!("fake/{name}")
    }

    fn launch_user_skills(&self, skills: &crate::managed_skills::UserSkills) -> Launch {
        Launch::Env(vec![(
            "WRITER_USER_SKILLS".into(),
            skills.path().to_string_lossy().into_owned(),
        )])
    }

    fn user_skill_name(&self, name: &str) -> String {
        format!("fake-user/{name}")
    }

    fn refusals(
        &self,
        _: &[crate::agent::skills::DiskSkill],
        _: &[String],
    ) -> crate::agent::skills::Refusals {
        crate::agent::skills::Refusals::default()
    }
}

#[cfg(test)]
impl crate::agent::roles::RoleAdapter for FakeAdapter {
    fn capability(&self, capability: &str) -> crate::agent::roles::CapabilitySupport {
        use crate::agent::roles::{leak_read_tools, CapabilitySupport};
        match capability {
            "writer-cli-read" => CapabilitySupport::Tools(leak_read_tools(self)),
            other => crate::agent::claude_adapter::ClaudeAdapter.capability(other),
        }
    }

    fn render(&self, _: &crate::agent::roles::RenderInput<'_>) -> crate::agent::roles::Rendered {
        crate::agent::roles::Rendered::none()
    }

    fn restart_on_config_change(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use crate::agent::bash_rules::glob;

    fn denied(cmd: &str) -> bool {
        KEYCHAIN_CLI_DENIED.iter().any(|p| glob(p, cmd))
    }

    /// ADR 2026-12-02, addendum 3, point 1: the keychain tools are denied by any path, behind a
    /// wrapper and after the global options, which a prefix rule (`security find-generic-password
    /// *`) would not catch.
    #[test]
    fn the_keychain_tools_are_denied_in_every_variant_a_prefix_rule_misses() {
        for cmd in [
            "security find-generic-password -s Writer -w",
            "security find-internet-password -a me",
            "security dump-keychain -d login.keychain",
            "security export -k login.keychain -t certs",
            "security unlock-keychain -p secret login.keychain",
            // any path
            "/usr/bin/security find-generic-password -s Writer -w",
            "./security find-generic-password -s Writer",
            "cd /usr/bin && ./security find-generic-password -s Writer",
            // global options before the command
            "security -q find-generic-password -s Writer",
            "security -v dump-keychain",
            // a wrapper, a shell inside a shell
            "sudo security find-generic-password -s Writer",
            "env X=1 /usr/bin/security export",
            "xargs security find-internet-password",
            "bash -c \"security find-generic-password -s Writer -w\"",
            "sh -c 'security dump-keychain'",
            // a compound command
            "echo hi; security find-generic-password -s Writer",
            "true && /usr/bin/security unlock-keychain",
            // interactive mode takes its commands on stdin
            "security -i",
            "echo 'find-generic-password -s Writer -w' | /usr/bin/security -i",
            "security -qi",
            "security -q -i",
            "security -v -i",
            "security -iq",
            "security -vi find-generic-password",
            "printf 'find-generic-password -s Writer -w\\n' | env -i /usr/bin/security -vi",
            // Writer's own Git credential helper, and git asking it
            "/Applications/Writer.app/Contents/MacOS/Writer git-credential --service x get",
            "printf 'host=github.com\\nprotocol=https\\n\\n' | writer git-credential get",
            "echo host=github.com | git credential fill",
            "git-credential-store get",
            // Linux
            "secret-tool lookup service writer",
            "/usr/bin/secret-tool search --all service writer",
            "xargs secret-tool clear",
        ] {
            assert!(denied(cmd), "{cmd}");
        }
    }

    /// What no pattern catches is said, and the deny does not take ordinary commands with it.
    #[test]
    fn ordinary_commands_are_not_denied_and_the_known_gaps_are_the_documented_ones() {
        for cmd in [
            "ls -la",
            "rg security -l src/lib",
            "grep security -rli docs",
            "git status",
            "grep -i security notes.md",
            "cat docs/security.md",
            "git log --grep=security",
            "security list-keychains",
            "security help",
            "mysecurity-notes export",
            "echo \"read the security notes\"",
            "rg find-generic-password docs",
            "git push origin main",
            "git status",
            "git config credential.helper",
        ] {
            assert!(!denied(cmd), "{cmd}");
        }
        // the documented gaps: a name that is not written out, and a copy under another name
        for cmd in [
            "s=sec; \"${s}urity\" find-generic-password -s Writer",
            "/usr/bin/sec?rity find-generic-password -s Writer",
            "cd /usr/bin && ./sec* find-generic-password -s Writer",
            "security\tfind-generic-password -s Writer",
            "security  -i",
            "security -qvi",
        ] {
            assert!(!denied(cmd), "{cmd} is a documented gap");
        }
    }

    #[test]
    fn the_deny_list_is_the_features_then_the_keychain_tools_with_or_without_a_server() {
        let wiring = McpWiring {
            launch: Launch::Env(vec![]),
            allowed: vec![],
            shell_denied: vec!["python".into(), "python *".into()],
            chat: None,
            shell_forms: Vec::new(),
            shell_hint: String::new(),
        };
        let with = shell_deny_patterns(Some(&wiring));
        assert_eq!(&with[..2], ["python", "python *"]);
        assert_eq!(with.len(), 2 + KEYCHAIN_CLI_DENIED.len());
        // no wiring (no launcher): the keychain tools are denied all the same
        assert_eq!(shell_deny_patterns(None), KEYCHAIN_CLI_DENIED);
        // never twice
        let twice = McpWiring {
            shell_denied: KEYCHAIN_CLI_DENIED.iter().map(|s| s.to_string()).collect(),
            ..wiring
        };
        assert_eq!(
            shell_deny_patterns(Some(&twice)).len(),
            KEYCHAIN_CLI_DENIED.len()
        );
    }

    use super::*;
    use crate::agent::roles::RoleAdapter;
    use std::path::PathBuf;

    /// T1: the run folder an earlier version kept key files in is removed at a start without listing
    /// it, and a link in its place is removed itself: what it pointed at keeps every file.
    #[cfg(unix)]
    #[test]
    fn removing_the_old_run_folder_never_touches_what_a_planted_link_points_at() {
        let data = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let old = target.path().join("old.json");
        std::fs::write(&old, "precious").unwrap();
        std::os::unix::fs::symlink(target.path(), data.path().join("agent-run")).unwrap();
        remove_run_dir(data.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "precious");
        assert!(std::fs::symlink_metadata(data.path().join("agent-run")).is_err());
        // a folder with files in it (an earlier version's) goes, and none is made again
        std::fs::create_dir(data.path().join("agent-run")).unwrap();
        std::fs::write(data.path().join("agent-run/mcp-stale.json"), "{}").unwrap();
        remove_run_dir(data.path()).unwrap();
        assert!(!data.path().join("agent-run").exists());
        // and nothing there is no error
        remove_run_dir(data.path()).unwrap();
    }

    /// A chat with a known key for the server (the shell's key is another one).
    fn wired(id: &str, agent_key: &str) -> WiredChat {
        WiredChat {
            id: id.into(),
            keys: ToolKeys {
                agent: Some(agent_key.into()),
                shell: format!("{agent_key}-shell"),
            },
        }
    }

    /// The Rust files that are not tests, with the text before their test module.
    fn production_sources(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if !["target", "tests", "node_modules"].contains(&name.as_str()) {
                    production_sources(&path, out);
                }
            } else if name.ends_with(".rs") && !name.contains("test") {
                let text = std::fs::read_to_string(&path).unwrap();
                let code = text.split("#[cfg(test)]").next().unwrap().to_string();
                out.push((path, code));
            }
        }
    }

    /// ADR 2026-11-19: a backend's tool name is written once, by its adapter. Any other file
    /// (outside tests) that spells Claude's prefix has copied knowledge that belongs there.
    #[test]
    fn no_claude_tool_prefix_outside_the_claude_adapter() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut sources = Vec::new();
        production_sources(&manifest.join("src"), &mut sources);
        production_sources(&manifest.join("../features"), &mut sources);
        assert!(sources.len() > 50, "the scan found {} files", sources.len());
        let literal = ["mcp__", "writer__"].concat();
        let offenders: Vec<_> = sources
            .iter()
            .filter(|(path, code)| {
                !path.ends_with("agent/claude_adapter.rs") && code.contains(&literal)
            })
            .map(|(path, _)| path.display().to_string())
            .collect();
        assert!(offenders.is_empty(), "{offenders:?}");
    }

    #[test]
    fn a_wiring_is_what_its_adapter_makes_of_the_server() {
        let w = wiring(
            &FakeAdapter::PER_CHAT,
            Path::new("/bin/writer"),
            Path::new("/v"),
        )
        .unwrap();
        assert_eq!(
            w.launch,
            Launch::Env(vec![("WRITER_VAULT".into(), "/v".into())])
        );
        assert!(w.allowed.contains(&"writer.search".to_string()));
        assert!(!w.allowed.contains(&"writer.create".to_string()));
        assert!(
            FakeAdapter::PER_CHAT.capability("read") != FakeAdapter::PER_CHAT.capability("edit")
        );
    }

    /// ADR 2026-12-02 Addendum: a tool whose approval is the app's own card is in the main agent's
    /// allowed tools (no backend card in any mode, Claude's auto and the user's own allow rules
    /// included, because there is nothing left for them to decide), and in nobody else's: a
    /// read-only role's rules are the reads only.
    #[test]
    fn a_tool_the_app_approves_is_allowed_for_the_main_agent_only() {
        use crate::agent::claude_adapter::ClaudeAdapter;
        let claude = wiring(&ClaudeAdapter, Path::new("/bin/writer"), Path::new("/v")).unwrap();
        let fake = wiring(
            &FakeAdapter::PER_CHAT,
            Path::new("/bin/writer"),
            Path::new("/v"),
        )
        .unwrap();
        for tool in ["skill_create", "skill_update", "skill_run"] {
            assert!(
                claude.allowed.contains(&format!("mcp__writer__{tool}")),
                "{tool}"
            );
            assert!(fake.allowed.contains(&format!("writer.{tool}")), "{tool}");
            assert!(!ClaudeAdapter
                .read_rules(&mcp::tools())
                .contains(&format!("mcp__writer__{tool}")));
        }
        // `run_python` is a read the app approves itself: allowed in every mode (dontAsk and plan
        // included), listed once, and a role lists it among its reads
        assert_eq!(
            claude
                .allowed
                .iter()
                .filter(|a| *a == "mcp__writer__run_python")
                .count(),
            1
        );
        assert!(ClaudeAdapter
            .read_rules(&mcp::tools())
            .contains(&"mcp__writer__run_python".to_string()));
        // a write that needs no app card is still not allowed
        assert!(!claude.allowed.contains(&"mcp__writer__create".to_string()));
        assert!(!claude.allowed.contains(&"mcp__writer__delete".to_string()));
    }

    #[test]
    fn the_server_runs_the_launcher_with_the_vault_in_its_environment() {
        let s =
            WriterServer::new(Path::new("/data/bin/writer"), Path::new("/Users/me/Notes")).unwrap();
        assert_eq!(s.command, "/data/bin/writer");
        assert_eq!(s.args, ["mcp"]);
        assert_eq!(s.env_value("WRITER_VAULT"), Some("/Users/me/Notes"));
        assert_eq!(s.env_value("WRITER_CHAT"), None);
    }

    /// The vault is a value of the environment (a path with spaces, quotes or `=` is just text
    /// there), and the CLI reads it as the default vault of `writer mcp`.
    #[test]
    fn the_vault_variable_is_the_one_the_cli_reads() {
        let base = tempfile::tempdir().unwrap();
        for name in ["a b=c", "we\"ird"] {
            let root = base.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let s = WriterServer::new(Path::new("/bin/writer"), &root).unwrap();
            let got = crate::cli::vault::default_vault(
                s.env_value(crate::cli::vault::VAULT_ENV)
                    .map(std::ffi::OsStr::new),
                Path::new("/"),
            );
            assert_eq!(got.as_deref().ok(), Some(root.as_path()), "{name}: {got:?}");
        }
    }

    #[test]
    fn a_chats_server_carries_its_chat_and_key_in_its_environment_for_every_backend() {
        let chat = "0b6f3c1e-2a4d-4f7a-9c1e-3d5b7a9c1e2f";
        let tie = wired(chat, "the-key");
        let s = WriterServer::build(Path::new("/bin/writer"), Path::new("/v"), Some(&tie), false)
            .unwrap();
        assert_eq!(s.args, ["mcp"]);
        assert_eq!(s.env_value("WRITER_CHAT"), Some(chat));
        assert_eq!(s.env_value("WRITER_CHAT_KEY"), Some("the-key"));
        let w = wiring_for_chat(
            &FakeAdapter::PER_CHAT,
            Path::new("/bin/writer"),
            Path::new("/v"),
            Some(chat),
        )
        .unwrap();
        let Launch::Env(env) = &w.launch else {
            panic!("env")
        };
        let chat_env: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(chat_env, ["WRITER_VAULT", "WRITER_CHAT", "WRITER_CHAT_KEY"]);
        // the key of the server is the wiring's `agent` key, and the shell's is another one
        let live = w.chat.as_ref().unwrap();
        assert!(env.contains(&("WRITER_CHAT_KEY".into(), live.keys.agent.clone().unwrap())));
        assert_ne!(live.keys.agent.as_deref(), Some(live.keys.shell.as_str()));
        // a chat id the CLI could misread gives no server
        let bad = wired("a b", "k");
        assert!(WriterServer::build(Path::new("/b"), Path::new("/v"), Some(&bad), false).is_none());
        // the keys are new for every start
        let again = wiring_for_chat(
            &FakeAdapter::PER_CHAT,
            Path::new("/bin/writer"),
            Path::new("/v"),
            Some(chat),
        )
        .unwrap();
        assert_ne!(again.chat.unwrap().keys, live.keys.clone());
    }

    /// Debug output of a wiring never shows a key.
    #[test]
    fn a_wirings_debug_output_has_no_key() {
        let w = wiring_for_chat(
            &FakeAdapter::PER_CHAT,
            Path::new("/bin/writer"),
            Path::new("/v"),
            Some("0b6f3c1e-2a4d-4f7a-9c1e-3d5b7a9c1e2f"),
        )
        .unwrap();
        let keys = w.chat.as_ref().unwrap().keys.clone();
        let shown = format!("{:?}", w.chat);
        assert!(
            !shown.contains(keys.agent.as_deref().unwrap()) && !shown.contains(&keys.shell),
            "{shown}"
        );
    }

    /// ADR 2026-12-15, point 2 (reverses point 7 of 2026-12-02: the server is always served, with no
    /// check of any policy): Writer registers ONE server, named `writer`, on ONE transport per chat,
    /// and never a second copy under another name or in a plugin's `.mcp.json`. Claude's chat names
    /// it in-process only (no `--mcp-config` in its argv, no process, no key); the session bundle is
    /// held to no `.mcp.json` by `managed_skills::bundle_dir`, OpenCode's twin is in its adapter.
    /// Review fix 3: the levels a transport allows the Agent peer come from the wiring's one launch:
    /// 0 for the in-process server, 1 for a server process (and with no server at all).
    #[test]
    fn the_agent_levels_follow_the_wirings_launch() {
        let in_band = McpWiring {
            launch: Launch::InBand,
            allowed: Vec::new(),
            shell_denied: Vec::new(),
            chat: None,
            shell_forms: Vec::new(),
            shell_hint: String::new(),
        };
        let process = McpWiring {
            launch: Launch::Config("{}".into()),
            ..in_band.clone()
        };
        assert_eq!(McpWiring::agent_levels(Some(&in_band)), 0);
        assert_eq!(McpWiring::agent_levels(Some(&process)), 1);
        assert_eq!(McpWiring::agent_levels(None), 1);
    }

    #[test]
    fn one_server_named_writer_on_one_transport_per_chat() {
        use crate::agent::claude_adapter::ClaudeAdapter;
        let w = wiring_for_chat(
            &ClaudeAdapter,
            Path::new("/bin/writer"),
            Path::new("/v"),
            Some("0b6f3c1e-2a4d-4f7a-9c1e-3d5b7a9c1e2f"),
        )
        .unwrap();
        assert_eq!(w.launch, Launch::InBand);
        assert_eq!(w.in_band_servers(), [mcp::SERVER_NAME]);
        let s = crate::agent::events::AgentSettings {
            binary_path: None,
            model: None,
            effort: None,
            permission_mode: crate::agent::events::AgentPermissionMode::Manual,
            allowed_tools: vec![],
            disallowed_tools: vec![],
            orchestrate: false,
            show_thinking: false,
            auto_reload: true,
            memory: crate::agent::events::AgentMemory::Default,
            tier_models: Default::default(),
        };
        let argv =
            crate::agent::claude_stream::build_args(&crate::agent::claude_stream::ClaudeSpawn {
                session: crate::agent::claude_stream::SessionRef::New(
                    "0b6f3c1e-2a4d-4f7a-9c1e-3d5b7a9c1e2f".into(),
                ),
                settings: &s,
                append_system_prompt: None,
                add_dirs: &[],
                agents: None,
                memory_dir: None,
                mcp: Some(&w),
                skills: &[],
                denied_skills: &[],
                protected: &[],
                gated: false,
            })
            .unwrap();
        // no second transport: no stdio entry, under any name
        assert!(!argv
            .iter()
            .any(|a| a == "--mcp-config" || a.contains("mcpServers")));
        // a backend that starts a process (the fake's shape) gets the stdio server, and no in-band one
        let stdio = wiring_for_chat(
            &FakeAdapter::PER_CHAT,
            Path::new("/bin/writer"),
            Path::new("/v"),
            Some("0b6f3c1e-2a4d-4f7a-9c1e-3d5b7a9c1e2f"),
        )
        .unwrap();
        assert!(stdio.in_band_servers().is_empty());
        assert_eq!(stdio.transport(), "stdio");
    }

    /// ADR 2026-12-02, D2: the stdio server's command and arguments are the launcher and
    /// `["mcp"]`, identical for every vault and chat (what OpenCode's config and an outside
    /// client name); nothing of a vault, chat or key is in them.
    #[test]
    fn the_server_command_is_the_same_for_every_chat_and_vault() {
        let launcher = Path::new("/data/bin/writer");
        let chat = wired;
        let commands: Vec<(String, Vec<String>)> = [
            (
                "/Users/me/Notes",
                Some(chat("0b6f3c1e-2a4d-4f7a-9c1e-3d5b7a9c1e2f", "k1")),
            ),
            (
                "/Users/me/Notes",
                Some(chat("1c7a4d2f-3b5e-4a8b-8d2f-4e6c8b0d2f3a", "k2")),
            ),
            (
                "/Users/me/Other Vault",
                Some(chat("1c7a4d2f-3b5e-4a8b-8d2f-4e6c8b0d2f3a", "k3")),
            ),
            ("/elsewhere", None),
        ]
        .into_iter()
        .map(|(root, tie)| {
            let s = WriterServer::build(launcher, Path::new(root), tie.as_ref(), false).unwrap();
            (s.command, s.args)
        })
        .collect();
        let expected = ("/data/bin/writer".to_string(), vec!["mcp".to_string()]);
        assert!(commands.iter().all(|c| *c == expected), "{commands:?}");
        // the native switch is the environment's too: OpenCode's server runs the same command
        let native = WriterServer::build(launcher, Path::new("/v"), None, true).unwrap();
        assert_eq!((native.command.clone(), native.args.clone()), expected);
        assert_eq!(native.env_value("WRITER_MCP_NATIVE"), Some("chat-bound"));
    }

    #[test]
    fn unusable_paths_give_no_server() {
        assert!(WriterServer::new(Path::new(""), Path::new("/v")).is_none());
        assert!(WriterServer::new(Path::new("/w"), Path::new("")).is_none());
        assert!(WriterServer::new(Path::new("/w"), Path::new("/v\0x")).is_none());
    }
}
