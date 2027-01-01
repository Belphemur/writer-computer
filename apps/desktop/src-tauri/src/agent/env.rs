//! The child's environment (spec 8): the app's environment minus anything secret-looking
//! (`plugin_env::secret_looking`, shared with the plugin host), except what the claude CLI itself
//! needs for sign-in and routing; `TERM=dumb`; PATH = the login-shell PATH first, then the app's,
//! then the user-installed `writer` shim's folder (`/usr/local/bin`; also `~/.local/bin` on Linux); the launcher directory of
//! `cli_launcher` (the `writer` command that always works) goes before all of them.
//! Writer's own secrets (the plugin keychain item) are never in the process environment, so
//! there is nothing of ours to leak; `WRITER_*` variables are dropped anyway.
//!
//! The child is started with `env_clear()` plus exactly this list.

use super::events::AgentMemory;
use crate::cli::vault::VAULT_ENV;
use crate::cli::{CHAT_ENV, CHAT_KEY_ENV};
use crate::features::scope::Spawner;
use crate::features::{HostKind, HOST_ENV};
use crate::platform::Os;
use crate::plugin_env::secret_looking;
use crate::settings_snapshot::SNAPSHOT_ENV;
use crate::spawn_identity::SpawnIdentity;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Secret-looking names the CLI needs: API-key / token auth, and the Bedrock / Vertex settings.
const EXACT: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLOUD_ML_REGION",
];
const PREFIXES: &[&str] = &["CLAUDE_CODE_", "AWS_", "GOOGLE_"];

fn cli_needs(name: &str) -> bool {
    EXACT.contains(&name) || PREFIXES.iter().any(|p| name.starts_with(p))
}

fn allowed(name: &str) -> bool {
    if name.is_empty() || name.contains(['=', '\0']) || name == "PATH" || name == "TERM" {
        return false;
    }
    if name.starts_with("WRITER_") {
        return false;
    }
    !secret_looking(name) || cli_needs(name)
}

/// Where "Install 'writer' Command Line Tool" puts the `writer` shim: `/usr/local/bin` on macOS
/// (the parent of `commands::shell_install::INSTALL_TARGET`), `~/.local/bin` on Linux (the parent
/// of `cli_install::user_target`, the one place that path is spelled). Appended last, so a login
/// shell that does not list it (fish without `path_helper`, a GUI launch) still lets the agent's
/// Bash run `writer`.
fn shim_dirs(os: Os, home: Option<&OsStr>) -> Vec<PathBuf> {
    let user = crate::cli_install::user_target(home)
        .and_then(|t| t.parent().map(Path::to_path_buf))
        .filter(|_| os == Os::Linux);
    std::iter::once(PathBuf::from("/usr/local/bin"))
        .chain(user)
        .collect()
}

/// `launcher` first (so a stale user-installed shim never wins), then the host identity's extra
/// dirs (`/data/agents/bin`, SPECs/server-mode-spec.md §5.3), then `login` entries, then `app`,
/// then the `shim` dirs: absolute and unique.
fn merge_path(
    launcher: Option<&Path>,
    extra: &[PathBuf],
    login: &str,
    app: &str,
    shim: Vec<PathBuf>,
) -> String {
    let mut seen = HashSet::new();
    let dirs: Vec<_> = launcher
        .map(Path::to_path_buf)
        .into_iter()
        .chain(extra.iter().cloned())
        .chain(std::env::split_paths(login))
        .chain(std::env::split_paths(app))
        .chain(shim)
        .filter(|d| d.is_absolute() && seen.insert(d.clone()))
        .collect();
    std::env::join_paths(dirs)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| app.to_string())
}

/// The environment of one spawn, sorted by name. Pure: callers pass the variables.
pub fn child_env(
    vars: impl Iterator<Item = (String, String)>,
    login_path: &str,
    launcher_dir: Option<&Path>,
) -> Vec<(String, String)> {
    child_env_on(Os::current(), vars, login_path, launcher_dir)
}

fn child_env_on(
    os: Os,
    vars: impl Iterator<Item = (String, String)>,
    login_path: &str,
    launcher_dir: Option<&Path>,
) -> Vec<(String, String)> {
    child_env_on_with(os, vars, login_path, launcher_dir, None, &[])
}

/// Does a variable lead to a server's secret store: its bus, `pass`, GnuPG?
fn leads_to_the_store(name: &str) -> bool {
    ["DBUS_", "GPG_", "PASSWORD_STORE_", "WRITER_PASS_"]
        .iter()
        .any(|p| name.starts_with(p))
        || ["GNUPGHOME", "XDG_RUNTIME_DIR"].contains(&name)
}

/// The one builder of a child's environment with the host spawn identity (HOME/XDG/config dirs
/// and extra PATH dirs) and the credentials injected through the host `CredentialsPort`. Injected
/// vars are an explicit parameter: never read from the process environment and never written to
/// it (SPECs/server-mode-spec.md §5.4).
pub fn child_env_with(
    identity: Option<&SpawnIdentity>,
    injected: &[(String, String)],
    login_path: &str,
    launcher_dir: Option<&Path>,
) -> Vec<(String, String)> {
    child_env_on_with(
        Os::current(),
        crate::host_env::vars_utf8().into_iter(),
        login_path,
        launcher_dir,
        identity,
        injected,
    )
}

fn child_env_on_with(
    os: Os,
    vars: impl Iterator<Item = (String, String)>,
    login_path: &str,
    launcher_dir: Option<&Path>,
    identity: Option<&SpawnIdentity>,
    injected: &[(String, String)],
) -> Vec<(String, String)> {
    let mut app_path = String::new();
    let mut home: Option<String> = None;
    let mut out: Vec<(String, String)> = Vec::new();
    let on_server = identity.is_some() || HostKind::running() == HostKind::Host;
    for (k, v) in vars {
        if v.contains('\0') {
            continue;
        }
        if k == "PATH" {
            app_path = v;
        } else {
            if k == "HOME" {
                home = Some(v.clone());
            }
            // the host's operator-exported CLI credentials (CLAUDE_CODE_* / ANTHROPIC_* and the
            // rest of the CLI's secret family) never reach a host child: the host's own secret
            // store supplies them only through `injected` (SPECs/server-mode-spec.md §5.4)
            let host_drops_cli_secret =
                identity.is_some() && (cli_needs(&k) || k.starts_with("ANTHROPIC_"));
            // nor where a server's secret store listens or lies (ADR 2026-12-31)
            let host_drops_store = on_server && leads_to_the_store(&k);
            if allowed(&k) && !host_drops_cli_secret && !host_drops_store {
                out.push((k, v));
            }
        }
    }
    if let Some(identity) = identity {
        for (k, v) in &identity.env {
            out.retain(|(name, _)| name != k);
            out.push((k.clone(), v.clone()));
            if k == "HOME" {
                home = Some(v.clone());
            }
        }
    }
    for (k, v) in injected {
        if k.is_empty() || k.contains(['=', '\0']) || v.contains('\0') {
            continue;
        }
        out.retain(|(name, _)| name != k);
        out.push((k.clone(), v.clone()));
    }
    let extra = identity.map(|i| i.extra_path.as_slice()).unwrap_or(&[]);
    let shim = shim_dirs(os, home.as_deref().map(OsStr::new));
    out.push((
        "PATH".into(),
        merge_path(launcher_dir, extra, login_path, &app_path, shim),
    ));
    out.push(("TERM".into(), "dumb".into()));
    out.sort();
    out
}

/// `env` with the vault root the child is started for, as [`VAULT_ENV`]: the one variable of
/// Writer's own the child gets, so `writer` in the agent's shell targets this vault from any
/// working directory (the CLI route when Writer's MCP server is blocked). Set here, never read
/// from the app's environment (`allowed` drops every `WRITER_*` name, a stale one included); both
/// backends call it where they build the child's environment. A child of a headless host is told so
/// too ([`HOST_ENV`]), with the copy of the host's settings it reads ([`SNAPSHOT_ENV`],
/// `host_settings`, the spawner's `settings_snapshot`): the `writer` it runs serves only what the
/// host serves, as the host is set, and nothing when the copy is missing.
pub fn with_vault(
    mut env: Vec<(String, String)>,
    root: &Path,
    host_settings: Option<&Path>,
) -> Vec<(String, String)> {
    env.retain(|(k, _)| ![VAULT_ENV, HOST_ENV, SNAPSHOT_ENV].contains(&k.as_str()));
    if let Some(root) = root.to_str().filter(|r| !r.contains('\0')) {
        env.push((VAULT_ENV.into(), root.into()));
    }
    if HostKind::running() == HostKind::Host {
        env.push((HOST_ENV.into(), "1".into()));
        if let Some(path) = host_settings.and_then(Path::to_str) {
            env.push((SNAPSHOT_ENV.into(), path.into()));
        }
    }
    env.sort();
    env
}

/// The environment of a chat's process that `spawner` starts for the vault `root`: [`current_with`]
/// its identity, and [`with_vault`] when `writer` is on the child's PATH (`launcher_dir`) or on a
/// headless host, where a `writer` the child finds elsewhere must know whose it is too.
pub fn for_chat(
    spawner: &Spawner,
    injected: &[(String, String)],
    launcher_dir: Option<&Path>,
    root: &Path,
) -> Vec<(String, String)> {
    let env = current_with(spawner.identity().as_deref(), injected, launcher_dir);
    if launcher_dir.is_some() || HostKind::running() == HostKind::Host {
        with_vault(env, root, spawner.settings_snapshot())
    } else {
        env
    }
}

/// `env` with the Writer chat the child is started for and its key, as [`CHAT_ENV`] and
/// [`CHAT_KEY_ENV`]: the agent's shell inherits them, so `writer` there is the chat's own call (the
/// shell route of the tools Writer's MCP server would serve, ADR 2026-12-02). `chat` is an id as
/// Writer makes them and `key` is not empty, or neither is set. The key is never logged.
pub fn with_chat_vars(
    mut env: Vec<(String, String)>,
    chat: &str,
    key: &str,
) -> Vec<(String, String)> {
    env.retain(|(k, _)| k != CHAT_ENV && k != CHAT_KEY_ENV);
    if crate::cli::is_chat_id(chat) && !key.is_empty() {
        env.push((CHAT_ENV.into(), chat.into()));
        env.push((CHAT_KEY_ENV.into(), key.into()));
        env.sort();
    }
    env
}

/// The CLI's own off-switch for auto memory: set for `agent.memory` = `off`, removed for `vault`.
pub const DISABLE_AUTO_MEMORY: &str = "CLAUDE_CODE_DISABLE_AUTO_MEMORY";

/// `env` as `agent.memory` wants it. The one place Writer touches the switch: `Off` sets it to 1
/// (replacing any value the app's environment carried); `Vault` removes it, so a value from the
/// user's shell cannot silently disable the memory the Writer block tells the agent about;
/// `Default` leaves it as the user has it.
pub fn with_memory_mode(
    mut env: Vec<(String, String)>,
    mode: AgentMemory,
) -> Vec<(String, String)> {
    match mode {
        AgentMemory::Default => {}
        AgentMemory::Vault => env.retain(|(k, _)| k != DISABLE_AUTO_MEMORY),
        AgentMemory::Off => {
            env.retain(|(k, _)| k != DISABLE_AUTO_MEMORY);
            env.push((DISABLE_AUTO_MEMORY.into(), "1".into()));
            env.sort();
        }
    }
    env
}

/// The running app's environment, with the user's login PATH (cached, blocks up to 10 s the
/// first time: call from a blocking thread).
pub fn current(launcher_dir: Option<&Path>) -> Vec<(String, String)> {
    child_env(
        crate::host_env::vars_utf8().into_iter(),
        &crate::plugin_env::login_path(),
        launcher_dir,
    )
}

/// [`current`] with the host spawn identity and explicitly injected credential variables (the
/// desktop passes `None` and `&[]`, unchanged).
pub fn current_with(
    identity: Option<&SpawnIdentity>,
    injected: &[(String, String)],
    launcher_dir: Option<&Path>,
) -> Vec<(String, String)> {
    child_env_with(
        identity,
        injected,
        &crate::plugin_env::login_path(),
        launcher_dir,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        child_env(
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())),
            "/login/bin:/usr/bin",
            None,
        )
    }

    fn names(e: &[(String, String)]) -> Vec<&str> {
        e.iter().map(|(k, _)| k.as_str()).collect()
    }

    #[test]
    fn drops_secrets_but_keeps_what_the_cli_needs() {
        let e = env(&[
            ("HOME", "/h"),
            ("LANG", "en_US.UTF-8"),
            ("GITHUB_TOKEN", "x"),
            ("MY_PASSWORD", "x"),
            ("SOME_SECRET_THING", "x"),
            ("OPENAI_API_KEY", "x"),
            ("ANTHROPIC_API_KEY", "k"),
            ("ANTHROPIC_AUTH_TOKEN", "t"),
            ("ANTHROPIC_BASE_URL", "https://x"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "o"),
            ("CLAUDE_CONFIG_DIR", "/c"),
            ("AWS_SECRET_ACCESS_KEY", "a"),
            ("AWS_REGION", "r"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/g"),
            ("HTTPS_PROXY", "p"),
            ("WRITER_E2E_EXTRA_PATH", "/e"),
            ("TERM", "xterm"),
        ]);
        let n = names(&e);
        for gone in [
            "GITHUB_TOKEN",
            "MY_PASSWORD",
            "SOME_SECRET_THING",
            "OPENAI_API_KEY",
            "WRITER_E2E_EXTRA_PATH",
        ] {
            assert!(!n.contains(&gone), "{gone} leaked");
        }
        for kept in [
            "HOME",
            "LANG",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CONFIG_DIR",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_REGION",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "HTTPS_PROXY",
        ] {
            assert!(n.contains(&kept), "{kept} missing");
        }
        assert_eq!(e.iter().find(|(k, _)| k == "TERM").unwrap().1, "dumb");
    }

    #[test]
    fn host_children_never_inherit_operator_exported_cli_credentials() {
        let identity = SpawnIdentity::for_host_data_dir(Path::new("/data/writer"));
        let vars = [
            ("HOME", "/operator/home"),
            ("LANG", "en_US.UTF-8"),
            ("PATH", "/usr/bin"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-operator-secret"),
            ("ANTHROPIC_API_KEY", "sk-ant-api-key"),
            ("ANTHROPIC_AUTH_TOKEN", "auth-token"),
            ("ANTHROPIC_BASE_URL", "https://proxy.example"),
            ("ANTHROPIC_CUSTOM_HEADERS", "x-api-key: secret"),
            ("CLOUD_ML_REGION", "us-east5"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/g"),
        ];
        let env = |identity: Option<&SpawnIdentity>, injected: &[(&str, &str)]| {
            let injected: Vec<(String, String)> = injected
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            child_env_on_with(
                Os::Linux,
                vars.iter().map(|(k, v)| (k.to_string(), v.to_string())),
                "/login/bin",
                None,
                identity,
                &injected,
            )
        };
        let host = env(Some(&identity), &[]);
        let n = names(&host);
        for dropped in [
            "CLAUDE_CODE_OAUTH_TOKEN",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_CUSTOM_HEADERS",
            "CLOUD_ML_REGION",
            "AWS_SECRET_ACCESS_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
        ] {
            assert!(!n.contains(&dropped), "{dropped} reached a host child");
        }
        // the identity's own variables and the plain process environment still pass
        assert_eq!(
            host.iter().find(|(k, _)| k == "HOME").unwrap().1,
            "/data/agents/home"
        );
        assert!(n.contains(&"LANG"));
        // the explicit injected list is the one way a credential reaches a host child
        let injected = env(
            Some(&identity),
            &[
                ("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-injected"),
                ("ANTHROPIC_BASE_URL", "https://injected.example"),
            ],
        );
        assert_eq!(
            injected
                .iter()
                .find(|(k, _)| k == "CLAUDE_CODE_OAUTH_TOKEN")
                .unwrap()
                .1,
            "sk-ant-injected"
        );
        assert_eq!(
            injected
                .iter()
                .find(|(k, _)| k == "ANTHROPIC_BASE_URL")
                .unwrap()
                .1,
            "https://injected.example"
        );
        assert!(!names(&injected).contains(&"ANTHROPIC_API_KEY"));
        assert!(!names(&injected).contains(&"ANTHROPIC_CUSTOM_HEADERS"));
        // the desktop (no identity) keeps its process environment as before
        let desktop = env(None, &[]);
        assert_eq!(
            desktop
                .iter()
                .find(|(k, _)| k == "CLAUDE_CODE_OAUTH_TOKEN")
                .unwrap()
                .1,
            "sk-ant-operator-secret"
        );
        assert!(names(&desktop).contains(&"ANTHROPIC_API_KEY"));
    }

    #[test]
    fn memory_mode_owns_the_cli_switch() {
        let base = env(&[("HOME", "/h"), (DISABLE_AUTO_MEMORY, "1")]);
        let has =
            |e: &[(String, String)]| e.iter().find(|(k, _)| k == DISABLE_AUTO_MEMORY).cloned();
        let others = |e: &[(String, String)]| {
            e.iter()
                .filter(|(k, _)| k != DISABLE_AUTO_MEMORY)
                .cloned()
                .collect::<Vec<_>>()
        };
        // default: the user's env, untouched
        assert_eq!(with_memory_mode(base.clone(), AgentMemory::Default), base);
        // vault: a value from the user's shell is removed, the rest kept
        let vault = with_memory_mode(base.clone(), AgentMemory::Vault);
        assert!(has(&vault).is_none());
        assert_eq!(others(&vault), others(&base));
        // off: set to 1 exactly once, even over another value, and the list stays sorted
        let other_value = env(&[("HOME", "/h"), (DISABLE_AUTO_MEMORY, "0")]);
        let off = with_memory_mode(other_value.clone(), AgentMemory::Off);
        assert_eq!(
            off.iter().filter(|(k, _)| k == DISABLE_AUTO_MEMORY).count(),
            1
        );
        assert_eq!(has(&off).unwrap().1, "1");
        assert_eq!(others(&off), others(&other_value));
        let mut sorted = off.clone();
        sorted.sort();
        assert_eq!(off, sorted);
    }

    #[test]
    fn login_path_comes_first_without_duplicates() {
        let e = env(&[("PATH", "/usr/bin:/app/bin:relative")]);
        let path = &e.iter().find(|(k, _)| k == "PATH").unwrap().1;
        assert_eq!(path, "/login/bin:/usr/bin:/app/bin:/usr/local/bin");
        // already listed: not repeated
        let e = env(&[("PATH", "/usr/local/bin:/usr/bin")]);
        let path = &e.iter().find(|(k, _)| k == "PATH").unwrap().1;
        assert_eq!(path, "/login/bin:/usr/bin:/usr/local/bin");
    }

    /// The launcher is a file named `writer` (the CLI route's command), in the directory that
    /// leads the child's PATH (`the_launcher_dir_is_first_and_not_repeated`).
    #[cfg(unix)]
    #[test]
    fn the_launcher_writes_a_file_named_writer() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("Writer");
        std::fs::write(&exe, "").unwrap();
        let dir = super::super::cli_launcher::ensure(&d.path().join("bin"), &exe).unwrap();
        assert!(dir.join("writer").exists());
    }

    /// The vault the child is started for is its one `WRITER_*` variable; the app's own are
    /// dropped, a stale `WRITER_VAULT` included.
    #[test]
    fn the_child_gets_the_vault_it_was_started_for_and_no_other_writer_variable() {
        let e = child_env(
            [
                ("WRITER_VAULT".to_string(), "/stale".to_string()),
                ("WRITER_E2E_EXTRA_PATH".to_string(), "/e".to_string()),
                ("PATH".to_string(), "/usr/bin".to_string()),
            ]
            .into_iter(),
            "/login/bin",
            None,
        );
        assert!(!e.iter().any(|(k, _)| k.starts_with("WRITER_")));
        let e = with_vault(e, Path::new("/v/notes"), Some(Path::new("/s.json")));
        let writer: Vec<_> = e.iter().filter(|(k, _)| k.starts_with("WRITER_")).collect();
        assert_eq!(
            writer,
            [&("WRITER_VAULT".to_string(), "/v/notes".to_string())]
        );
        assert!(e.windows(2).all(|w| w[0].0 <= w[1].0), "stays sorted");
    }

    /// Spec 5.4: `writer` in a host chat's shell is told it is the host's; on the desktop it is not.
    #[test]
    fn a_child_of_the_host_is_told_so() {
        let told = |e: Vec<(String, String)>| e.iter().any(|(k, v)| k == HOST_ENV && v == "1");
        let made = || with_vault(Vec::new(), Path::new("/v"), Some(Path::new("/s.json")));
        assert!(!told(made()));
        let _host = crate::features::HostGuard::host();
        assert!(told(made()));
        // with the settings to follow; a host that has none to name still says whose child it is
        assert!(made().contains(&(SNAPSHOT_ENV.to_string(), "/s.json".to_string())));
        assert!(told(with_vault(Vec::new(), Path::new("/v"), None)));
    }

    /// ADR 2026-12-02: the chat the child is started for is a second `WRITER_*` variable, set
    /// only for an id Writer makes and never inherited from the app's own environment.
    #[test]
    fn the_child_gets_its_chat_and_key_for_the_shell_route_and_only_a_chat_id() {
        let chat = "0b6f3c1e-2a4d-4f7a-9c1e-3d5b7a9c1e2f";
        let e = child_env(
            [
                ("WRITER_CHAT".to_string(), "stale".to_string()),
                ("WRITER_CHAT_KEY".to_string(), "stale".to_string()),
            ]
            .into_iter(),
            "/login/bin",
            None,
        );
        assert!(
            !e.iter().any(|(k, _)| k.starts_with("WRITER_CHAT")),
            "dropped"
        );
        let e = with_chat_vars(e, chat, "k1");
        assert!(e.contains(&("WRITER_CHAT".to_string(), chat.to_string())));
        assert!(e.contains(&("WRITER_CHAT_KEY".to_string(), "k1".to_string())));
        assert!(e.windows(2).all(|w| w[0].0 <= w[1].0), "stays sorted");
        // not an id, or no key: neither is set, and a stale one is gone
        for (c, k) in [("a b; rm -rf", "k"), (chat, "")] {
            let e = with_chat_vars(e.clone(), c, k);
            assert!(!e.iter().any(|(k, _)| k.starts_with("WRITER_CHAT")), "{c}");
        }
    }

    #[test]
    fn the_launcher_dir_is_first_and_not_repeated() {
        let path_of = |launcher: &str, app: &str| {
            let e = child_env(
                [("PATH".to_string(), app.to_string())].into_iter(),
                "/login/bin",
                Some(Path::new(launcher)),
            );
            e.into_iter().find(|(k, _)| k == "PATH").unwrap().1
        };
        assert_eq!(
            path_of("/data/bin", "/usr/bin"),
            "/data/bin:/login/bin:/usr/bin:/usr/local/bin"
        );
        // already on the app's PATH: still first, listed once
        assert_eq!(
            path_of("/usr/bin", "/usr/bin:/x"),
            "/usr/bin:/login/bin:/x:/usr/local/bin"
        );
    }

    #[test]
    fn linux_adds_the_user_shim_dir_last_and_macos_does_not() {
        let path_on = |os: Os, home: &[(&str, &str)]| {
            let vars = [("PATH", "/usr/bin")].iter().chain(home.iter());
            child_env_on(
                os,
                vars.map(|(k, v)| (k.to_string(), v.to_string())),
                "/login/bin",
                None,
            )
            .into_iter()
            .find(|(k, _)| k == "PATH")
            .unwrap()
            .1
        };
        assert_eq!(
            path_on(Os::Linux, &[("HOME", "/home/me")]),
            "/login/bin:/usr/bin:/usr/local/bin:/home/me/.local/bin"
        );
        // already on the login PATH: listed once, where the login shell has it
        let on_login = child_env_on(
            Os::Linux,
            [("HOME", "/home/me"), ("PATH", "/usr/bin")]
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string())),
            "/home/me/.local/bin",
            None,
        );
        let p = &on_login.iter().find(|(k, _)| k == "PATH").unwrap().1;
        assert_eq!(p, "/home/me/.local/bin:/usr/bin:/usr/local/bin");
        // no HOME: nothing to add; macOS never adds it
        assert_eq!(
            path_on(Os::Linux, &[]),
            "/login/bin:/usr/bin:/usr/local/bin"
        );
        assert_eq!(
            path_on(Os::MacOs, &[("HOME", "/Users/me")]),
            "/login/bin:/usr/bin:/usr/local/bin"
        );
    }
}
