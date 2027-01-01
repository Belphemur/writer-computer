use super::super::deploy_keys::tests::FakeForge;
use super::*;
use crate::features::scope::Spawner;
use crate::test_script;
use serde_json::json;

fn url(text: &str) -> RemoteUrl {
    RemoteUrl::read(text).unwrap()
}

#[test]
fn the_list_is_whole() {
    assert_eq!(FILE.read.len(), "2026-12-30".len());
    for known in &FILE.forges {
        let site = &known.site;
        if let Some(cli) = &known.cli {
            assert_eq!(known.forge().map(|f| f.id), Some(cli.as_str()), "{site}");
        }
        let Some(p) = &known.published else { continue };
        assert!(p.source.starts_with("https://"), "{site}");
        for (host, _) in &p.at {
            assert_eq!(&by_host(host).unwrap().site, site, "{host}");
        }
        for f in &p.fingerprints {
            // a SHA-256 in base64 without its padding
            let body = f.strip_prefix("SHA256:").unwrap();
            assert_eq!(body.len(), 43, "{site}: {f}");
        }
    }
}

#[test]
fn a_forge_is_known_by_its_host() {
    let site = |host| by_host(host).map(|k| k.site.as_str());
    assert_eq!(site("github.com"), Some("GitHub"));
    assert_eq!(site("ssh.github.com"), Some("GitHub"));
    assert_eq!(site("acme.ghe.com"), Some("GitHub"));
    // the table is also what `gh`'s login may be sent to
    assert!(is_of("gh", "gist.github.com") && !is_of("fj", "github.com"));
    assert_eq!(api("codeberg.org"), None);
    assert!(by_host("github.com").unwrap().greets && !by_host("codeberg.org").unwrap().greets);
    assert_eq!(site("codeberg.org"), Some("Codeberg"));
    assert_eq!(site("notgithub.com"), None);
    assert_eq!(site("forge.test"), None);

    let page = |text: &str| {
        let url = url(text);
        keys_page(by_host(url.host()).unwrap(), &url)
    };
    assert_eq!(
        page("ssh://git@ssh.github.com:443/ada/notes.git").as_deref(),
        Some("https://github.com/ada/notes/settings/keys/new")
    );
    assert_eq!(
        page("git@gitlab.com:ada/notes.git").as_deref(),
        Some("https://gitlab.com/ada/notes/-/settings/repository")
    );
    assert_eq!(page("git@gitlab.com:group/sub/notes.git"), None);
    assert_eq!(
        other_port(&url("git@github.com:ada/notes.git")).as_deref(),
        Some("ssh://git@ssh.github.com:443/ada/notes.git")
    );
    assert_eq!(
        other_port(&url("ssh://git@ssh.github.com:443/ada/notes")),
        None
    );
    assert_eq!(other_port(&url("git@codeberg.org:ada/notes.git")), None);
}

#[test]
fn a_forge_of_ones_own_is_known_by_the_cli_signed_in_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    test_script::write_program(
        &bin.join("fj"),
        "case \"$*\" in *list*) echo git.home.test;; esac",
    );
    // with these two `gh` answers for every host
    test_script::write_program(
        &bin.join("gh"),
        "[ -z \"$GH_ENTERPRISE_TOKEN$GITHUB_ENTERPRISE_TOKEN\" ] || { echo stray; exit 0; }\n\
         case \"$*\" in 'auth status') exit 0;; *'--hostname git.acme.test') echo t0k;; *) exit 1;; esac",
    );
    let exec = Exec::new(Spawner::detached())
        .with_only_path(vec![bin])
        .with_env(vec![("GH_ENTERPRISE_TOKEN".into(), "x".into())]);
    let site = |host| find(&exec, host).map(|k| k.site.as_str());
    assert_eq!(site("git.home.test"), Some("Forgejo"));
    assert_eq!(site("git.acme.test"), Some("GitHub"));
    assert_eq!(site("forge.test"), None);
    assert_eq!(site("codeberg.org"), Some("Codeberg"));
}

#[test]
fn every_scanned_key_must_be_published() {
    let ed = "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU";
    let rsa = "SHA256:uNiVztksCsDhcc0u9e8BujQXVUpKZIDTMczCvj3tD2s";
    let new = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let of = |host, port, keys: &[&str]| trust(None, host, port, keys);
    // which ones they are is said
    let not = |keys: &[&str]| Trust::Mismatch(keys.iter().map(|k| k.to_string()).collect());
    assert_eq!(of("github.com", 22, &[ed, rsa]), Trust::Published);
    assert_eq!(of("ssh.github.com", 443, &[ed]), Trust::Published);
    assert_eq!(of("github.com", 22, &[ed, new]), not(&[new]));
    assert_eq!(of("github.com", 22, &[]), not(&[]));
    // the same keys anywhere else say nothing
    assert_eq!(of("github.com", 2222, &[ed]), Trust::Unknown);
    assert_eq!(of("forge.test", 22, &[ed]), Trust::Unknown);
    assert_eq!(of("codeberg.org", 22, &[ed]), not(&[ed]));

    // GitHub's own list, when the one here says no
    let forge = FakeForge::default();
    let live = |keys: &[&str]| trust(Some(&forge), "github.com", 22, keys);
    assert_eq!(live(&[ed]), Trust::Published);
    assert!(forge.asked().is_empty(), "nothing is asked for a known key");
    assert_eq!(live(&[ed, new]), not(&[new]));
    let bare = |k: &str| k.trim_start_matches("SHA256:").to_string();
    forge.answer(
        "GET api.github.com/meta",
        200,
        json!({"ssh_key_fingerprints": {"SHA256_ED25519": bare(ed), "SHA256_NEW": bare(new)}}),
    );
    assert_eq!(live(&[ed, new]), Trust::Published);
    assert!(forge.asked.lock().iter().all(|(_, token)| token.is_none()));
}
