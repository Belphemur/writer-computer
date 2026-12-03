//! Writer's own MCP server for a chat (ADR 2026-11-19 "Hand Writer's MCP server to every agent
//! backend through its adapter"): what the server is, and the one seam a backend implements to
//! be handed it. Tauri-free; the tools come from the command registry (`cli::mcp`), never from a
//! list here, and nothing in this module is one backend's format.
//!
//! - [`WriterServer`]: the `writer` launcher on the chat's vault (`vault=<root> mcp`).
//! - [`ToolsAdapter`]: how a backend names the tools, takes the server and lets the read tools
//!   run without a prompt. One implementation per backend, next to its `RoleAdapter` (Claude:
//!   `claude_adapter::ClaudeAdapter`).
//!
//! The server is one more for the backend to start, added next to whatever the user's own
//! settings define; no config file of the user is read or written.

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

/// The server a chat is given: the launcher and its arguments, with no backend's config format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterServer {
    pub command: String,
    pub args: Vec<String>,
}

/// `vault=<root>` as the CLI grammar reads it: `\` is an escape there, so a backslash in the
/// path is doubled (it only occurs in Windows paths).
fn vault_arg(root: &str) -> String {
    format!("vault={}", root.replace('\\', "\\\\"))
}

impl WriterServer {
    /// The server for the `writer` launcher (`cli_launcher`, the app binary under its CLI name)
    /// and the vault root. `None` when either path is not plain text the CLI can be given.
    pub fn new(launcher: &Path, root: &Path) -> Option<Self> {
        Self::for_chat(launcher, root, None)
    }

    /// The server of one chat: `mcp chat=<id>` ties the requests the server makes of the app (a
    /// request for a secret) to that chat's card. The id is a UUID; anything else gives no server.
    pub fn for_chat(launcher: &Path, root: &Path, chat: Option<&str>) -> Option<Self> {
        if chat.is_some_and(|c| !c.chars().all(|c| c.is_ascii_hexdigit() || c == '-')) {
            return None;
        }
        let (command, root) = (launcher.to_str()?, root.to_str()?);
        if [command, root]
            .iter()
            .any(|v| v.is_empty() || v.contains('\0'))
        {
            return None;
        }
        Some(WriterServer {
            command: command.to_string(),
            // `vault=` has to come first, then the command (the CLI's grammar)
            args: [vault_arg(root), "mcp".to_string()]
                .into_iter()
                .chain(chat.map(|c| format!("chat={c}")))
                .collect(),
        })
    }
}

/// How a backend is handed the server: what it adds to the process it spawns. Only `Argv` is
/// implemented (Claude); a backend that needs the others adds its consumer with its adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// Extra command-line arguments (Claude: `--mcp-config <json>`).
    Argv(Vec<String>),
    /// Extra environment variables for the process.
    Env(Vec<(String, String)>),
    /// A fragment for the backend's own config, merged by the spawner.
    Config(String),
}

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
    /// Does the backend start its own copy of Writer's server for each chat (Claude: one process per
    /// chat)? Only then can the server carry its chat's id (`mcp chat=<id>`). A backend whose one
    /// server serves every chat of a vault (OpenCode) says no: a chat id baked into it would send
    /// a request to whichever chat started it first, so its requests name no chat and a card is
    /// never opened for them.
    fn server_per_chat(&self) -> bool {
        false
    }
    /// How the backend is handed the server.
    fn launch(&self, server: &WriterServer) -> Launch;
    /// How the read tools skip the permission prompt, from the registry's tools (Claude:
    /// `--allowedTools` entries). The write tools are never in it, so each call asks.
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
}

impl McpWiring {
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
    // Writer's own Git credential helper prints the Git token to any caller without a prompt
    // (`writer git-credential get`), `git credential fill` runs it for the caller, and any other
    // `git-credential-*` helper is the same kind of tool. A stopgap: see "Residual risks" in
    // `SPECs/agent-python-sandbox-spec.md` and TODOS.md for the real fix. `git push` itself, which
    // uses the helper to talk to the remote, is not denied.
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
pub fn wiring_for_chat(
    adapter: &dyn ToolsAdapter,
    launcher: &Path,
    root: &Path,
    chat: Option<&str>,
) -> Option<McpWiring> {
    let server =
        WriterServer::for_chat(launcher, root, chat.filter(|_| adapter.server_per_chat()))?;
    Some(McpWiring {
        launch: adapter.launch(&server),
        // the reads, and the writes whose approval is the app's own card (a call reaches the app
        // in every permission mode and nothing is written without the user's click)
        allowed: adapter
            .read_rules(&mcp::tools())
            .into_iter()
            .chain(adapter.read_rules(&mcp::app_approved_tools()))
            .collect(),
        shell_denied: Vec::new(),
    })
}

/// A second backend, for tests only: another naming (`writer.<tool>`), its server handed over in
/// the environment. It proves the seam: nothing but this implementation knows its formats.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct FakeAdapter;

#[cfg(test)]
impl ToolsAdapter for FakeAdapter {
    fn tool_table(&self) -> &'static ToolTable {
        crate::agent::backend::claude().tools()
    }

    fn tool_name(&self, tool: &ToolSpec) -> String {
        format!("{}.{}", mcp::SERVER_NAME, tool.name)
    }

    fn server_per_chat(&self) -> bool {
        true
    }

    fn launch(&self, server: &WriterServer) -> Launch {
        Launch::Env(vec![("WRITER_MCP".into(), server.args.join(" "))])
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
    /// `*` is any run of characters, spaces included: the one wildcard both backends' rule
    /// syntaxes share (Claude's `Bash(a*b)`, OpenCode's bash resource glob).
    fn glob(pattern: &str, text: &str) -> bool {
        let parts: Vec<&str> = pattern.split('*').collect();
        let [first, middle @ .., last] = parts.as_slice() else {
            return pattern == text;
        };
        let Some(mut rest) = text.strip_prefix(first) else {
            return false;
        };
        for part in middle {
            match rest.find(part) {
                Some(i) => rest = &rest[i + part.len()..],
                None => return false,
            }
        }
        rest.ends_with(last)
    }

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
        let w = wiring(&FakeAdapter, Path::new("/bin/writer"), Path::new("/v")).unwrap();
        assert_eq!(
            w.launch,
            Launch::Env(vec![("WRITER_MCP".into(), "vault=/v mcp".into())])
        );
        assert!(w.allowed.contains(&"writer.search".to_string()));
        assert!(!w.allowed.contains(&"writer.create".to_string()));
        assert!(FakeAdapter.capability("read") != FakeAdapter.capability("edit"));
    }

    /// ADR 2026-12-02 Addendum: a tool whose approval is the app's own card is in the main agent's
    /// allowed tools (no backend card in any mode, Claude's auto and the user's own allow rules
    /// included, because there is nothing left for them to decide), and in nobody else's: a
    /// read-only role's rules are the reads only.
    #[test]
    fn a_tool_the_app_approves_is_allowed_for_the_main_agent_only() {
        use crate::agent::claude_adapter::ClaudeAdapter;
        let claude = wiring(&ClaudeAdapter, Path::new("/bin/writer"), Path::new("/v")).unwrap();
        let fake = wiring(&FakeAdapter, Path::new("/bin/writer"), Path::new("/v")).unwrap();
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
        // a write that needs no app card is still not allowed
        assert!(!claude.allowed.contains(&"mcp__writer__create".to_string()));
        assert!(!claude.allowed.contains(&"mcp__writer__delete".to_string()));
    }

    #[test]
    fn the_server_runs_the_launcher_on_the_vault() {
        let s =
            WriterServer::new(Path::new("/data/bin/writer"), Path::new("/Users/me/Notes")).unwrap();
        assert_eq!(s.command, "/data/bin/writer");
        assert_eq!(s.args, ["vault=/Users/me/Notes", "mcp"]);
    }

    #[test]
    fn the_vault_argument_survives_the_cli_grammar() {
        use crate::cli::args::parse;
        for root in ["/a b/c=d", "C:\\Users\\n\\Notes", "/we\"ird"] {
            let s = WriterServer::new(Path::new("/bin/writer"), Path::new(root)).unwrap();
            let inv = parse(&s.args).unwrap();
            assert_eq!(inv.vault.as_deref(), Some(root), "{root}");
            assert_eq!(inv.command, "mcp");
        }
    }

    #[test]
    fn a_chats_server_carries_its_chat_id_for_every_backend() {
        let chat = "0b6f3c1e-2a4d-4f7a-9c1e-3d5b7a9c1e2f";
        let s =
            WriterServer::for_chat(Path::new("/bin/writer"), Path::new("/v"), Some(chat)).unwrap();
        assert_eq!(s.args, ["vault=/v", "mcp", &format!("chat={chat}")]);
        let w = wiring_for_chat(
            &FakeAdapter,
            Path::new("/bin/writer"),
            Path::new("/v"),
            Some(chat),
        )
        .unwrap();
        assert_eq!(
            w.launch,
            Launch::Env(vec![(
                "WRITER_MCP".into(),
                format!("vault=/v mcp chat={chat}")
            )])
        );
        // a chat id the CLI grammar could misread gives no server
        assert!(WriterServer::for_chat(Path::new("/b"), Path::new("/v"), Some("a b")).is_none());
    }

    #[test]
    fn unusable_paths_give_no_server() {
        assert!(WriterServer::new(Path::new(""), Path::new("/v")).is_none());
        assert!(WriterServer::new(Path::new("/w"), Path::new("")).is_none());
        assert!(WriterServer::new(Path::new("/w"), Path::new("/v\0x")).is_none());
    }
}
