//! The credential helper and the forge CLIs' sources: answers from the secret or `gh auth token`, only for `get` over
//! https, never a token in argv, in an error's details or in a log line.

use super::*;
use crate::features::scope::Spawner;
use crate::git::forge;
use crate::git::forgejo::FORGE as FJ;
use crate::git::github::FORGE as GH;
use crate::git::transport::{self, Exec, Helper, REMOTE};
use std::io::Cursor;
use std::path::PathBuf;

const PLANTED: &str = "ghp_PLANTED_token_9f8e7d6c5b4a";

/// What the vouching process answers for a helper bound as `(source, host, operation)`.
/// `token` is the secret, `cli_token` answers for whichever forge CLI the source names (the
/// table's functions are the real ones; here only the token's origin is replaced).
fn ask(
    (source, host, op): (&str, Option<&str>, &str),
    request: &str,
    token: Option<&str>,
    cli_token: Option<&str>,
) -> String {
    let (token, cli_token) = (token.map(str::to_string), cli_token.map(str::to_string));
    let (t, c) = (|| token.clone(), |_: &Forge, _: &str| cli_token.clone());
    answer(
        op,
        &parse_request(Cursor::new(request.as_bytes().to_vec())),
        Source::parse(source).unwrap(),
        host,
        &Lookup { token: &t, cli: &c },
    )
    .unwrap_or_default()
}

const GITHUB: &str = "protocol=https\nhost=github.com\nusername=me\n\n";
const GITHUB_REQ: &str = "protocol=https\nhost=github.com\n\n";

#[test]
fn the_token_source_answers_get_over_https() {
    let out = ask(
        ("token", Some("github.com"), "get"),
        GITHUB,
        Some(PLANTED),
        None,
    );
    assert_eq!(out, format!("username=me\npassword={PLANTED}\n\n"));
    // no username in the request: a fixed one
    let out = ask(
        ("token", Some("git.example.test"), "get"),
        "protocol=https\nhost=git.example.test\n\n",
        Some("t0ken"),
        None,
    );
    assert_eq!(out, "username=git\npassword=t0ken\n\n");
}

#[test]
fn the_token_answers_only_the_host_it_was_saved_for() {
    let other = "protocol=https\nhost=evil.example\n\n";
    assert_eq!(
        ask(
            ("token", Some("github.com"), "get"),
            other,
            Some(PLANTED),
            None
        ),
        ""
    );
    // no recorded host: no answer at all
    assert_eq!(ask(("token", None, "get"), GITHUB, Some(PLANTED), None), "");
    assert_eq!(
        transport::https_host("https://me@GitHub.com:443/o/r.git").as_deref(),
        Some("github.com:443")
    );
    assert_eq!(transport::https_host("git@github.com:o/r.git"), None);
}

#[test]
fn it_answers_nothing_for_store_erase_http_or_a_missing_token() {
    assert_eq!(
        ask(
            ("token", Some("github.com"), "store"),
            GITHUB,
            Some("x"),
            None
        ),
        ""
    );
    assert_eq!(
        ask(
            ("token", Some("github.com"), "erase"),
            GITHUB,
            Some("x"),
            None
        ),
        ""
    );
    assert_eq!(
        ask(
            ("token", Some("github.com"), "get"),
            "protocol=http\nhost=github.com\n\n",
            Some("x"),
            None
        ),
        ""
    );
    assert_eq!(
        ask(("token", Some("github.com"), "get"), GITHUB, None, None),
        ""
    );
    // ssh never reaches a helper, but a stray request is refused
    assert_eq!(
        ask(
            ("token", Some("github.com"), "get"),
            "protocol=ssh\nhost=github.com\n\n",
            Some("x"),
            None
        ),
        ""
    );
}

#[test]
fn the_gh_source_reads_the_token_at_use_and_only_for_github() {
    let out = ask(("gh", None, "get"), GITHUB, Some("ignored"), Some(PLANTED));
    assert_eq!(out, format!("username=me\npassword={PLANTED}\n\n"));
    assert_eq!(
        ask(
            ("gh", None, "get"),
            "protocol=https\nhost=gitlab.com\n\n",
            None,
            Some(PLANTED)
        ),
        "",
        "gh's token is for GitHub only"
    );
    assert_eq!(ask(("gh", None, "get"), GITHUB, Some("t"), None), "");
}

#[test]
fn the_fj_source_answers_only_the_host_the_vault_is_bound_to() {
    let codeberg = "protocol=https\nhost=codeberg.org\nusername=me\n\n";
    let out = ask(
        ("fj", Some("codeberg.org"), "get"),
        codeberg,
        Some("ignored"),
        Some(PLANTED),
    );
    assert_eq!(out, format!("username=me\npassword={PLANTED}\n\n"));
    // the host is compared without case
    let loud = "protocol=https\nhost=Codeberg.ORG\n\n";
    assert_eq!(
        ask(
            ("fj", Some("codeberg.org"), "get"),
            loud,
            None,
            Some(PLANTED)
        ),
        format!("username=git\npassword={PLANTED}\n\n")
    );
    // another host, even a Forgejo one, gets nothing
    assert_eq!(
        ask(
            ("fj", Some("codeberg.org"), "get"),
            "protocol=https\nhost=evil.example\n\n",
            None,
            Some(PLANTED)
        ),
        ""
    );
    // not bound to any host: no answer at all, GitHub included
    assert_eq!(ask(("fj", None, "get"), codeberg, None, Some(PLANTED)), "");
    assert_eq!(
        ask(("fj", None, "get"), GITHUB_REQ, None, Some(PLANTED)),
        ""
    );
    // http, store and a missing token
    assert_eq!(
        ask(
            ("fj", Some("codeberg.org"), "get"),
            "protocol=http\nhost=codeberg.org\n\n",
            None,
            Some(PLANTED)
        ),
        ""
    );
    assert_eq!(
        ask(
            ("fj", Some("codeberg.org"), "store"),
            codeberg,
            None,
            Some(PLANTED)
        ),
        ""
    );
    assert_eq!(
        ask(("fj", Some("codeberg.org"), "get"), codeberg, None, None),
        ""
    );
}

#[test]
fn the_sources_are_the_tables_and_the_helper_names_them() {
    assert_eq!(Source::parse("token"), Some(Source::Token));
    assert_eq!(Source::parse("gh"), Some(Source::Cli(&GH)));
    assert_eq!(Source::parse("fj"), Some(Source::Cli(&FJ)));
    assert_eq!(Source::parse("hg"), None);
    for f in forge::FORGES {
        assert_eq!(Source::Cli(f).arg(), f.id);
    }
    let h = Helper {
        exe: PathBuf::from("/opt/Writer"),
        source: Source::Cli(&FJ),
        service: "svc".into(),
        host: Some("codeberg.org".into()),
    };
    assert_eq!(
        h.sign_in_again().as_deref(),
        Some("Sign in again: fj auth login")
    );
    let gh = Helper {
        source: Source::Cli(&GH),
        ..h.clone()
    };
    assert_eq!(gh.sign_in_again(), None, "gh's behaviour is unchanged");
}

#[test]
fn a_password_or_username_that_could_inject_a_protocol_line_is_no_answer() {
    let bad = [
        "a\nprotocol=http",
        "a\r\nhost=evil.example",
        "tab\there",
        "nul\0",
        "",
    ];
    for password in bad {
        // the secret token, then each forge CLI
        assert_eq!(
            ask(
                ("token", Some("github.com"), "get"),
                GITHUB,
                Some(password),
                None
            ),
            "",
            "a bad password is refused"
        );
        for (source, request, host) in [
            ("gh", GITHUB, None),
            (
                "fj",
                "protocol=https\nhost=codeberg.org\n\n",
                Some("codeberg.org"),
            ),
        ] {
            assert_eq!(
                ask((source, host, "get"), request, None, Some(password)),
                "",
                "{source}"
            );
        }
    }
    // a username with a control character is refused the same way
    assert_eq!(
        ask(
            ("token", Some("github.com"), "get"),
            "protocol=https\nhost=github.com\nusername=a\tb\n\n",
            Some("ok"),
            None
        ),
        ""
    );
    // and an ordinary answer still goes through
    assert_eq!(
        ask(
            ("token", Some("github.com"), "get"),
            GITHUB,
            Some("ok token"),
            None
        ),
        "username=me\npassword=ok token\n\n"
    );
}

#[test]
fn the_helper_registration_names_where_the_token_is_never_the_token() {
    let h = Helper {
        exe: PathBuf::from("/Applications/Writer.app/Contents/MacOS/Writer"),
        source: Source::Token,
        service: "com.writer-computer.plugin-secrets".into(),
        host: Some("github.com".into()),
    };
    let args = h.config_args();
    // the user's helpers are cleared first, then Writer's is the only one, and no hook runs
    assert_eq!(args[..3], ["-c", "credential.helper=", "-c"]);
    assert_eq!(
        args[3],
        "credential.helper=!'/Applications/Writer.app/Contents/MacOS/Writer' git-credential"
    );
    let pins: Vec<&str> = args[4..].iter().map(String::as_str).collect();
    let expected: Vec<&str> = crate::git::guard::PINS
        .iter()
        .flat_map(|p| ["-c", *p])
        .collect();
    assert_eq!(pins, expected);
    assert!(pins.contains(&"core.hooksPath=/dev/null"));
    // nothing about where the secret lives: the helper reads no secret
    assert!(args.iter().all(|a| !a.contains("--service")
        && !a.contains("--source")
        && !a.contains("--host")
        && !a.contains("com.writer-computer")));
    assert!(args.iter().all(|a| !a.contains(PLANTED)));
    let quoted = Helper {
        exe: PathBuf::from("/Users/o'neil/Writer"),
        source: Source::Cli(&GH),
        service: "s".into(),
        host: None,
    };
    assert!(quoted.config_args()[3].contains("'/Users/o'\\''neil/Writer'"));
}

// ---- the planted token never leaks ------------------------------------------------------------------

pub(crate) fn captured() -> Vec<String> {
    crate::logging::test_records()
}

#[test]
fn a_planted_token_is_absent_from_argv_details_and_logs() {
    use crate::git::sync::{self, Options};
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let _ = captured();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let env = vec![
        (
            "HOME".to_string(),
            tmp.path().to_string_lossy().into_owned(),
        ),
        ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
    ];
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&root)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "T"]);
    git(&["config", "user.email", "t@example.test"]);
    // a remote that refuses us: the token sits in the URL the user pasted wrongly, and the helper
    // would answer with the planted token
    git(&[
        "remote",
        "add",
        REMOTE,
        &format!("https://me:{PLANTED}@localhost:1/x.git"),
    ]);
    std::fs::write(root.join("Plan.md"), "x\n").unwrap();
    crate::git::setup(&root, crate::git::SetupMode::Existing, "T").unwrap();

    let helper = Helper {
        exe: PathBuf::from("/opt/Writer"),
        source: Source::Token,
        service: "svc".into(),
        host: Some("localhost:1".into()),
    };
    let exec = Exec::new(Spawner::detached()).with_env(env.clone());
    let cmd = exec.git(&root, Some(&helper), &["fetch", "origin"]);
    let argv: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(argv.iter().all(|a| !a.contains(PLANTED)), "{argv:?}");
    let envs: Vec<String> = cmd
        .get_envs()
        .map(|(k, v)| format!("{k:?}={v:?}"))
        .collect();
    assert!(envs.iter().all(|e| !e.contains(PLANTED)), "{envs:?}");

    let outcome = sync::sync(
        &root,
        &Options {
            exec: &exec,
            helper: Some(&helper),
            secrets: vec![PLANTED.to_string()],
            device: "T",
            unlocked: None,
            announce: None,
            stamping: crate::note_stamp::Stamping::TEST,
        },
    );
    let err = outcome.error.expect("the remote is unreachable");
    let mut texts = vec![err.to_string(), format!("{err:?}")];
    if let sync::Error::Transport(t) = &err {
        texts.push(t.details.clone());
        texts.push(t.line.clone());
    }
    texts.push(format!("{:?}", outcome.report));
    texts.push(crate::git::sync::remote_info(&root).url.unwrap_or_default());
    for t in &texts {
        assert!(!t.contains(PLANTED), "leaked: {t}");
    }
    for line in captured() {
        assert!(!line.contains(PLANTED), "logged: {line}");
    }
}

/// git's own `store` after a success reaches every helper in the list: with Writer's registration
/// the user's `store` helper (here git's `store`, configured globally) never sees the password.
#[test]
fn the_users_helpers_never_store_writers_token() {
    if !crate::git::sync::tests::have_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let global = home.join("gitconfig");
    std::fs::write(&global, "[credential]\n\thelper = store\n").unwrap();
    let approve = |extra: &[String]| {
        use std::io::Write;
        let mut child = std::process::Command::new("git")
            .args(extra)
            .args(["credential", "approve"])
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &global)
            .current_dir(home)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(
                format!("protocol=https\nhost=example.test\nusername=git\npassword={PLANTED}\n\n")
                    .as_bytes(),
            )
            .unwrap();
        assert!(child.wait().unwrap().success());
    };
    let helper = Helper {
        exe: PathBuf::from("/bin/true"),
        source: Source::Token,
        service: "svc".into(),
        host: Some("example.test".into()),
    };
    approve(&helper.config_args());
    let stored = home.join(".git-credentials");
    assert!(
        std::fs::read_to_string(&stored).map_or(true, |t| !t.contains(PLANTED)),
        "the user's store helper got the token"
    );
    // the control: without the reset, git's store does write it
    approve(&[]);
    assert!(std::fs::read_to_string(&stored).unwrap().contains(PLANTED));
}
