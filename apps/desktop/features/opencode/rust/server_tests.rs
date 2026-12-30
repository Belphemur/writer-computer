//! The server owner against the fake OpenCode: the environment, the version check, the fan-out of
//! events to the chat that owns each session, and a crash and restart.

use super::client::{Endpoint, Io};
use super::fake_server_tests::*;
use super::opencode_api as api;
use super::plugin_tools;
use super::server::*;
use crate::features::scope::Spawner;
use crate::features::HostKind;
use crate::spawn_identity::ChildFiles;
use parking_lot::Mutex;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) struct Harness {
    pub server: Arc<OpencodeServer>,
    pub launcher: Arc<FakeLauncher>,
    pub dir: tempfile::TempDir,
}

pub(super) fn harness(version: &str) -> Harness {
    harness_with(version, ServerWaits::default())
}

/// `harness` whose server waits `waits` (a test that needs a wait to run out).
pub(super) fn harness_with(version: &str, waits: ServerWaits) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let spawner = Spawner::detached();
    let io = Io::start(&spawner).unwrap();
    let launcher = FakeLauncher::new(version);
    let settings = ServerSettings {
        program: "opencode".into(),
        root: dir.path().to_path_buf(),
        config_file: dir.path().join("opencode/opencode.json"),
        config_home: dir.path().join("opencode/xdg-config"),
        shell_wrapper: dir.path().join("opencode/writer-shell"),
        files: ChildFiles::of_the_user(dir.path()),
        app_data: dir.path().to_path_buf(),
        host: HostKind::Desktop,
        waits,
    };
    let inherited: Box<dyn Fn() -> Vec<(String, String)> + Send + Sync> = Box::new(|| {
        vec![
            ("HOME".into(), "/home/fake".into()),
            ("PATH".into(), "/usr/bin".into()),
            ("OPENCODE_CONFIG_CONTENT".into(), "{\"fake\":true}".into()),
            ("OPENCODE_SERVER_PASSWORD".into(), "inherited".into()),
            ("XDG_CONFIG_HOME".into(), "/home/fake/.config".into()),
        ]
    });
    let server = OpencodeServer::new(io, launcher.clone(), settings, inherited);
    Harness {
        server,
        launcher,
        dir,
    }
}

type Seen = Arc<Mutex<Vec<ChatInput>>>;

fn collect(server: &OpencodeServer) -> (u64, Seen) {
    let seen: Seen = Arc::default();
    let s = Arc::clone(&seen);
    let key = server.register(Arc::new(move |i| s.lock().push(i)));
    (key, seen)
}

fn kinds(seen: &Seen) -> Vec<String> {
    seen.lock()
        .iter()
        .map(|i| match i {
            ChatInput::Event(e) => e.kind.clone(),
            ChatInput::Resync => "resync".into(),
            ChatInput::Reloaded => "reloaded".into(),
            ChatInput::Down(_) => "down".into(),
            ChatInput::Start(s) => format!("start:{s:?}"),
        })
        .collect()
}

/// The config file as the server wrote it: Writer's document with the overrides on top.
fn written_doc(file: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

fn ev(kind: &str, data: serde_json::Value) -> String {
    json!({"id": "evt_fake", "created": 1, "type": kind, "data": data}).to_string()
}

#[test]
fn the_environment_drops_every_inherited_opencode_variable_and_keeps_the_home() {
    let s = ServerSettings {
        program: "opencode".into(),
        root: "/v".into(),
        config_file: "/w/opencode.json".into(),
        config_home: "/w/opencode/xdg-config".into(),
        shell_wrapper: "/w/opencode/writer-shell".into(),
        files: ChildFiles::of_the_user("/w".as_ref()),
        app_data: "/w".into(),
        host: HostKind::Desktop,
        waits: ServerWaits::default(),
    };
    let env = isolated_env(
        [
            ("HOME", "/home/fake"),
            ("PATH", "/usr/bin"),
            ("OPENCODE_CONFIG_CONTENT", "{}"),
            ("OPENCODE_SERVER_PASSWORD", "old"),
            ("XDG_CONFIG_HOME", "/home/fake/.config"),
            ("SHELL", "/bin/fish"),
            ("WRITER_USER_SHELL", "/tmp/spoofed"),
            ("WRITER_CHAT_KEY", "inherited-key"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string())),
        "pw",
        &s,
        GlobalConfig::Loaded,
    );
    let get = |k: &str| -> Vec<&str> {
        env.iter()
            .filter(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
            .collect()
    };
    assert_eq!(get("HOME"), ["/home/fake"]);
    assert_eq!(get("PATH"), ["/usr/bin"]);
    assert!(get("OPENCODE_CONFIG_CONTENT").is_empty());
    // a key the app inherited is never the server's: the plugin's key is a file only the plugin
    // reads, and in no process's environment
    assert!(get("WRITER_CHAT_KEY").is_empty());
    assert_eq!(get("OPENCODE_SERVER_PASSWORD"), ["pw"]);
    assert_eq!(get("OPENCODE_CONFIG"), ["/w/opencode.json"]);
    assert_eq!(get("OPENCODE_DISABLE_PROJECT_CONFIG"), ["1"]);
    assert_eq!(get("OPENCODE_DISABLE_CLAUDE_CODE"), ["1"]);
    assert_eq!(get("OPENCODE_DISABLE_AUTOUPDATE"), ["1"]);
    // the user's own config home stays: their OpenCode config loads, held off by Writer's file
    assert_eq!(get("XDG_CONFIG_HOME"), ["/home/fake/.config"]);
    assert!(get("WRITER_USER_XDG_CONFIG_HOME").is_empty());
    // the shell the user had goes to the wrapper, which is the server's `SHELL`; nothing spoofs it
    assert_eq!(get("SHELL"), ["/w/opencode/writer-shell"]);
    assert_eq!(get("WRITER_USER_SHELL"), ["/bin/fish"]);
    // the fallback (the user's config sets an MCP policy) runs on Writer's empty home instead and
    // hands the user's own to the wrapper
    let env = isolated_env(
        [
            ("XDG_CONFIG_HOME", "/home/fake/.config"),
            ("HOME", "/home/fake"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string())),
        "pw",
        &s,
        GlobalConfig::SkippedMcpPolicy,
    );
    let get = |k: &str| -> Vec<&str> {
        env.iter()
            .filter(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
            .collect()
    };
    assert_eq!(get("XDG_CONFIG_HOME"), ["/w/opencode/xdg-config"]);
    assert_eq!(get("WRITER_USER_XDG_CONFIG_HOME"), ["/home/fake/.config"]);
    assert_eq!(get("HOME"), ["/home/fake"]);
}

fn settings_in(dir: &std::path::Path) -> ServerSettings {
    ServerSettings {
        program: "opencode".into(),
        root: dir.to_path_buf(),
        config_file: dir.join("opencode/vault.json"),
        config_home: dir.join("opencode/xdg-config"),
        shell_wrapper: dir.join("opencode/writer-shell"),
        files: ChildFiles::of_the_user(dir),
        app_data: dir.to_path_buf(),
        host: HostKind::Desktop,
        waits: ServerWaits::default(),
    }
}

/// The names the wrapper unsets are exactly the ones the environment sets for the server (and
/// the one name OpenCode reads before its password variable): one list, two uses.
#[test]
fn the_wrapper_unsets_what_the_environment_sets_and_nothing_else() {
    let env = isolated_env(
        Vec::new(),
        "pw",
        &settings_in(std::path::Path::new("/w")),
        GlobalConfig::Loaded,
    );
    let mut set: Vec<&str> = env
        .iter()
        .map(|(k, _)| k.as_str())
        .filter(|k| k.starts_with("OPENCODE_") || *k == "XDG_CONFIG_HOME")
        .collect();
    set.push("OPENCODE_PASSWORD");
    set.sort();
    let text = shell_wrapper();
    let unset_line = text
        .lines()
        .find(|l| l.starts_with("unset OPENCODE"))
        .unwrap();
    let mut unset: Vec<&str> = unset_line.split_whitespace().skip(1).collect();
    unset.sort();
    assert_eq!(set, unset);
    // it ends by running the shell the user had, with the arguments it was given
    assert!(text.ends_with("exec \"$SHELL\" \"$@\"\n"));
    assert!(text.starts_with("#!/bin/sh\n"));
}

/// Runs the wrapper for real: the command the agent's shell would run sees none of the server's
/// settings, the user's own shell and config home are back, and the arguments reach the shell.
#[cfg(unix)]
#[test]
fn the_wrapper_hides_the_servers_settings_from_the_commands_it_runs() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("writer-shell");
    std::fs::write(&path, shell_wrapper()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let s = settings_in(std::path::Path::new("/w"));
    let env = isolated_env(
        [
            ("PATH", "/usr/bin:/bin"),
            ("SHELL", "/bin/sh"),
            ("XDG_CONFIG_HOME", "/home/fake/.config"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string())),
        "the-password",
        &s,
        GlobalConfig::Loaded,
    );
    let run = |env: &[(String, String)]| {
        let out = std::process::Command::new(&path)
            .args(["-c", "env"])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let seen = run(&env);
    for name in ["OPENCODE_", "WRITER_USER_", "the-password", "/w/opencode"] {
        assert!(!seen.contains(name), "the shell sees {name}");
    }
    assert!(
        seen.contains("XDG_CONFIG_HOME=/home/fake/.config"),
        "{seen}"
    );
    assert!(seen.contains("SHELL=/bin/sh"), "{seen}");
    // a user with no `XDG_CONFIG_HOME` of their own has none, and a missing shell is `sh`
    let env: Vec<_> = isolated_env(
        [("PATH", "/usr/bin:/bin")].map(|(k, v)| (k.to_string(), v.to_string())),
        "pw",
        &s,
        GlobalConfig::Loaded,
    );
    let seen = run(&env);
    assert!(!seen.contains("XDG_CONFIG_HOME"), "{seen}");
    assert!(seen.contains("SHELL=/bin/sh"), "{seen}");
}

#[cfg(unix)]
#[test]
fn a_start_writes_the_wrapper_executable_and_hands_it_to_the_server_as_its_shell() {
    use std::os::unix::fs::PermissionsExt;
    let h = harness(api::MIN_VERSION);
    h.server.ensure_started().unwrap();
    let wrapper = h.dir.path().join("opencode/writer-shell");
    assert_eq!(std::fs::read_to_string(&wrapper).unwrap(), shell_wrapper());
    assert_eq!(
        std::fs::metadata(&wrapper).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let spec = h.launcher.specs.lock()[0].clone();
    assert!(spec
        .env
        .iter()
        .any(|(k, v)| k == "SHELL" && *v == wrapper.to_string_lossy()));
    h.server.shutdown();
}

/// ADR 2026-12-02 (D1, D4): each start makes a key for the plugin's route and hands it to the plugin
/// ALONE, as a 0600 file in the plugin's folder it reads at load. It is in no process's environment
/// (the server's, the commands its shell runs, the probes), the server answers for exactly that key,
/// and a start that replaces the process replaces the key.
#[test]
fn the_plugins_key_is_a_private_file_and_in_no_environment() {
    let h = harness(api::MIN_VERSION);
    h.server
        .apply_config(
            r#"{"mcp":{"servers":{"writer":{"type":"local","command":["/b/writer","mcp"],"environment":{"WRITER_VAULT":"/v"}}}}}"#,
        )
        .unwrap();
    assert!(!h.server.owns_tool_key("anything"), "no key before a start");
    h.server.ensure_started().unwrap();
    let key_file = plugin_tools::dir_of(&h.dir.path().join("opencode/opencode.json"))
        .join(plugin_tools::KEY_FILE);
    let first = std::fs::read_to_string(&key_file).expect("the plugin's key file");
    assert_eq!(first.len(), 64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert!(h.server.owns_tool_key(&first));
    for wrong in ["", "anything", &first[..63]] {
        assert!(!h.server.owns_tool_key(wrong), "{wrong:?}");
    }
    // nowhere in the server's environment, by name or by value, and not the password either
    let spec = h.launcher.specs.lock()[0].clone();
    assert!(!spec
        .env
        .iter()
        .any(|(k, v)| k == "WRITER_CHAT_KEY" || *v == first));
    assert_ne!(spec.password, first);
    // the plugin reads the file named in its text
    let text = std::fs::read_to_string(key_file.with_file_name(plugin_tools::FILE_NAME)).unwrap();
    assert!(text.contains(&key_file.to_string_lossy().into_owned()));
    assert!(
        !text.contains(&first),
        "the key is not in the plugin's text"
    );
    h.server.shutdown();
}

/// The plugin can be declared after the process is up (the chat's own MCP entry arrives with its
/// first session). The key file must then hold THIS start's key: with unchanged plugin text the
/// folder is already right, and leaving the earlier run's key there refused the call with "the
/// key is not that chat's" (a chat reopened after Writer restarted).
#[test]
fn a_new_start_with_an_unchanged_plugin_replaces_the_key_in_the_folder() {
    let h = harness(api::MIN_VERSION);
    h.server
        .apply_config(
            r#"{"mcp":{"servers":{"writer":{"type":"local","command":["/b/writer","mcp"],"environment":{"WRITER_VAULT":"/v"}}}}}"#,
        )
        .unwrap();
    h.server.ensure_started().unwrap();
    let key_file = plugin_tools::dir_of(&h.dir.path().join("opencode/opencode.json"))
        .join(plugin_tools::KEY_FILE);
    let first = std::fs::read_to_string(&key_file).unwrap();
    assert!(h.server.owns_tool_key(&first));
    // the process goes, the server does not: the next start makes a new key but writes the same
    // plugin text, so the folder has nothing to fix
    h.server.stop_process();
    h.server.ensure_started().unwrap();
    let second = std::fs::read_to_string(&key_file).unwrap();
    assert_ne!(
        second, first,
        "the key file still holds the earlier start's key"
    );
    assert!(h.server.owns_tool_key(&second));
    assert!(!h.server.owns_tool_key(&first));
    h.server.shutdown();
}

#[test]
fn a_wrapper_path_that_is_not_writers_own_is_never_written() {
    let mut h = harness(api::MIN_VERSION);
    let other = h.dir.path().join("somebodys-shell");
    let spawner = Spawner::detached();
    let io = Io::start(&spawner).unwrap();
    let mut settings = settings_in(h.dir.path());
    settings.shell_wrapper = other.clone();
    assert!(!settings.shell_wrapper_is_ours());
    h.server = OpencodeServer::new(io, h.launcher.clone(), settings, Box::new(Vec::new));
    assert!(matches!(
        h.server.ensure_started(),
        Err(ServerError::Failed(_))
    ));
    assert!(!other.exists());
    assert_eq!(h.launcher.launches(), 0);
}

#[cfg(unix)]
#[test]
fn the_config_is_written_private_once_and_a_change_reloads_a_running_server_once() {
    use std::os::unix::fs::PermissionsExt;
    let h = harness(api::MIN_VERSION);
    let file = h.dir.path().join("opencode/opencode.json");
    // before any server: written, nothing to reload
    h.server.apply_config("{\"a\":1}\n").unwrap();
    let first = std::fs::read_to_string(&file).unwrap();
    assert_eq!(written_doc(&file)["a"], 1);
    assert_eq!(
        written_doc(&file)["policies"][0],
        json!({"action": "mcp.use", "resource": "*", "effect": "deny"}),
        "the overrides are in the one write path"
    );
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    assert!(fake.find("POST", "/api/location/reload").is_empty());
    // the same text again: nothing is written, nothing reloads
    std::fs::write(&file, "touched").unwrap();
    h.server.apply_config("{\"a\":1}\n").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "touched");
    assert!(fake.find("POST", "/api/location/reload").is_empty());
    assert_ne!(first, "touched");
    // a change: written and the running server reads it again, once
    h.server.apply_config("{\"a\":2}\n").unwrap();
    assert_eq!(written_doc(&file)["a"], 2);
    assert_eq!(fake.find("POST", "/api/location/reload").len(), 1);
    h.server.apply_config("{\"a\":2}\n").unwrap();
    assert_eq!(fake.find("POST", "/api/location/reload").len(), 1);
    h.server.shutdown();
}

/// One server is shared by the chats of a window: its `skills` paths are the union of the live
/// chats' (two chats in two projects), the bundle last, and a chat that ends takes its own out.
#[test]
fn the_skills_of_two_live_chats_share_one_config_and_a_released_chat_leaves_it() {
    use super::server::ChatSkills;
    let h = harness(api::MIN_VERSION);
    let file = h.dir.path().join("opencode/opencode.json");
    let bundle = "/data/agent-skills/writer/skills".to_string();
    let chat = |user: &str| ChatSkills {
        user: vec![user.into()],
        bundle: vec![bundle.clone()],
    };
    let base = format!("{{\"skills\":[\"/v/.claude/skills\",\"{bundle}\"]}}");
    let (a, b) = (
        h.server.register(Arc::new(|_| {})),
        h.server.register(Arc::new(|_| {})),
    );
    h.server.set_chat_skills(a, chat("/data/user-a/skills"));
    h.server.apply_config(&base).unwrap();
    // the user's config may name a `shell`, which would run past the wrapper
    assert_eq!(
        written_doc(&file)["shell"],
        json!(h.dir.path().join("opencode/writer-shell"))
    );
    assert_eq!(
        written_doc(&file)["skills"],
        json!(["/v/.claude/skills", "/data/user-a/skills", bundle])
    );
    // chat B, in another project, starts: A's project skills stay
    h.server.set_chat_skills(b, chat("/data/user-b/skills"));
    h.server.apply_config(&base).unwrap();
    assert_eq!(
        written_doc(&file)["skills"],
        json!([
            "/v/.claude/skills",
            "/data/user-a/skills",
            "/data/user-b/skills",
            bundle
        ])
    );
    // chat A ends: its paths go, B's stay, the bundle is last
    h.server.release(a);
    assert_eq!(
        written_doc(&file)["skills"],
        json!(["/v/.claude/skills", "/data/user-b/skills", bundle])
    );
    h.server.release(b);
    assert_eq!(
        written_doc(&file)["skills"],
        json!(["/v/.claude/skills", bundle])
    );
}

#[test]
fn the_ready_line_and_the_versions_are_read_strictly() {
    assert_eq!(
        listening_url("server listening on http://127.0.0.1:4242"),
        Some(Listening::Loopback("http://127.0.0.1:4242".into()))
    );
    assert_eq!(listening_url("starting"), None);
    // anything but the host 127.0.0.1 is refused, tricks of the URL grammar included
    for bad in [
        "https://elsewhere",
        "http://evil.example:4242",
        "http://127.0.0.1.evil.example:4242",
        "http://127.0.0.1:4242@evil.example",
        "http://127.0.0.1:80@evil.example:80",
        "http://127.0.0.1:4242/path",
        "http://127.0.0.1:",
        "http://127.0.0.1:99999",
        "http://127.0.0.1:0",
        "http://localhost:4242",
        "http://[::1]:4242",
        "http://0.0.0.0:4242",
        "",
    ] {
        assert_eq!(
            listening_url(&format!("server listening on {bad}")),
            Some(Listening::Elsewhere),
            "{bad}"
        );
    }
    // derived from the minimum, so a bump of the contract needs no edit here
    let [major, minor, patch]: [u64; 3] = api::MIN_VERSION
        .split('.')
        .map(|p| p.parse().unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let min = api::MIN_VERSION;
    for ok in [
        min.to_string(),
        format!("v{min}"),
        format!("{min}+build.7"),
        format!("{major}.{minor}.{}", patch + 1),
        format!("{major}.{}.0", minor + 1),
        format!("{major}.{}.0", minor + 10),
        // a pre-release of a later version is fine
        format!("{major}.{minor}.{}-beta.1", patch + 1),
        format!("{major}.{}.0-rc.2", minor + 1),
    ] {
        assert_eq!(version_issue(&ok), None, "{ok}");
    }
    // too old: lower, a pre-release of exactly the minimum, not a version
    let mut old = vec![
        format!("{min}-beta.1"),
        String::new(),
        "dev".into(),
        major.to_string(),
        "0.0.1".into(),
    ];
    if patch > 0 {
        old.push(format!("{major}.{minor}.{}", patch - 1));
    } else if minor > 0 {
        old.push(format!("{major}.{}.99", minor - 1));
    }
    for bad in old {
        assert_eq!(version_issue(&bad), Some(VersionIssue::TooOld), "{bad}");
        assert!(!version_ok(&bad), "{bad}");
    }
    // a newer major is a different refusal: the contract may have changed
    for newer in [
        format!("{}.0.0", major + 1),
        format!("{}.1.0", major + 1),
        format!("{}.0.0-beta.1", major + 1),
    ] {
        assert_eq!(
            version_issue(&newer),
            Some(VersionIssue::NewerMajor),
            "{newer}"
        );
    }
}

#[test]
fn the_refusal_says_to_update_for_an_old_version_and_not_yet_for_a_newer_major() {
    let min = api::MIN_VERSION;
    let major = min_major();
    let old = ServerError::Unsupported {
        found: "0.0.1".into(),
        issue: VersionIssue::TooOld,
    }
    .to_string();
    assert!(old.contains("0.0.1") && old.contains(&format!("update OpenCode to {min} or newer")));
    let newer = ServerError::Unsupported {
        found: format!("{}.0.0", major + 1),
        issue: VersionIssue::NewerMajor,
    }
    .to_string();
    assert!(newer.contains(&format!("{}.0.0", major + 1)), "{newer}");
    assert!(
        newer.contains(&format!("OpenCode {major}.x from {min}")) && !newer.contains("update"),
        "{newer}"
    );
}

#[test]
fn a_server_that_was_never_asked_for_starts_no_process() {
    let h = harness(api::MIN_VERSION);
    let (_, _seen) = collect(&h.server);
    assert_eq!(h.launcher.launches(), 0);
    assert_eq!(h.server.starts(), 0);
    assert!(h.server.connection().is_none());
}

#[test]
fn the_server_starts_once_with_the_isolated_environment_and_a_fresh_config_home() {
    let h = harness(api::MIN_VERSION);
    std::fs::create_dir_all(h.dir.path().join("opencode/xdg-config")).unwrap();
    std::fs::write(h.dir.path().join("opencode/xdg-config/stale"), "x").unwrap();
    let a = h.server.ensure_started().unwrap();
    let b = h.server.ensure_started().unwrap();
    assert_eq!(a.epoch, b.epoch);
    assert_eq!(a.version, api::MIN_VERSION);
    assert_eq!(h.launcher.launches(), 1);
    assert!(
        !h.dir.path().join("xdg/stale").exists(),
        "the config home is recreated empty"
    );
    let spec = h.launcher.specs.lock()[0].clone();
    assert!(spec.env.iter().all(|(k, _)| k != "OPENCODE_CONFIG_CONTENT"));
    assert!(spec
        .env
        .iter()
        .any(|(k, v)| k == "OPENCODE_SERVER_PASSWORD" && *v == spec.password));
    assert!(spec.password.len() >= 32);
    // the fake saw the stream open
    wait_for("the event stream", 5, || {
        h.launcher.current().server.streams() == 1
    });
    h.server.shutdown();
}

#[test]
fn a_version_older_than_the_pinned_one_is_refused_and_its_process_stopped() {
    let h = harness("0.0.1");
    let err = h.server.ensure_started().err().unwrap();
    assert_eq!(
        err,
        ServerError::Unsupported {
            found: "0.0.1".into(),
            issue: VersionIssue::TooOld
        }
    );
    assert!(
        h.launcher.current().exited().is_some(),
        "the refused process is stopped"
    );
    assert!(h.server.connection().is_none());
    h.server.shutdown();
}

/// A server that gives up on the user's config after a second and says "loading" after a third.
pub(super) fn short_config_waits() -> ServerWaits {
    ServerWaits {
        config_read: Duration::from_secs(1),
        loading_notice: Duration::from_millis(300),
    }
}

/// A user config that takes too long to load (the first location call does not answer) ends the
/// wait: the chats are told, the process goes and the start runs without the user's config
/// (decided in auto mode, spec "A slow user config"), for later starts too.
#[test]
fn a_user_config_that_takes_too_long_to_load_is_skipped_with_a_notice() {
    let h = harness_with(api::MIN_VERSION, short_config_waits());
    let (_key, seen) = collect(&h.server);
    *h.launcher.delays.lock() = vec![("/api/config".into(), Duration::from_secs(4))];
    let t = Instant::now();
    h.server.ensure_started().unwrap();
    assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    assert_eq!(h.launcher.launches(), 2, "the first process is replaced");
    assert!(
        h.launcher.processes.lock()[0].exited().is_some(),
        "and stopped"
    );
    assert_eq!(h.server.global_config(), Some(GlobalConfig::SkippedSlow));
    let k = kinds(&seen);
    assert!(k.contains(&"start:LoadingConfig".to_string()), "{k:?}");
    assert!(k.contains(&"start:ConfigSkipped".to_string()), "{k:?}");
    // the second process runs on Writer's empty config home
    let spec = h.launcher.specs.lock()[1].clone();
    assert!(spec
        .env
        .iter()
        .any(|(k, _)| k == "WRITER_USER_SHELL" || k == "XDG_CONFIG_HOME"));
    h.server.shutdown();
}

#[test]
fn a_missing_program_is_not_found() {
    let h = harness(api::MIN_VERSION);
    *h.launcher.fail.lock() = Some(LaunchError::NotFound);
    assert_eq!(h.server.ensure_started().err(), Some(ServerError::NotFound));
    h.server.shutdown();
}

#[test]
fn a_request_without_the_password_is_unauthorized() {
    let h = harness(api::MIN_VERSION);
    let conn = h.server.ensure_started().unwrap();
    let port = h.launcher.current().server.port;
    let bad = h.server.io().client(Endpoint::without_password(&format!(
        "http://127.0.0.1:{port}"
    )));
    let c = bad.clone();
    let r = h
        .server
        .io()
        .call(
            async move { c.get(&api::INFO, &[]).await },
            Duration::from_secs(5),
        )
        .unwrap();
    assert!(r.unwrap_err().is_unauthorized());
    // and with it: the same call works
    let c = conn.client.clone();
    let ok = h
        .server
        .io()
        .call(
            async move { c.get(&api::INFO, &[]).await },
            Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(ok.unwrap()["version"], api::MIN_VERSION);
    h.server.shutdown();
}

#[test]
fn events_go_to_the_chat_that_owns_their_session_and_children_follow_their_parent() {
    let h = harness(api::MIN_VERSION);
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    wait_for("the stream", 5, || fake.streams() == 1);
    let (a, seen_a) = collect(&h.server);
    let (b, seen_b) = collect(&h.server);
    h.server.own(a, "ses_a");
    h.server.own(b, "ses_b");
    fake.emit(&ev("session.text.delta", json!({"sessionID": "ses_a"})));
    fake.emit(&ev("session.text.delta", json!({"sessionID": "ses_b"})));
    // a child of a, then a grandchild, each owned by a from their creation on
    fake.emit(&ev(
        "session.created",
        json!({"sessionID": "ses_a1", "parentID": "ses_a"}),
    ));
    fake.emit(&ev(
        "session.created",
        json!({"sessionID": "ses_a2", "parentID": "ses_a1"}),
    ));
    fake.emit(&ev("session.text.delta", json!({"sessionID": "ses_a2"})));
    // nobody owns this one
    fake.emit(&ev(
        "session.text.delta",
        json!({"sessionID": "ses_stranger"}),
    ));
    // a server-wide event names no session
    fake.emit(&ev("model.updated", json!({})));
    wait_for("the fan-out", 5, || {
        kinds(&seen_a).len() == 5 && h.server.dropped() == 1
    });
    // `model.updated` is the one server-wide event the chats are told (they read the models again)
    assert_eq!(kinds(&seen_b), ["session.text.delta", "model.updated"]);
    assert!(h.server.owns(a, "ses_a2") && !h.server.owns(b, "ses_a2"));
    h.server.release(a);
    assert!(!h.server.owns(a, "ses_a1"));
    h.server.shutdown();
}

#[test]
fn a_dropped_stream_reconnects_and_every_chat_resyncs() {
    let h = harness(api::MIN_VERSION);
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    let (_, seen) = collect(&h.server);
    wait_for("the stream", 5, || fake.streams() == 1);
    fake.drop_streams();
    wait_for("the reconnect", 5, || fake.streams() == 2);
    wait_for("the resync", 5, || {
        kinds(&seen).contains(&"resync".to_string())
    });
    assert_eq!(h.launcher.launches(), 1, "the process was not restarted");
    h.server.shutdown();
}

#[test]
fn a_crash_tells_every_chat_once_and_the_next_start_is_a_new_process() {
    let h = harness(api::MIN_VERSION);
    h.server.ensure_started().unwrap();
    let first = h.launcher.current();
    let (_, seen) = collect(&h.server);
    wait_for("the stream", 5, || first.server.streams() == 1);
    first.crash(9);
    wait_for("the down", 5, || kinds(&seen).contains(&"down".to_string()));
    // a marker event after the crash would go through the same sink: the stream is gone, so ask
    // the server directly whether it is still considered up, then count
    assert!(h.server.connection().is_none());
    assert_eq!(
        kinds(&seen).iter().filter(|k| *k == "down").count(),
        1,
        "once"
    );
    assert!(h.server.connection().is_none());
    let again = h.server.ensure_started().unwrap();
    assert_eq!(h.launcher.launches(), 2);
    assert_eq!(h.server.starts(), 2);
    assert!(again.epoch > 1);
    let pw: Vec<String> = h
        .launcher
        .specs
        .lock()
        .iter()
        .map(|s| s.password.clone())
        .collect();
    assert_ne!(pw[0], pw[1], "a new password per process");
    h.server.shutdown();
}

#[test]
fn shutdown_stops_the_process_and_refuses_a_start() {
    let h = harness(api::MIN_VERSION);
    h.server.ensure_started().unwrap();
    h.server.shutdown();
    assert!(h.launcher.current().exited().is_some());
    assert!(h.server.ensure_started().is_err());
}

#[cfg(unix)]
#[test]
fn the_real_launcher_runs_a_program_reads_its_ready_line_and_stops_its_group() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-opencode");
    let out = dir.path().join("env.txt");
    // prints its environment and its arguments, then the ready line with a port of its own
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nenv > '{}'\necho \"$@\" >> '{}'\necho \"server listening on http://127.0.0.1:41234\"\nexec sleep 60\n",
            out.display(),
            out.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = ProcessLauncher::new(Spawner::detached());
    let spec = LaunchSpec {
        program: script,
        root: dir.path().to_path_buf(),
        env: vec![
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("OPENCODE_SERVER_PASSWORD".into(), "pw".into()),
            ("ONLY_THIS".into(), "1".into()),
        ],
        password: "pw".into(),
    };
    let p = launcher.launch(&spec).unwrap();
    // the URL is the one the ready line named, and the process was asked for port 0
    assert_eq!(p.endpoint().base, "http://127.0.0.1:41234");
    let env = std::fs::read_to_string(&out).unwrap();
    assert!(env.contains("serve --hostname 127.0.0.1 --port 0"), "{env}");
    assert!(env.contains("ONLY_THIS=1") && env.contains("OPENCODE_SERVER_PASSWORD=pw"));
    assert!(!env.contains("USER="), "nothing is inherited: {env}");
    assert!(p.exited().is_none());
    p.stop();
    assert!(p.exited().is_some());
}

#[cfg(unix)]
#[test]
fn a_program_that_exits_before_it_listens_is_a_failed_start() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("dies");
    std::fs::write(&script, "#!/bin/sh\nexit 3\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = ProcessLauncher::new(Spawner::detached());
    let spec = LaunchSpec {
        program: script,
        root: dir.path().to_path_buf(),
        env: vec![],
        password: "pw".into(),
    };
    assert!(matches!(
        launcher.launch(&spec),
        Err(LaunchError::Failed(_))
    ));
    let missing = LaunchSpec {
        program: dir.path().join("nope"),
        ..spec
    };
    assert_eq!(launcher.launch(&missing).err(), Some(LaunchError::NotFound));
}

/// A program that prints on stderr and exits is an early exit, reported with its code and the tail
/// of what it printed: the message the chat shows (issue #9, a server that dies at launch must not
/// be a silent wait). The tail is redacted: a home path and a secret never reach it.
#[cfg(unix)]
#[test]
fn a_program_that_dies_at_launch_is_reported_with_its_exit_code_and_redacted_stderr_tail() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = ProcessLauncher::new(Spawner::detached());
    let spec = LaunchSpec {
        program: script(
            dir.path(),
            "echo 'error while loading shared libraries: libfoo.so' >&2\necho 'opened /home/someone/notes password=hunter2' >&2\nexit 3",
        ),
        root: dir.path().to_path_buf(),
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        password: "pw".into(),
    };
    let t = Instant::now();
    let Some(LaunchError::Failed(message)) = launcher.launch(&spec).err() else {
        panic!("a program that exits is a failed start");
    };
    assert!(t.elapsed() < Duration::from_secs(10));
    assert!(
        message.starts_with("OpenCode exited while starting"),
        "{message}"
    );
    assert!(message.contains("exit code 3"), "{message}");
    assert!(message.contains("libfoo.so"), "{message}");
    assert!(!message.contains("hunter2"), "{message}");
    assert!(!message.contains("/home/someone"), "{message}");
    // the same text is what the server owner hands up as the start's error
    assert_eq!(
        ServerError::Failed(message.clone()).to_string(),
        message,
        "shown as it is"
    );
}

/// stderr that is printed after stdout closed and the process exited (a child still holding the
/// pipe) is in the failure text: the reader's end is waited for, not only the exit.
#[cfg(unix)]
#[test]
fn a_late_stderr_line_is_in_the_failure_text() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = ProcessLauncher::new(Spawner::detached());
    let spec = LaunchSpec {
        program: script(
            dir.path(),
            "exec >&-\n(sleep 0.6; echo 'late words' >&2) &\nexit 4",
        ),
        root: dir.path().to_path_buf(),
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        password: "pw".into(),
    };
    let Some(LaunchError::Failed(message)) = launcher.launch(&spec).err() else {
        panic!("a program that exits is a failed start");
    };
    assert!(message.contains("exit code 4"), "{message}");
    assert!(message.contains("late words"), "{message}");
}

/// A program that stays up and never says it listens is a failed start after the wait, not a hang.
#[cfg(unix)]
#[test]
fn a_program_that_never_listens_is_a_failed_start_after_the_wait_with_what_it_printed() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = ProcessLauncher {
        ready_wait: Duration::from_secs(5),
        ..ProcessLauncher::new(Spawner::detached())
    };
    let spec = LaunchSpec {
        program: script(dir.path(), "echo 'still booting' >&2\nexec sleep 60"),
        root: dir.path().to_path_buf(),
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        password: "pw".into(),
    };
    let t = Instant::now();
    let Some(LaunchError::Failed(message)) = launcher.launch(&spec).err() else {
        panic!("no ready line is a failed start");
    };
    assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
    assert!(message.contains("ready line"), "{message}");
    assert!(message.contains("still booting"), "{message}");
}

/// An early exit of the launcher reaches `ensure_started` as the start's error, tail included.
#[test]
fn a_launch_failure_with_a_tail_is_the_error_of_the_start() {
    let h = harness(api::MIN_VERSION);
    *h.launcher.fail.lock() = Some(LaunchError::Failed(
        "OpenCode exited while starting (exit code 1). Last output: boom".into(),
    ));
    let err = h.server.ensure_started().err().unwrap();
    assert_eq!(
        err.to_string(),
        "OpenCode exited while starting (exit code 1). Last output: boom"
    );
    assert!(h.server.connection().is_none());
    h.server.shutdown();
}

#[cfg(unix)]
#[test]
fn a_ready_line_naming_another_host_is_a_failed_start_and_the_process_is_stopped() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("elsewhere");
    let pid_file = dir.path().join("pid");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho $$ > '{}'\necho \"server listening on http://127.0.0.1:80@evil.example:80\"\nexec sleep 60\n",
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = ProcessLauncher::new(Spawner::detached());
    let spec = LaunchSpec {
        program: script,
        root: dir.path().to_path_buf(),
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        password: "pw".into(),
    };
    // fails at once (no request was possible: there is no endpoint to send one to)
    let t = Instant::now();
    assert_eq!(
        launcher.launch(&spec).err(),
        Some(LaunchError::Failed("OpenCode listens elsewhere".into()))
    );
    assert!(t.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_config_home_that_is_not_writers_own_is_never_deleted() {
    let mut h = harness(api::MIN_VERSION);
    let other = h.dir.path().join("somebody-elses-folder");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("keep.txt"), "mine").unwrap();
    // a server built over a config home outside `<app data>/opencode/xdg-config`
    let spawner = Spawner::detached();
    let io = Io::start(&spawner).unwrap();
    let settings = ServerSettings {
        program: "opencode".into(),
        root: h.dir.path().to_path_buf(),
        config_file: h.dir.path().join("opencode/opencode.json"),
        config_home: other.clone(),
        shell_wrapper: h.dir.path().join("opencode/writer-shell"),
        files: ChildFiles::of_the_user(h.dir.path()),
        app_data: h.dir.path().to_path_buf(),
        host: HostKind::Desktop,
        waits: ServerWaits::default(),
    };
    assert!(!settings.config_home_is_ours());
    h.server = OpencodeServer::new(io, h.launcher.clone(), settings, Box::new(Vec::new));
    assert!(matches!(
        h.server.ensure_started(),
        Err(ServerError::Failed(_))
    ));
    assert!(other.join("keep.txt").exists());
    assert_eq!(h.launcher.launches(), 0, "no process was started either");
}

#[cfg(unix)]
fn script(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("fake-opencode");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn the_endpoint_is_the_one_the_ready_line_names_and_only_loopback_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = ProcessLauncher::new(Spawner::detached());
    let spec = |program| LaunchSpec {
        program,
        root: dir.path().to_path_buf(),
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        password: "pw".into(),
    };
    let p = launcher
        .launch(&spec(script(
            dir.path(),
            "echo 'server listening on http://127.0.0.1:41999'\nexec sleep 60",
        )))
        .unwrap();
    assert_eq!(p.endpoint().base, "http://127.0.0.1:41999");
    p.stop();
    let err = launcher
        .launch(&spec(script(
            dir.path(),
            "echo 'server listening on http://203.0.113.9:80'\nexec sleep 60",
        )))
        .err();
    assert!(matches!(err, Some(LaunchError::Failed(_))));
}

fn exec_event(kind: &str, session: &str) -> String {
    ev(kind, json!({"sessionID": session}))
}

/// Another chat's turn is running: the config is written at once, the server reads it when the
/// last turn ends and not before, every chat is told once, and a reload nobody waits for is
/// never made.
#[test]
fn a_changed_config_is_read_when_the_last_running_turn_ends_and_every_chat_is_told_once() {
    let h = harness(api::MIN_VERSION);
    let (_, seen) = collect(&h.server);
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    wait_for("the stream", 5, || fake.streams() == 1);
    let reloads = || fake.find("POST", "/api/location/reload").len();
    h.server.apply_config("{\"v\":1}\n").unwrap();
    assert_eq!(reloads(), 1, "nothing runs: read at once");
    fake.emit(&exec_event("session.execution.started", "ses_a"));
    fake.emit(&exec_event("session.execution.started", "ses_b"));
    wait_for("the events", 5, || h.server.dropped() == 2);
    h.server.apply_config("{\"v\":2}\n").unwrap();
    let file = h.dir.path().join("opencode/opencode.json");
    assert_eq!(written_doc(&file)["v"], 2);
    assert_eq!(reloads(), 1, "written, but a turn is running");
    fake.emit(&exec_event("session.execution.succeeded", "ses_a"));
    fake.emit(&exec_event("session.execution.interrupted", "ses_x"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(reloads(), 1, "one turn is still running");
    fake.emit(&exec_event("session.execution.failed", "ses_b"));
    wait_for("the reload", 5, || reloads() == 2);
    wait_for("the chats told", 5, || {
        kinds(&seen).iter().filter(|k| *k == "reloaded").count() == 2
    });
    // idle again: a turn that ends changes nothing
    fake.emit(&exec_event("session.execution.succeeded", "ses_a"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(reloads(), 2);
    h.server.shutdown();
}

/// The end of a turn went by while the stream was down: after the reconnect the gate counts the
/// turns the server says run, so the next config change is read at once, once.
#[test]
fn a_turn_that_ended_unseen_does_not_hold_the_reload_gate() {
    let h = harness(api::MIN_VERSION);
    let (_, seen) = collect(&h.server);
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    wait_for("the stream", 5, || fake.streams() == 1);
    let reloads = || fake.find("POST", "/api/location/reload").len();
    fake.emit(&exec_event("session.execution.started", "ses_a"));
    wait_for("the event", 5, || h.server.dropped() == 1);
    // the stream drops, the turn ends where nobody sees it (the server lists no active session)
    fake.shared.active.lock().clear();
    fake.drop_streams();
    wait_for("the reconnect", 5, || fake.streams() == 2);
    wait_for("the resync", 5, || {
        kinds(&seen).contains(&"resync".to_string())
    });
    h.server.apply_config("{\"v\":1}\n").unwrap();
    assert_eq!(reloads(), 1, "nothing runs any more: read at once, once");
    // a turn that still runs after the reconnect is still waited for
    fake.shared.active.lock().push("ses_b".into());
    fake.drop_streams();
    wait_for("the second reconnect", 5, || fake.streams() == 3);
    wait_for("the second resync", 5, || {
        kinds(&seen).iter().filter(|k| *k == "resync").count() == 2
    });
    h.server.apply_config("{\"v\":2}\n").unwrap();
    assert_eq!(reloads(), 1, "ses_b runs");
    fake.emit(&exec_event("session.execution.succeeded", "ses_b"));
    wait_for("the reload", 5, || reloads() == 2);
    h.server.shutdown();
}

/// A reload that waited for a turn whose end went unseen is made when the reconnect finds the
/// server idle.
#[test]
fn a_waiting_reload_is_made_when_the_reconnect_finds_nothing_running() {
    let h = harness(api::MIN_VERSION);
    let (_, seen) = collect(&h.server);
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    wait_for("the stream", 5, || fake.streams() == 1);
    let reloads = || fake.find("POST", "/api/location/reload").len();
    fake.emit(&exec_event("session.execution.started", "ses_a"));
    wait_for("the event", 5, || h.server.dropped() == 1);
    h.server.apply_config("{\"v\":1}\n").unwrap();
    assert_eq!(reloads(), 0, "a turn is running");
    fake.drop_streams();
    wait_for("the reconnect", 5, || fake.streams() == 2);
    wait_for("the reload", 5, || reloads() == 1);
    wait_for("the chats told", 5, || {
        kinds(&seen).contains(&"reloaded".to_string())
    });
    h.server.shutdown();
}

/// A chat that goes away takes its running turns, its children's included, out of the count.
#[test]
fn a_released_chat_no_longer_holds_the_reload_gate() {
    let h = harness(api::MIN_VERSION);
    let (key, seen) = collect(&h.server);
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    wait_for("the stream", 5, || fake.streams() == 1);
    let reloads = || fake.find("POST", "/api/location/reload").len();
    h.server.own(key, "ses_a");
    h.server.own(key, "ses_child");
    fake.emit(&exec_event("session.execution.started", "ses_a"));
    fake.emit(&exec_event("session.execution.started", "ses_child"));
    wait_for("the events", 5, || {
        kinds(&seen)
            .iter()
            .filter(|k| *k == "session.execution.started")
            .count()
            == 2
    });
    h.server.apply_config("{\"v\":1}\n").unwrap();
    assert_eq!(reloads(), 0, "turns are running");
    h.server.release(key);
    wait_for("the reload", 5, || reloads() == 1);
    h.server.shutdown();
}

/// An end event that never comes cannot hold the configuration for ever: past the deadline it
/// is read anyway, once, and a late end changes nothing.
#[test]
fn a_reload_that_waited_too_long_is_made_anyway_once() {
    let h = harness(api::MIN_VERSION);
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    wait_for("the stream", 5, || fake.streams() == 1);
    let reloads = || fake.find("POST", "/api/location/reload").len();
    // The deadline starts at the first deferred reload; it must outlast the second
    // `apply_config` on a slow runner, or the "not yet" check below races it (Linux CI).
    h.server.set_reload_deadline(Duration::from_millis(1500));
    fake.emit(&exec_event("session.execution.started", "ses_a"));
    wait_for("the event", 5, || h.server.dropped() == 1);
    h.server.apply_config("{\"v\":1}\n").unwrap();
    h.server.apply_config("{\"v\":2}\n").unwrap();
    assert_eq!(reloads(), 0);
    wait_for("the reload past the deadline", 10, || reloads() == 1);
    fake.emit(&exec_event("session.execution.succeeded", "ses_a"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(reloads(), 1, "once");
    h.server.shutdown();
}

#[test]
fn a_config_path_that_is_not_writers_own_is_never_written() {
    let mut h = harness(api::MIN_VERSION);
    let spawner = Spawner::detached();
    let io = Io::start(&spawner).unwrap();
    let mut settings = settings_in(h.dir.path());
    settings.config_file = h.dir.path().join("elsewhere.json");
    assert!(!settings.config_file_is_ours());
    settings.config_file = h.dir.path().join("opencode/not-json.txt");
    assert!(!settings.config_file_is_ours());
    settings.config_file = h.dir.path().join("elsewhere.json");
    h.server = OpencodeServer::new(io, h.launcher.clone(), settings, Box::new(Vec::new));
    assert!(matches!(
        h.server.apply_config("{}"),
        Err(ServerError::Failed(_))
    ));
    assert!(!h.dir.path().join("elsewhere.json").exists());
}

/// A wrapper that is already there, the same and executable, is not written again; one that
/// changed is.
#[cfg(unix)]
#[test]
fn the_wrapper_is_not_rewritten_when_it_is_the_same_and_is_when_it_is_not() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let h2 = harness(api::MIN_VERSION);
    // the same folder is another harness: stage the same file there, then start
    let w2 = h2.dir.path().join("opencode/writer-shell");
    std::fs::create_dir_all(w2.parent().unwrap()).unwrap();
    std::fs::write(&w2, shell_wrapper()).unwrap();
    std::fs::set_permissions(&w2, std::fs::Permissions::from_mode(0o700)).unwrap();
    let ino2 = std::fs::metadata(&w2).unwrap().ino();
    h2.server.ensure_started().unwrap();
    assert_eq!(std::fs::metadata(&w2).unwrap().ino(), ino2, "not replaced");
    h2.server.shutdown();
    let h3 = harness(api::MIN_VERSION);
    let w3 = h3.dir.path().join("opencode/writer-shell");
    std::fs::create_dir_all(w3.parent().unwrap()).unwrap();
    std::fs::write(&w3, "#!/bin/sh\nold\n").unwrap();
    std::fs::set_permissions(&w3, std::fs::Permissions::from_mode(0o755)).unwrap();
    h3.server.ensure_started().unwrap();
    assert_eq!(std::fs::read_to_string(&w3).unwrap(), shell_wrapper());
    assert_eq!(
        std::fs::metadata(&w3).unwrap().permissions().mode() & 0o777,
        0o700
    );
    h3.server.shutdown();
}

/// The gate judged the command as a POSIX shell reads it: only such a shell of the user's runs it.
#[cfg(unix)]
#[test]
fn the_wrapper_runs_the_users_shell_only_when_it_reads_posix() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let executable = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    };
    let wrapper = executable("writer-shell", &shell_wrapper());
    let ran = |shell: &str| {
        let stub = executable(shell, "#!/bin/sh\necho stub\n");
        let out = std::process::Command::new(&wrapper)
            .args(["-c", "echo $SHELL"])
            .env_clear()
            .env("WRITER_USER_SHELL", stub)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    assert_eq!(ran("zsh"), "stub");
    assert_eq!(ran("bash"), "stub");
    for other in ["fish", "tcsh", "nu"] {
        assert_eq!(ran(other), "/bin/sh", "{other}");
    }
}

/// A server started from a shell that is the wrapper itself would run the wrapper for ever: the
/// wrapper is never its own user shell.
#[cfg(unix)]
#[test]
fn a_shell_that_is_the_wrapper_itself_falls_back_to_sh() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let s = settings_in(dir.path());
    let env = isolated_env(
        [
            ("PATH", "/usr/bin:/bin"),
            ("SHELL", &*s.shell_wrapper.to_string_lossy()),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string())),
        "pw",
        &s,
        GlobalConfig::Loaded,
    );
    assert!(env.iter().all(|(k, _)| k != "WRITER_USER_SHELL"));
    std::fs::create_dir_all(s.shell_wrapper.parent().unwrap()).unwrap();
    std::fs::write(&s.shell_wrapper, shell_wrapper()).unwrap();
    std::fs::set_permissions(&s.shell_wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let out = std::process::Command::new(&s.shell_wrapper)
        .args(["-c", "echo ran $SHELL"])
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), "ran /bin/sh");
}

// ---------------------------------------------------------------------------------------------
// The user's own config, held off (ADR 2026-11-24)

fn user_doc(servers: serde_json::Value, policies: serde_json::Value) -> serde_json::Value {
    json!([{"type": "file", "path": "/never/read", "info": {
        "mcp": {"servers": servers}, "policies": policies}}])
}

fn on_switches(h: &Harness, mcp_on: &[&str], providers_off: &[&str]) {
    let (mcp_on, providers_off): (Vec<String>, Vec<String>) = (
        mcp_on.iter().map(|s| s.to_string()).collect(),
        providers_off.iter().map(|s| s.to_string()).collect(),
    );
    h.server.on_switches(Arc::new(move || Stored {
        mcp_on: mcp_on.clone(),
        providers_off: providers_off.clone(),
    }));
}

fn policy_resources(doc: &serde_json::Value, action: &str) -> Vec<String> {
    doc["policies"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["action"] == action)
        .map(|p| {
            format!(
                "{} {}",
                p["effect"].as_str().unwrap(),
                p["resource"].as_str().unwrap()
            )
        })
        .collect()
}

/// Fail closed, in order: the deny-all file is on disk at launch, `/api/info` is the first call,
/// the names step (`GET /api/config`) is the first location-scoped one, a document that changed
/// is read again, and only then the event stream opens.
#[test]
fn a_start_has_the_deny_all_file_on_disk_names_the_servers_then_reloads_before_the_stream() {
    let h = harness(api::MIN_VERSION);
    *h.launcher.config_reply.lock() = Some(user_doc(
        json!({"g-a": {"type": "local", "command": ["x"], "environment": {"K": "secret"}},
               "g-b": {"type": "remote", "url": "https://x", "headers": {"authorization": "secret"}}}),
        json!([]),
    ));
    on_switches(&h, &["g-a"], &[]);
    h.server.apply_config("{}").unwrap();
    h.server.ensure_started().unwrap();
    // the first launch found the lever on disk: deny all, Writer's, and the stored switch, with
    // no placeholder yet (no name of the user's is known before the names step)
    let at_launch: serde_json::Value =
        serde_json::from_str(h.launcher.config_at_launch.lock()[0].as_ref().unwrap()).unwrap();
    assert_eq!(
        policy_resources(&at_launch, "mcp.use"),
        ["deny *", "allow writer", "allow g-a"]
    );
    // only the reserved `writer` name, a placeholder here (this launch has no wiring of Writer's)
    let servers = at_launch["mcp"]["servers"].as_object().unwrap();
    assert!(servers.keys().all(|k| k == "writer"));
    let fake = h.launcher.current().server.clone();
    wait_for("the stream", 5, || fake.streams() == 1);
    let calls: Vec<String> = fake
        .requests()
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect();
    let at = |needle: &str| calls.iter().position(|c| c == needle).unwrap();
    assert_eq!(at("GET /api/info"), 0, "the one safe first call");
    assert!(at("GET /api/info") < at("GET /api/config"));
    assert!(at("GET /api/config") < at("POST /api/location/reload"));
    assert!(
        at("POST /api/location/reload") < at("GET /api/event"),
        "{calls:?}"
    );
    // the names are kept, off ones get a placeholder, the one switched on is allowed
    assert_eq!(h.server.mcp_known(), ["g-a", "g-b"]);
    let doc = written_doc(&h.dir.path().join("opencode/opencode.json"));
    assert_eq!(
        policy_resources(&doc, "mcp.use"),
        ["deny *", "allow writer", "allow g-a"]
    );
    assert_eq!(doc["mcp"]["servers"]["g-b"]["disabled"], true);
    assert!(doc["mcp"]["servers"].get("g-a").is_none());
    // none of the user's secrets reached the file
    assert!(
        !std::fs::read_to_string(h.dir.path().join("opencode/opencode.json"))
            .unwrap()
            .contains("secret")
    );
    assert_eq!(h.server.global_config(), Some(GlobalConfig::Loaded));
    h.server.shutdown();
}

/// Nothing new to say after the names step: no reload (a reload restarts every server).
#[test]
fn a_start_with_no_new_names_reloads_nothing() {
    let h = harness(api::MIN_VERSION);
    h.server.apply_config("{}").unwrap();
    h.server.ensure_started().unwrap();
    assert!(h
        .launcher
        .current()
        .server
        .find("POST", "/api/location/reload")
        .is_empty());
    h.server.shutdown();
}

/// A document of the user's with an `mcp.use` policy is applied after Writer's, so a server can
/// start once before Writer stops it: that process goes and the start runs on Writer's empty
/// config home, now and at every later start.
#[test]
fn a_users_mcp_policy_makes_the_start_run_without_their_config_and_say_so() {
    let dir_xdg = tempfile::tempdir().unwrap();
    let h = harness(api::MIN_VERSION);
    *h.launcher.config_reply.lock() = Some(user_doc(
        json!({"g-a": {"type": "local", "command": ["x"]}}),
        json!([{"action": "mcp.use", "resource": "g-a", "effect": "allow"}]),
    ));
    h.server.apply_config("{}").unwrap();
    h.server.ensure_started().unwrap();
    assert_eq!(h.launcher.launches(), 2, "the first process is replaced");
    assert!(
        h.launcher.processes.lock()[0].exited().is_some(),
        "and stopped"
    );
    assert_eq!(
        h.server.global_config(),
        Some(GlobalConfig::SkippedMcpPolicy)
    );
    let spec = h.launcher.specs.lock()[1].clone();
    let get = |k: &str| -> Vec<String> {
        spec.env
            .iter()
            .filter(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .collect()
    };
    assert_eq!(
        get("XDG_CONFIG_HOME"),
        [h.dir.path().join("opencode/xdg-config").to_string_lossy()]
    );
    assert_eq!(get("WRITER_USER_XDG_CONFIG_HOME"), ["/home/fake/.config"]);
    assert!(
        h.dir.path().join("opencode/xdg-config").is_dir(),
        "empty, Writer's own"
    );
    assert_eq!(
        std::fs::read_dir(h.dir.path().join("opencode/xdg-config"))
            .unwrap()
            .count(),
        0
    );
    // the names step did not run on the second process: nothing of the user's is known
    assert!(h.server.mcp_known().is_empty());
    assert!(h
        .launcher
        .current()
        .server
        .find("GET", "/api/config")
        .is_empty());
    // a crash and a restart: straight to the fallback, no second leak
    h.launcher.current().crash(1);
    wait_for("the crash", 5, || h.server.connection().is_none());
    h.server.ensure_started().unwrap();
    assert_eq!(h.launcher.launches(), 3);
    assert!(h
        .launcher
        .current()
        .server
        .find("GET", "/api/config")
        .is_empty());
    h.server.shutdown();
    drop(dir_xdg);
}

/// The user's own home and config home are inherited as they are and nothing is written under
/// them: Writer's files live in its own app data folder.
#[test]
fn the_users_home_and_config_home_are_inherited_and_never_written() {
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    let mut h = harness(api::MIN_VERSION);
    let (hp, xp) = (
        home.path().to_string_lossy().into_owned(),
        xdg.path().to_string_lossy().into_owned(),
    );
    let spawner = Spawner::detached();
    let io = Io::start(&spawner).unwrap();
    h.server = OpencodeServer::new(
        io,
        h.launcher.clone(),
        settings_in(h.dir.path()),
        Box::new(move || {
            vec![
                ("HOME".to_string(), hp.clone()),
                ("XDG_CONFIG_HOME".to_string(), xp.clone()),
                ("PATH".to_string(), "/usr/bin".to_string()),
            ]
        }),
    );
    h.server.apply_config("{}").unwrap();
    h.server.ensure_started().unwrap();
    h.server.reapply().unwrap();
    let spec = h.launcher.specs.lock()[0].clone();
    let get = |k: &str| {
        spec.env
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(get("HOME").as_deref(), Some(home.path().to_str().unwrap()));
    assert_eq!(
        get("XDG_CONFIG_HOME").as_deref(),
        Some(xdg.path().to_str().unwrap())
    );
    assert_eq!(get("OPENCODE_DISABLE_PROJECT_CONFIG").as_deref(), Some("1"));
    assert_eq!(get("OPENCODE_DISABLE_CLAUDE_CODE").as_deref(), Some("1"));
    assert_eq!(get("OPENCODE_DISABLE_AUTOUPDATE").as_deref(), Some("1"));
    h.server.shutdown();
    for dir in [home.path(), xdg.path()] {
        assert_eq!(
            std::fs::read_dir(dir).unwrap().count(),
            0,
            "{dir:?} is untouched"
        );
    }
}

/// The folder the first version kept for every start goes at the first start that does not need it.
#[test]
fn the_old_empty_config_home_is_removed_by_a_normal_start() {
    let h = harness(api::MIN_VERSION);
    let old = h.dir.path().join("opencode/xdg-config");
    std::fs::create_dir_all(&old).unwrap();
    h.server.ensure_started().unwrap();
    assert!(!old.exists());
    h.server.shutdown();
}

/// A switch changed: the file is rendered again from the same document and the running server
/// reads it again, once (a reload restarts every server).
#[test]
fn a_switch_renders_the_config_again_and_the_server_reads_it_once() {
    let h = harness(api::MIN_VERSION);
    let on: Arc<Mutex<Vec<String>>> = Arc::default();
    let source = Arc::clone(&on);
    h.server.on_switches(Arc::new(move || Stored {
        mcp_on: source.lock().clone(),
        providers_off: Vec::new(),
    }));
    *h.launcher.config_reply.lock() = Some(user_doc(json!({"g-a": {}, "g-b": {}}), json!([])));
    h.server.apply_config("{\"v\":1}").unwrap();
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    let file = h.dir.path().join("opencode/opencode.json");
    let reloads = || fake.find("POST", "/api/location/reload").len();
    let after_start = reloads();
    // nothing changed: nothing is written or read
    h.server.reapply().unwrap();
    assert_eq!(reloads(), after_start);
    *on.lock() = vec!["g-b".to_string()];
    h.server.reapply().unwrap();
    assert_eq!(reloads(), after_start + 1);
    let doc = written_doc(&file);
    assert_eq!(doc["v"], 1, "the document the callers built is kept");
    assert_eq!(
        policy_resources(&doc, "mcp.use"),
        ["deny *", "allow writer", "allow g-b"]
    );
    assert!(doc["mcp"]["servers"].get("g-b").is_none());
    assert_eq!(doc["mcp"]["servers"]["g-a"]["disabled"], true);
    // a provider switch is the same path
    h.server.on_switches(Arc::new(|| Stored {
        mcp_on: vec!["g-b".to_string()],
        providers_off: vec!["fake-b".to_string()],
    }));
    h.server.reapply().unwrap();
    assert_eq!(
        policy_resources(&written_doc(&file), "provider.use"),
        ["deny fake-b"]
    );
    h.server.shutdown();
}

/// Before the first `apply_config` there is nothing to render again: the next start does.
#[test]
fn a_reapply_before_any_config_does_nothing() {
    let h = harness(api::MIN_VERSION);
    h.server.reapply().unwrap();
    assert!(!h.dir.path().join("opencode/opencode.json").exists());
}

fn reload_answers_500(fake: &FakeServer) {
    *fake.shared.handler.lock() = Some(Box::new(|q: &Req| {
        (q.path == "/api/location/reload").then(|| (500, json!({"_tag": "Boom"})))
    }));
}

/// A switch written after the process was launched but before its start ended is read: the
/// process loaded the file as it was at launch, and nothing else would tell it.
#[test]
fn a_switch_written_between_the_launch_and_the_names_step_still_applies() {
    let h = harness(api::MIN_VERSION);
    *h.launcher.delays.lock() = vec![("/api/config".into(), Duration::from_millis(600))];
    let on: Arc<Mutex<Vec<String>>> = Arc::default();
    let source = Arc::clone(&on);
    h.server.on_switches(Arc::new(move || Stored {
        mcp_on: source.lock().clone(),
        providers_off: Vec::new(),
    }));
    h.server.apply_config("{}").unwrap();
    let server = Arc::clone(&h.server);
    let start = std::thread::spawn(move || server.ensure_started().map(|_| ()));
    wait_for("the launch", 5, || h.launcher.launches() == 1);
    std::thread::sleep(Duration::from_millis(150));
    *on.lock() = vec!["g-a".to_string()];
    h.server.reapply().unwrap();
    start.join().unwrap().unwrap();
    let fake = h.launcher.current().server.clone();
    assert!(
        !fake.find("POST", "/api/location/reload").is_empty(),
        "read again"
    );
    let doc = written_doc(&h.dir.path().join("opencode/opencode.json"));
    assert_eq!(
        policy_resources(&doc, "mcp.use"),
        ["deny *", "allow writer", "allow g-a"]
    );
    h.server.shutdown();
}

/// A switch made while a turn runs waits for the turn and is read when it ends.
#[test]
fn a_switch_during_a_running_turn_applies_after_the_turn() {
    let h = harness(api::MIN_VERSION);
    let on: Arc<Mutex<Vec<String>>> = Arc::default();
    let source = Arc::clone(&on);
    h.server.on_switches(Arc::new(move || Stored {
        mcp_on: source.lock().clone(),
        providers_off: Vec::new(),
    }));
    h.server.apply_config("{}").unwrap();
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    wait_for("the stream", 5, || fake.streams() == 1);
    let reloads = || fake.find("POST", "/api/location/reload").len();
    let before = reloads();
    fake.emit(&exec_event("session.execution.started", "ses_a"));
    wait_for("the event", 5, || h.server.running_turns() == 1);
    *on.lock() = vec!["g-a".to_string()];
    h.server.reapply().unwrap();
    let file = h.dir.path().join("opencode/opencode.json");
    assert!(policy_resources(&written_doc(&file), "mcp.use").contains(&"allow g-a".to_string()));
    assert_eq!(reloads(), before, "the turn is not cut");
    fake.emit(&exec_event("session.execution.succeeded", "ses_a"));
    wait_for("the reload", 5, || reloads() == before + 1);
    h.server.shutdown();
}

/// A reload that a turn held and that the server then refuses leaves the process on the old file:
/// it is stopped, so the next start reads the file.
#[test]
fn a_reload_the_server_refuses_stops_it_so_the_next_start_reads_the_file() {
    let h = harness(api::MIN_VERSION);
    h.server.apply_config("{\"v\":1}").unwrap();
    h.server.ensure_started().unwrap();
    let fake = h.launcher.current().server.clone();
    wait_for("the stream", 5, || fake.streams() == 1);
    reload_answers_500(&fake);
    fake.emit(&exec_event("session.execution.started", "ses_a"));
    wait_for("the event", 5, || h.server.running_turns() == 1);
    h.server.apply_config("{\"v\":2}").unwrap();
    fake.emit(&exec_event("session.execution.succeeded", "ses_a"));
    wait_for("the process to stop", 10, || {
        h.launcher.current().exited().is_some()
    });
    assert!(h.server.connection().is_none());
    h.server.ensure_started().unwrap();
    assert_eq!(h.launcher.launches(), 2);
    assert_eq!(
        h.launcher.config_at_launch.lock()[1]
            .as_ref()
            .map(|t| serde_json::from_str::<serde_json::Value>(t).unwrap()["v"].clone()),
        Some(json!(2)),
        "the new process reads the file as it is"
    );
    h.server.shutdown();
}

/// Is `program` a file a test made in the temporary folder?
pub(super) fn is_a_tests_own(program: &std::path::Path) -> bool {
    let temp = std::env::temp_dir().canonicalize();
    matches!((program.canonicalize(), temp), (Ok(p), Ok(t)) if p.starts_with(&t))
}

/// A server of `id`'s host as `Servers::make` builds it, started and stopped again, and its folder:
/// Writer's own files, with the plugin the config names and the launcher both start.
#[cfg(unix)]
fn files_of_a_host(id: &crate::spawn_identity::SpawnIdentity) -> std::path::PathBuf {
    let bin = crate::agent::cli_launcher::dir_for(Some(id), &id.data_dir).unwrap();
    let files = ChildFiles::new(Some(id), &id.data_dir).unwrap();
    let dir = files.dir().join(FOLDER);
    let settings = ServerSettings {
        files,
        app_data: id.data_dir.clone(),
        host: HostKind::Host,
        config_file: dir.join("vault.json"),
        config_home: dir.join(CONFIG_HOME_NAME),
        shell_wrapper: dir.join(SHELL_WRAPPER_NAME),
        ..settings_in(&id.data_dir)
    };
    let io = Io::start(&Spawner::detached()).unwrap();
    let launcher = FakeLauncher::new(api::MIN_VERSION);
    let agents_own = id.env.clone();
    let server = OpencodeServer::new(
        io,
        launcher.clone(),
        settings,
        Box::new(move || agents_own.clone()),
    );
    let entry = json!({"type": "local", "command": [bin.join("writer"), "mcp"],
        "environment": {"WRITER_VAULT": "/v"}});
    let config = json!({"mcp": {"servers": {"writer": entry}}});
    server.apply_config(&config.to_string()).unwrap();
    server.ensure_started().unwrap();
    // the config home the agent writes is not the one it is started with
    assert_eq!(server.global_config(), Some(GlobalConfig::SkippedOnServer));
    let spec = launcher.specs.lock()[0].clone();
    let home = spec.env.iter().filter(|(k, _)| k == "XDG_CONFIG_HOME");
    let home: Vec<&str> = home.map(|(_, v)| v.as_str()).collect();
    assert_eq!(home, [dir.join(CONFIG_HOME_NAME).to_str().unwrap()]);
    // the tools are the host's, not those of the thread that writes them (this one is no host's)
    let plugin = std::fs::read_to_string(dir.join("vault.tools/server.js")).unwrap();
    assert!(plugin.contains("const TOOLS = [];"), "{plugin}");
    assert!(!dir.join("vault.tools/tool-key").exists());
    server.shutdown();
    dir
}

/// What the program of a host reads, in the folder [`files_of_a_host`] gives, as a shell sees it.
#[cfg(unix)]
const READS: [&str; 5] = [
    "cat \"$1/vault.json\"",
    "cat \"$1/vault.tools/server.js\"",
    "test -x \"$1/writer-shell\" && cat \"$1/writer-shell\"",
    "ls \"$1/xdg-config/opencode\"",
    "test -L \"$1/../bin/writer\"",
];

/// Every file of a host's server is where its user reads it (the uids are the next test's).
#[cfg(unix)]
#[test]
fn a_hosts_server_has_its_files_where_its_user_reads_them() {
    use crate::spawn_identity::{run_as_agent, tests_support};
    let tmp = tests_support::host_test_tempdir();
    let id = tests_support::identity_for_current_user(&tmp.path().join("writer"));
    tests_support::host_identity_dirs(&id).unwrap();
    let dir = files_of_a_host(&id);
    assert_eq!(dir, id.shared_dir.join("opencode"));
    for script in READS {
        let out = run_as_agent(&id, script, &[dir.as_os_str()], Duration::from_secs(30)).unwrap();
        assert!(out.status.success(), "{script}");
    }
}

/// The program's user reads every file Writer gave it and changes none (the image's own users).
#[cfg(unix)]
#[test]
fn the_agent_reads_opencodes_files_and_changes_none_of_them() {
    use crate::spawn_identity::{run_as_agent, tests_support, SpawnIdentity};
    if !tests_support::skip_unless_host_ids(
        "the_agent_reads_opencodes_files_and_changes_none_of_them",
    ) {
        return;
    }
    let tmp = tests_support::host_test_tempdir();
    let id = SpawnIdentity::for_host_data_dir(&tmp.path().join("writer"));
    let dir = files_of_a_host(&id);
    let files = [
        dir.join("vault.json"),
        dir.join("vault.tools/server.js"),
        dir.join("writer-shell"),
    ];
    for file in files {
        // the host's own group on the image; root runs this test with another
        std::os::unix::fs::chown(file, None, Some(id.gid)).unwrap();
    }
    let args = [dir.as_os_str()];
    let agent = |script: &str| run_as_agent(&id, script, &args, Duration::from_secs(30)).unwrap();
    for script in READS {
        assert!(agent(script).status.success(), "{script}");
    }
    // SAFETY: geteuid is an always-safe libc call.
    if unsafe { libc::geteuid() } == id.uid {
        return; // the agent itself runs the test: it owns the folder
    }
    for script in [
        "echo x >> \"$1/vault.json\"",
        "echo x >> \"$1/vault.tools/server.js\"",
        "echo x >> \"$1/writer-shell\"",
        "echo x > \"$1/xdg-config/opencode/opencode.json\"",
        "rm -f \"$1/vault.json\"",
        "echo x > \"$1/new\"",
        "ln -sfn /bin/sh \"$1/../bin/writer\"",
        "mv \"$1\" \"$1.old\"",
    ] {
        assert!(!agent(script).status.success(), "{script}");
    }
}
