use super::*;

const TYPE_IN_FULL: &str = "Type the full address";

/// One table for what a desktop and a server take, and what is shown of it.
#[test]
fn what_each_accepts() {
    // (url, a desktop takes it, what a server keeps of it or says)
    let same = |u: &'static str| (u, true, Ok(u));
    let table: &[(&str, bool, Result<&str, &str>)] = &[
        same("https://github.com/ada/notes.git"),
        same("https://forge.test:8443/ada/notes"),
        same("git@github.com:ada/notes.git"),
        same("ssh://git@forge.test:2222/ada/notes.git"),
        same("ssh://forgejo-1@forge.test/ada/notes"),
        (
            "forge.test:ada/notes",
            false,
            Ok("git@forge.test:ada/notes"),
        ),
        (
            "ssh://forge.test/ada/notes",
            true,
            Ok("ssh://git@forge.test/ada/notes"),
        ),
        ("git@work:ada/notes.git", true, Err(TYPE_IN_FULL)),
        ("ssh://git@work/ada/notes.git", true, Err(TYPE_IN_FULL)),
        (
            "https://ada@github.com/ada/notes",
            true,
            Err("Remove the login"),
        ),
        (
            "https://ada:pw@github.com/ada/notes",
            false,
            Err("Remove the login"),
        ),
        (
            "ssh://git:pw@forge.test/ada/notes",
            false,
            Err("Remove the password"),
        ),
        ("git://forge.test/ada/notes", true, Err(SERVER_TAKES)),
        ("file:///srv/notes.git", true, Err(SERVER_TAKES)),
        ("/srv/notes.git", true, Err(SERVER_TAKES)),
        ("../notes.git", false, Err(SERVER_TAKES)),
        ("http://forge.test/ada/notes", false, Err(SERVER_TAKES)),
        ("ext::sh -c x", false, Err(SERVER_TAKES)),
        ("evil::https://forge.test/x", false, Err(SERVER_TAKES)),
        ("--upload-pack=touch", false, Err(SERVER_TAKES)),
        ("-oProxyCommand=x:y", false, Err(NOT_A_URL)),
        ("git@-oProxyCommand=x:y", true, Err(NOT_A_URL)),
        ("-l@forge.test:y", false, Err(NOT_A_URL)),
        ("ssh://-oProxyCommand=x/y", true, Err(NOT_A_URL)),
        ("https://-oProxyCommand=x/y", true, Err(NOT_A_URL)),
        ("git@forge.test:-x", true, Err(NOT_A_URL)),
        ("ssh://git@forge.test/-x", true, Err(NOT_A_URL)),
        ("git@forge.test:ada/no'tes", true, Err(NOT_A_URL)),
        ("git@forge.test:ada/no tes", false, Err(NOT_A_URL)),
        ("ssh://git@forge.test:0/x", true, Err(NOT_A_URL)),
        ("ssh://git@forge.test:65536/x", true, Err(NOT_A_URL)),
        ("ssh://git@forge.test:22x/x", true, Err(NOT_A_URL)),
        ("ssh://git@forge.test", true, Err(NOT_A_URL)),
        ("ssh://git@[::1]:22/x", true, Err(NOT_A_URL)),
        ("https://", true, Err(NOT_A_URL)),
        (
            "https://forge.test\\@evil.test/x",
            true,
            Err("Remove the login"),
        ),
        ("https://forge.test\\x/y", true, Err(NOT_A_URL)),
        ("", false, Err(SERVER_TAKES)),
        ("just words", false, Err(SERVER_TAKES)),
    ];
    for (url, desktop, server) in table {
        assert_eq!(RemoteUrl::parse(url).is_ok(), *desktop, "{url}");
        match (RemoteUrl::for_server(url), server) {
            (Ok(kept), Ok(text)) => assert_eq!(kept.text(), *text, "{url}"),
            (Err(line), Err(says)) => {
                assert!(line.contains(says), "{url}: {line}");
                assert!(!line.contains("pw"), "{line}");
            }
            (got, _) => panic!("{url}: {got:?}"),
        }
    }
}

#[test]
fn the_parts_and_the_other_form() {
    let read = |u| RemoteUrl::read(u).unwrap();
    let scp = read("git@GitHub.com:ada/notes.git");
    assert_eq!((scp.host(), scp.ssh_port()), ("github.com", 22));
    assert_eq!(scp.owner_repo(), Some(("ada", "notes")));
    assert_eq!(scp.as_https(), "https://github.com/ada/notes.git");
    assert_eq!(scp.display(), "github.com/ada/notes");
    let https = read("https://github.com/ada/notes");
    assert_eq!(https.as_ssh(), "git@github.com:ada/notes.git");
    assert_eq!(https.repo_id(), scp.repo_id());
    let ported = read("ssh://git@ssh.github.com:443/ada/notes.git");
    assert_eq!(ported.ssh_port(), 443);
    assert_eq!(ported.display(), "ssh.github.com:443/ada/notes");
    // a login of the desktop's URL goes no further
    assert_eq!(
        read("https://ada:pw@forge.test:8443/a/b.git").as_https(),
        "https://forge.test:8443/a/b.git"
    );
    for not_two in [
        "https://x.test/a/b/c",
        "https://x.test/a",
        "https://x.test/a/..",
        "git@x.test:a/b?c",
    ] {
        assert_eq!(read(not_two).owner_repo(), None, "{not_two}");
    }
    assert_eq!(display("file:///tmp/remote.git"), "/tmp/remote");
    assert_eq!(display("ftp://me:pw@host/x"), "ftp://host/x");
}

/// Every reader of a remote's URL in the engine goes through this file.
#[test]
fn nothing_else_cuts_a_remote_url() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/git");
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.contains("tests") || name == "remote_url.rs" || !name.ends_with(".rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let code = text.split("#[cfg(test)]\nmod ").next().unwrap();
        let cuts = code.lines().filter(|l| {
            let l = l.trim_start();
            !l.starts_with("//") && l.contains("://\"") && !l.contains("format!")
        });
        let cuts: Vec<&str> = cuts.collect();
        // these look for logins, or for an address, in any text
        let in_text = ["transport.rs", "plugin_scan.rs", "forge.rs"];
        let allowed = usize::from(in_text.contains(&name.as_str()));
        assert!(cuts.len() <= allowed, "{name}: {cuts:?}");
    }
}
