//! What a headless host's git may not do: the environment, the program, the configuration and the
//! remotes of every call, with a login and without one. Nothing here reaches a network: git is a script
//! that writes down what it was given, or the real one on a bare repository of this disk.

use super::*;
use crate::git::host_rig::Rig;
use crate::git::{config_write, test_child};
use std::os::unix::fs::PermissionsExt;

const URL: &str = "https://forge.test/ada/vault.git";

fn git_dir() -> &'static Path {
    crate::test_script::git_dir().unwrap()
}

fn program(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    crate::test_script::write_program(path, text);
}

/// A served vault with a history and a remote, and a git that notes every call in `calls` and answers
/// a fetch and a push itself.
struct Fixture {
    rig: Rig,
    calls: PathBuf,
    exec: Exec,
}

fn fixture() -> Fixture {
    let rig = Rig::new();
    rig.write("Plan.md", "one\n");
    rig.init();
    rig.commit().unwrap();
    config_write::set_remote(&rig.root, REMOTE, URL).unwrap();
    let (bin, calls) = (rig.outside.join("bin"), rig.outside.join("calls"));
    program(
        &bin.join("git"),
        &format!(
            "#!/bin/sh\n{{ echo \"ARGV $*\"; env; pwd; }} >> '{}'\ncase \" $* \" in *' fetch '*|*' push '*) exit 0;; esac\nexec '{}/git' \"$@\"\n",
            calls.display(),
            git_dir().display()
        ),
    );
    let exec = Exec::new(Spawner::detached()).with_path_prefix(vec![bin]);
    Fixture { rig, calls, exec }
}

impl Fixture {
    fn fetch(&self) -> Result<Output, TransportError> {
        self.exec.run_git(
            &self.rig.root,
            None,
            &["fetch", "-q", REMOTE],
            QUICK_TIMEOUT,
        )
    }

    fn config(&self, section: &str, sub: Option<&str>, key: &str, value: &str) {
        let entry = config_write::Entry {
            section,
            subsection: sub,
            key,
            value,
        };
        config_write::set_local(&self.rig.root, &[entry]).unwrap();
    }

    fn fetched(&self) -> bool {
        std::fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .any(|l| l.starts_with("ARGV") && l.contains(" fetch "))
    }
}

/// The whole environment of a call is Writer's list; nothing is inherited, a login or not.
#[test]
fn a_hosts_git_gets_an_environment_of_its_own() {
    let f = fixture();
    let exec = f.exec.clone().with_env(vec![
        ("GIT_EXEC_PATH".into(), "/evil".into()),
        ("GIT_ASKPASS".into(), "/evil".into()),
        ("SSH_ASKPASS".into(), "/evil".into()),
        ("HTTPS_PROXY".into(), "http://evil.test".into()),
        ("SECRET_OF_THE_HOST".into(), "x".into()),
    ]);
    let helper = Helper {
        exe: "/opt/writer".into(),
        source: Source::Token,
        host: None,
    };
    let base = f.rig.git_dir().parent().unwrap().to_path_buf();
    for helper in [None, Some(&helper)] {
        let cmd = exec.git(&f.rig.root, helper, &["fetch"]);
        let env: std::collections::BTreeMap<String, String> = cmd
            .get_envs()
            .map(|(k, v)| {
                let text = |s: &std::ffi::OsStr| s.to_string_lossy().into_owned();
                (text(k), text(v.expect("nothing is only taken away")))
            })
            .collect();
        let names: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "GIT_ALLOW_PROTOCOL",
                "GIT_ATTR_NOSYSTEM",
                "GIT_CONFIG_GLOBAL",
                "GIT_CONFIG_NOSYSTEM",
                "GIT_DIR",
                "GIT_TERMINAL_PROMPT",
                "GIT_WORK_TREE",
                "HOME",
                "LC_ALL",
                "NO_COLOR",
                "PATH"
            ]
        );
        assert_eq!(env["GIT_ALLOW_PROTOCOL"], "https");
        assert_eq!(env["GIT_CONFIG_GLOBAL"], "/dev/null");
        assert_eq!(Path::new(&env["GIT_DIR"]), f.rig.git_dir());
        assert_eq!(Path::new(&env["HOME"]), base);
        assert_eq!(cmd.get_current_dir(), Some(base.as_path()));
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy()).collect();
        for pin in guard::PINS.iter().chain(&guard::HOST_PINS) {
            assert!(args.iter().any(|a| a == pin), "{pin}");
        }
        assert!(args.iter().any(|a| a == "credential.helper="));
    }
    // and what a child really has: `env` as it was started, with none of this process's own
    f.fetch().unwrap();
    let seen = std::fs::read_to_string(&f.calls).unwrap();
    assert!(
        !seen.contains("CARGO") && !seen.contains("SECRET_OF_THE_HOST"),
        "{seen}"
    );
    // (`sh` adds the two of its own)
    for line in seen
        .lines()
        .filter(|l| l.contains('=') && !l.starts_with("ARGV"))
    {
        let name = line.split('=').next().unwrap();
        assert!(
            name.starts_with("GIT_")
                || ["HOME", "LC_ALL", "NO_COLOR", "PATH", "PWD", "SHLVL", "_"].contains(&name)
                || name.starts_with("__CF"),
            "{line}"
        );
    }
}

/// A program in a folder that somebody but root may write, in the vault or by a relative name, is not
/// the one that runs on a server: the agents of one started by hand are the host's own user.
#[test]
fn a_planted_program_is_never_the_one_that_runs() {
    if super::this_user() == super::ROOT {
        return; // every folder of this test would be root's
    }
    let f = fixture();
    let vault_bin = f.rig.root.join("bin");
    let open_bin = f.rig.outside.join("open");
    let good_bin = f.rig.outside.join("good");
    for dir in [&vault_bin, &open_bin, &good_bin] {
        program(&dir.join("ssh-add"), "#!/bin/sh\nexit 0\n");
        program(&dir.join("only-mine"), "#!/bin/sh\nexit 0\n");
    }
    let mode = |dir: &Path, m| {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(m)).unwrap();
    };
    mode(&good_bin, 0o755);
    for open in [0o777, 0o775, 0o757] {
        mode(&open_bin, open);
        let path = std::env::join_paths([
            &good_bin,
            Path::new("bin"),
            &vault_bin,
            &open_bin,
            Path::new("/usr/bin"),
        ])
        .unwrap()
        .into_string()
        .unwrap();
        let system = [Path::new("/usr/bin"), Path::new("/bin")];
        let exec = Exec::new(Spawner::detached()).with_env(vec![("PATH".into(), path)]);
        let host = exec.clone().on(crate::features::HostKind::Host);
        // the search itself, and what a child is given
        assert_eq!(host.host_path(&f.rig.root), system, "{open:o}");
        let cmd = host.git(&f.rig.root, None, &["fetch"]);
        let path = cmd.get_envs().find(|(k, _)| *k == "PATH").unwrap().1;
        let dirs: Vec<PathBuf> = std::env::split_paths(path.unwrap()).collect();
        assert_eq!(dirs, system);
        let found = host.host_program(&f.rig.root, "ssh-add");
        assert!(found.is_none_or(|p| p.starts_with("/usr/bin") || p.starts_with("/bin")));
        assert_eq!(host.host_program(&f.rig.root, "only-mine"), None);
        // the user alone on their own computer: after the system's, and never one others may write
        let own = exec
            .on(crate::features::HostKind::Desktop)
            .host_path(&f.rig.root);
        assert_eq!(own, [system[0], system[1], &good_bin], "{open:o}");
    }
    // none anywhere: "not installed", never a search of the process's own path
    let none = Exec::new(Spawner::detached()).with_only_path(vec![f.rig.root.join("nothing")]);
    let out = none.run_git(&f.rig.root, None, &["fetch"], QUICK_TIMEOUT);
    assert_eq!(out.unwrap_err().kind, Kind::NoGit);
}

/// Every key that runs a program or redirects a request stops the call before it starts, with no
/// login in play.
#[test]
fn every_refused_config_key_stops_a_hosts_call() {
    let cases: &[(&str, Option<&str>, &str, &str)] = &[
        ("hook", Some("x"), "command", "touch /tmp/x"),
        ("protocol", Some("ext"), "allow", "always"),
        ("remote", Some("origin"), "vcs", "evil"),
        ("remote", Some("origin"), "proxy", "http://evil.test"),
        ("lfs", None, "standalonetransferagent", "evil"),
        ("lfs", Some("customtransfer.x"), "path", "evil"),
        ("lfs", Some("extension.x"), "clean", "evil"),
        (
            "url",
            Some("ext::sh -c x %S "),
            "insteadOf",
            "https://other.test/",
        ),
        (
            "url",
            Some("evil::https://x"),
            "pushInsteadOf",
            "https://other.test/",
        ),
        ("http", None, "proxy", "http://evil.test"),
        (
            "http",
            Some("https://forge.test"),
            "proxy",
            "http://evil.test",
        ),
        ("http", None, "sslVerify", "false"),
        ("http", None, "sslCAInfo", "/x"),
        ("http", None, "sslCAPath", "/x"),
        ("http", None, "curloptResolve", "forge.test:443:127.0.0.1"),
        ("http", None, "sslBackend", "x"),
        ("credential", None, "helper", "store"),
        ("credential", Some("https://forge.test"), "helper", "!evil"),
    ];
    for (section, sub, key, value) in cases {
        let f = fixture();
        f.config(section, *sub, key, value);
        let err = f.fetch().expect_err(key);
        assert!(
            err.line
                .to_ascii_lowercase()
                .contains(&key.to_ascii_lowercase()),
            "{key}: {}",
            err.line
        );
        assert!(!f.fetched(), "{section}.{key}");
    }
    let f = fixture();
    f.fetch().unwrap();
    assert!(f.fetched(), "the control");
}

const REFUSED_URLS: &[&str] = &[
    "http://forge.test/ada/vault.git",
    "ssh://git:pw@forge.test/ada/vault.git",
    "git@work:ada/vault.git",
    "git://forge.test/ada/vault.git",
    "file:///srv/vault.git",
    "/srv/vault.git",
    "../vault.git",
    "ext::sh -c touch% /tmp/x",
    "evil::https://forge.test/ada/vault.git",
    "ftp://forge.test/x",
    "HTTPS//forge.test/x",
    "https://",
    "https:///ada/vault.git",
    "https://ada@forge.test/vault.git",
    "https://ada:pw@forge.test/vault.git",
    "https://-oProxyCommand=x/vault.git",
    "https://forge.test/a b",
    "https://forge.test/a\nb",
    "https://forge.test\\@evil.test/x",
    "--upload-pack=touch",
    "",
];

#[test]
fn a_host_takes_no_remote_but_https_and_ssh() {
    let f = fixture();
    let t = Transport {
        exec: &f.exec,
        root: &f.rig.root,
        helper: None,
        secrets: Vec::new(),
    };
    for url in REFUSED_URLS {
        let err = t.set_remote(url).expect_err(url);
        assert!(
            !err.line.contains("pw") && !err.line.contains("forge"),
            "{}",
            err.line
        );
        assert_eq!(t.try_remote_url().unwrap().as_deref(), Some(URL), "{url}");
    }
    t.set_remote("https://forge.test:8443/ada/vault").unwrap();
    // one that is in the config all the same (or that a rewrite makes) is met again at the call
    for url in REFUSED_URLS
        .iter()
        .filter(|u| !u.is_empty() && !u.contains('\n'))
    {
        f.config("remote", Some("origin"), "url", url);
        assert!(f.fetch().is_err(), "{url}");
        assert!(!f.fetched(), "{url}");
    }
    f.config("remote", Some("origin"), "url", URL);
    f.config("remote", Some("origin"), "pushurl", "file:///srv/vault.git");
    assert_eq!(f.fetch().unwrap_err().line, remote_url::SERVER_TAKES);
    let f = fixture();
    f.config(
        "url",
        Some("file:///srv/"),
        "insteadOf",
        "https://forge.test/",
    );
    assert_eq!(f.fetch().unwrap_err().line, remote_url::SERVER_TAKES);
    assert!(!f.fetched());
}

/// The real git on a bare repository: a hook of the repository, a hook, a filter and a submodule
/// the vault brings, and a credential helper of the machine all stay unrun.
#[test]
fn hooks_helpers_and_submodules_do_not_run_on_a_host() {
    let f = fixture();
    let root = &f.rig.root;
    let marker = f.rig.outside.join("ran");
    let touch = format!("#!/bin/sh\n: > '{}'\n", marker.display());
    let bare = f.rig.outside.join("bare.git");
    let home = tempfile::tempdir().unwrap();
    let env = test_child::env(home.path(), &[]);
    test_child::git(&env, &f.rig.outside, &["init", "-q", "--bare", "bare.git"]);
    guard::allow_file_remotes(root);
    f.config(
        "remote",
        Some("origin"),
        "url",
        &format!("file://{}", bare.display()),
    );
    for hook in ["pre-push", "reference-transaction", "post-checkout"] {
        program(&f.rig.git_dir().join("hooks").join(hook), &touch);
        program(&root.join(".git/hooks").join(hook), &touch);
    }
    // a user's helper, in the home the call does not have
    f.rig
        .write(".gitconfig", "[credential]\n\thelper = !touch ran\n");
    f.rig.write(
        ".gitmodules",
        "[submodule \"x\"]\n\tpath = x\n\turl = ext::sh -c 'touch ran'\n\tupdate = !touch ran\n\tfetchRecurseSubmodules = true\n",
    );
    f.rig.write(".gitattributes", "*.md filter=x\n");
    f.rig.write("Plan.md", "two\n");
    f.rig.commit().unwrap();
    let real = Exec::new(Spawner::detached()).with_path_prefix(vec![git_dir().to_path_buf()]);
    let t = Transport {
        exec: &real,
        root,
        helper: None,
        secrets: Vec::new(),
    };
    t.push("main").unwrap();
    assert_eq!(t.fetch("main").unwrap(), Fetched::Updated);
    assert!(!marker.exists() && !root.join("ran").exists());
    let there = test_child::git(&env, &bare, &["show", "main:Plan.md"]);
    assert_eq!(there, "two\n");
}

/// A folder that is only read starts no git at all.
#[test]
fn a_clone_the_host_only_reads_starts_no_git() {
    let rig = Rig::new();
    rig.write(".git/HEAD", "ref: refs/heads/main\n");
    crate::git::location::decide(&rig.root).unwrap();
    let marker = rig.outside.join("ran");
    let bin = rig.outside.join("bin");
    program(
        &bin.join("git"),
        &format!("#!/bin/sh\n: > '{}'\n", marker.display()),
    );
    let exec = Exec::new(Spawner::detached()).with_path_prefix(vec![bin]);
    assert!(exec
        .run_git(&rig.root, None, &["fetch"], QUICK_TIMEOUT)
        .is_err());
    assert!(!marker.exists());
}
