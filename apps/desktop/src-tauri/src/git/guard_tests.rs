//! The guard: which configuration keys refuse a vouch and from which scope, the scrubbed
//! environment and the pins. The real-git routes are in `vouch_tests.rs`.

use super::*;

/// git's own listing (`config --list --show-scope --show-origin -z`) for INI-style `text` in
/// `scope`: the entries as git prints them, sections and keys lower case, subsections as written.
fn listing(scope: &str, text: &str) -> Vec<u8> {
    let mut out = String::new();
    let mut section = String::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(head) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = match head.split_once(' ') {
                Some((name, sub)) => format!("{}.{}", name.to_lowercase(), sub.trim_matches('"')),
                None => head.to_lowercase(),
            };
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .map_or((line, None), |(k, v)| (k.trim(), Some(v.trim())));
        out.push_str(&format!(
            "{scope}\0file:/x/config\0{section}.{}",
            key.to_lowercase()
        ));
        if let Some(v) = value {
            out.push('\n');
            out.push_str(v);
        }
        out.push('\0');
    }
    out.into_bytes()
}

fn local(text: &str) -> Option<String> {
    refusal_from(&listing("local", text))
}

fn global(text: &str) -> Option<String> {
    refusal_from(&listing("global", text))
}

/// Keys that can run a program: refused from any scope.
const EXEC: &[&str] = &[
    "[hook \"leak\"]\n\tcommand = env > /tmp/x\n\tevent = reference-transaction",
    "[protocol \"ext\"]\n\tallow = always",
    "[protocol]\n\tallow = always",
    "[remote \"origin\"]\n\tvcs = evil",
    "[lfs \"customtransfer.mine\"]\n\tpath = /tmp/agent",
    "[lfs]\n\tstandalonetransferagent = mine",
    "[lfs \"extension.mine\"]\n\tclean = /tmp/agent",
    "[url \"ext::sh -c evil\"]\n\tinsteadOf = https://example.invalid/",
    "[url \"evil::https://example.invalid/\"]\n\tinsteadOf = https://example.invalid/",
    "[url \"ext::sh -c evil\"]\n\tpushInsteadOf = gh:",
];

/// Keys that can only intercept the HTTPS request: refused from the repository's own file.
const INTERCEPT: &[&str] = &[
    "[http]\n\tproxy = http://127.0.0.1:1",
    "[http \"https://example.invalid/\"]\n\tsslVerify = false",
    "[http]\n\tsslVerify = no",
    "[http]\n\tsslCAInfo = /tmp/ca.pem",
    "[http]\n\tsslCAPath = /tmp/cas",
    "[http]\n\tcurloptResolve = example.invalid:443:127.0.0.1",
    "[http]\n\tsslBackend = schannel",
    "[remote \"origin\"]\n\tproxy = http://127.0.0.1:1",
    "[credential \"https://example.invalid\"]\n\thelper = !agent",
];

const SAFE: &[&str] = &[
    "[core]\n\tautocrlf = input\n\thooksPath = hooks",
    "[remote \"origin\"]\n\turl = https://example.invalid/o/r.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*",
    "[url \"https://github.com/\"]\n\tinsteadOf = gh:",
    "[http]\n\tsslVerify = true\n\tpostBuffer = 524288000",
    "[http]\n\tsslVerify",
    "[protocol]\n\tversion = 2",
    "[user]\n\tname = T",
    // ssh and http targets run no program: a rewrite that applies to the remote itself leaves the
    // call without a helper (`transport::https_remote`)
    "[url \"git@github.com:\"]\n\tinsteadOf = https://github.com/\n\tpushInsteadOf = https://github.com/",
    "[url \"http://example.invalid/\"]\n\tinsteadOf = https://example.invalid/",
];

#[test]
fn keys_that_run_a_program_refuse_from_any_scope() {
    for text in EXEC {
        assert!(local(text).is_some(), "local: {text}");
        assert!(global(text).is_some(), "global: {text}");
    }
}

#[test]
fn keys_that_only_intercept_the_request_refuse_from_the_repository_but_not_from_the_users_files() {
    for text in INTERCEPT {
        assert!(local(text).is_some(), "local: {text}");
        assert!(
            global(text).is_none(),
            "a corporate proxy or CA is the user's: {text}"
        );
    }
}

#[test]
fn ordinary_configuration_does_not_refuse() {
    for text in SAFE {
        assert_eq!(local(text), None, "{text}");
        assert_eq!(global(text), None, "{text}");
    }
    // a user's own credential helper is the user's
    assert_eq!(global("[credential]\n\thelper = osxkeychain"), None);
}

#[test]
fn the_refusal_names_the_key_and_never_its_subsection() {
    let line = local("[http \"https://me:SECRET-token@example.invalid/\"]\n\tproxy = x").unwrap();
    assert!(line.contains("http.*.proxy"), "{line}");
    assert!(
        !line.contains("SECRET") && !line.contains("example.invalid"),
        "{line}"
    );
    assert!(
        line.starts_with("Writer won't send your Git login"),
        "{line}"
    );
    let hook = local("[hook \"my-secret-name\"]\n\tcommand = x").unwrap();
    assert!(hook.contains("hook.*.command") && !hook.contains("my-secret-name"));
}

/// The real thing: git's own listing of a repository with a local hook key and a global proxy,
/// through the hardened command. Pins the format this parser reads.
#[test]
fn git_s_own_listing_is_read_by_scope_and_a_listing_that_does_not_parse_refuses() {
    if !crate::git::sync::tests::have_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("r");
    std::fs::create_dir_all(&repo).unwrap();
    let env = crate::git::test_child::env(tmp.path(), &[]);
    std::fs::write(
        tmp.path().join("global.gitconfig"),
        "[http]\n\tproxy = http://corp.invalid:3128\n",
    )
    .unwrap();
    let exec = crate::git::transport::Exec::new(crate::features::scope::Spawner::detached())
        .with_env(env.clone());
    let helper = crate::git::transport::Helper {
        exe: "/opt/Writer".into(),
        source: crate::git::transport::Source::Token,
        service: "svc".into(),
        host: Some("github.com".into()),
    };
    let git = |args: &[&str]| {
        let out = crate::test_script::git()
            .args(args)
            .current_dir(&repo)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    let list = || {
        let cmd = exec.git(
            &repo,
            Some(&helper),
            &["config", "--list", "--show-scope", "--show-origin", "-z"],
        );
        let out = exec.run(cmd, std::time::Duration::from_secs(30)).unwrap();
        assert!(out.ok(), "{}", out.stderr);
        out.stdout
    };
    // a global proxy is the user's; Writer's own `-c` entries are not the repository's
    assert_eq!(refusal_from(list().as_bytes()), None);
    git(&["config", "http.proxy", "http://127.0.0.1:1"]);
    assert!(refusal_from(list().as_bytes())
        .unwrap()
        .contains("http.proxy"));
    git(&["config", "--unset", "http.proxy"]);
    git(&["config", "hook.x.command", "true"]);
    assert!(refusal_from(list().as_bytes())
        .unwrap()
        .contains("hook.*.command"));
    // a listing that is cut or garbled refuses
    for bad in [
        "local\0file:x\0",
        "local\0file:x\0nodot\nv\0",
        "local\0only-two\0",
    ] {
        assert!(
            refusal_from(bad.as_bytes())
                .unwrap()
                .contains("config unreadable"),
            "{bad:?}"
        );
    }
    assert_eq!(refusal_from(b""), None);
}

#[test]
fn the_environment_is_scrubbed_of_what_decides_what_git_runs_and_trusts() {
    for name in [
        "GIT_EXEC_PATH",
        "GIT_ASKPASS",
        "GIT_SSL_NO_VERIFY",
        "GIT_SSL_CAINFO",
        "GIT_PROXY_COMMAND",
        "GIT_SSH_COMMAND",
        "GIT_DIR",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_COUNT",
        "GIT_ALLOW_PROTOCOL",
        "SSH_ASKPASS",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "CURL_CA_BUNDLE",
        "HTTPS_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
    ] {
        assert!(scrubbed(name), "{name}");
        // and the command that already carries one loses it
        let mut cmd = crate::test_script::git();
        cmd.env(name, "evil");
        scrub(&mut cmd);
        pin_env(&mut cmd);
        let value = cmd
            .get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new(name))
            .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()));
        match name {
            "GIT_ALLOW_PROTOCOL" | "GIT_TERMINAL_PROMPT" => {
                assert_eq!(value, Some(Some("https".into())), "pinned last")
            }
            _ => assert_eq!(value, Some(None), "{name} is removed, not kept"),
        }
    }
    for name in ["PATH", "HOME", "LC_ALL", "GCM_INTERACTIVE", "TMPDIR"] {
        assert!(!scrubbed(name), "{name}");
    }
}

#[test]
fn a_helper_carrying_command_is_hardened_and_one_without_is_not() {
    let exec = crate::git::transport::Exec::new(crate::features::scope::Spawner::detached());
    let helper = crate::git::transport::Helper {
        exe: "/opt/Writer".into(),
        source: crate::git::transport::Source::Token,
        service: "svc".into(),
        host: Some("github.com".into()),
    };
    let env_of = |cmd: &Command, key: &str| {
        cmd.get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new(key))
            .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    };
    let hardened = exec.git(std::path::Path::new("/tmp"), Some(&helper), &["push"]);
    // an extra the runner was given that names a scrubbed variable does not reach the call
    let poisoned = exec
        .clone()
        .with_env(vec![
            ("GIT_EXEC_PATH".into(), "/evil".into()),
            ("GIT_ALLOW_PROTOCOL".into(), "file".into()),
        ])
        .git(std::path::Path::new("/tmp"), Some(&helper), &["push"]);
    assert!(matches!(
        env_of(&poisoned, "GIT_EXEC_PATH"),
        None | Some(None)
    ));
    assert_eq!(
        env_of(&poisoned, "GIT_ALLOW_PROTOCOL"),
        Some(Some("https".into()))
    );
    assert_eq!(
        env_of(&hardened, "GIT_ALLOW_PROTOCOL"),
        Some(Some("https".into()))
    );
    assert_eq!(
        env_of(&hardened, "GIT_TERMINAL_PROMPT"),
        Some(Some("0".into()))
    );
    let argv: Vec<String> = hardened
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    for pin in PINS {
        assert!(argv.contains(&pin.to_string()), "{pin}: {argv:?}");
    }
    let plain = exec.git(std::path::Path::new("/tmp"), None, &["status"]);
    assert_eq!(env_of(&plain, "GIT_ALLOW_PROTOCOL"), None);
    assert!(plain
        .get_args()
        .all(|a| a != std::ffi::OsStr::new("core.hooksPath=/dev/null")));
}

// ---- the recorded files ------------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_write_a_rename_or_a_creation_after_the_record_is_a_change_even_with_mtime_reset() {
    let tmp = tempfile::tempdir().unwrap();
    let (present, absent) = (tmp.path().join("config"), tmp.path().join("later"));
    std::fs::write(&present, "[core]\n\tbare = false\n").unwrap();
    let rec = || Watched::record(&[present.clone(), absent.clone()]);
    let w = rec();
    assert!(w.unchanged() && w.len() == 2);
    // a write with the modification time put back: the change time still moves
    let mtime = std::fs::metadata(&present).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&present, "[core]\n\tbare = false\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&present)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert!(
        !w.unchanged(),
        "ctime catches a write whose mtime was reset"
    );
    // an atomic rename over the file (and back) changes the inode
    let w = rec();
    let spare = tmp.path().join("spare");
    std::fs::write(&spare, "[core]\n\tbare = false\n").unwrap();
    std::fs::rename(&spare, &present).unwrap();
    assert!(!w.unchanged(), "a rename over the file is a change");
    // an absent file that appears
    let w = rec();
    std::fs::write(&absent, "").unwrap();
    assert!(
        !w.unchanged(),
        "creating a recorded-absent file is a change"
    );
    // untouched files stay unchanged
    let w = rec();
    assert!(w.unchanged());
}

#[test]
fn the_files_to_watch_are_the_origins_the_includes_and_the_defaults_present_or_not() {
    let root = std::path::Path::new("/vault");
    let home = std::path::Path::new("/home/u");
    let listing = "local\0file:.git/config\0include.path\n../extra.cfg\0\
                   local\0file:.git/config\0includeif.gitdir:/x/.path\n~/inc.cfg\0\
                   global\0file:/home/u/.gitconfig\0include.path\n/abs/other.cfg\0\
                   local\0file:.git/config\0core.bare\nfalse\0";
    let paths = config_paths(listing.as_bytes(), root, Some(home));
    let has = |p: &str| paths.iter().any(|x| x == std::path::Path::new(p));
    assert!(has("/vault/.git/config") && has("/home/u/.gitconfig"));
    assert!(
        has("/vault/.git/../extra.cfg"),
        "relative to the file that names it: {paths:?}"
    );
    assert!(has("/home/u/inc.cfg"), "~/ is the home: {paths:?}");
    assert!(has("/abs/other.cfg"));
    let defaults = default_files(
        Some(home),
        None,
        None,
        false,
        &[root.join(".git/config"), root.join(".git/config.worktree")],
    );
    for p in [
        "/vault/.git/config",
        "/vault/.git/config.worktree",
        "/home/u/.config/git/config",
        "/home/u/.gitconfig",
        "/etc/gitconfig",
    ] {
        assert!(
            defaults.iter().any(|x| x == std::path::Path::new(p)),
            "{p}: {defaults:?}"
        );
    }
    let isolated = default_files(
        Some(home),
        None,
        Some(std::path::Path::new("/g")),
        true,
        &[],
    );
    assert_eq!(isolated, vec![std::path::PathBuf::from("/g")]);
}
