//! Git on a server, from the desktop's side: the server is a [`ControlStub`], the forge a
//! [`FakeForge`], `fj` and `gh` are scripts.

use super::super::git_setup::Forges;
use super::super::store::DeployKey;
use super::*;
use crate::features::scope::Spawner;
use crate::git::deploy_keys::tests::FakeForge;
use crate::git::transport::Exec;
use crate::test_script;
use serde_json::Value;
use std::sync::Arc;

const PUBLIC: &str = "ssh-ed25519 AAAAC3Nz writer-server";
const OLD: &str = "ssh-ed25519 AAAAC3Nzold writer-server";
const SSH: &str = "ssh://git@forge.test:2222/ada/notes.git";
const SENTINEL: &str = "login-of-the-user";
const ED25519: &str = "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU";

struct Rig {
    m: Moving,
    forge: Arc<FakeForge>,
    bin: tempfile::TempDir,
}

impl Rig {
    fn new() -> Rig {
        let m = Moving::new(false);
        let bin = tempfile::tempdir().unwrap();
        let forge = Arc::new(FakeForge::default());
        let exec = Exec::new(Spawner::detached())
            .with_only_path(vec![bin.path().to_path_buf()])
            .with_env(vec![(
                "HOME".into(),
                bin.path().to_string_lossy().into_owned(),
            )]);
        let forges = crate::features::state_of::<MockRuntime, Forges>(m.app.handle(), "server");
        forges.unwrap().use_fakes(exec, forge.clone());
        Rig { m, forge, bin }
    }

    /// `gh` with a login for `host`: a script can hold one, where `fj` keeps a file.
    fn sign_in(&self, host: &str) {
        test_script::write_program(
            &self.bin.path().join("gh"),
            &format!(
                "case \"$*\" in --version|'auth status') exit 0;; *'--hostname {host}') echo {SENTINEL};; *) exit 1;; esac"
            ),
        );
    }

    fn call(&self, cmd: &str, args: Value) -> Result<Value, String> {
        call(&self.m.app, cmd, args)
    }

    fn on_server(&self, cmd: &'static str, status: Value) {
        self.m.stub.replies.lock().unwrap().insert(cmd, status);
    }

    fn sent(&self, cmd: &str) -> Vec<Value> {
        let all = self.m.stub.call_args.lock().unwrap();
        let of = all.iter().filter(|(c, _)| c == cmd);
        of.map(|(_, args)| args.clone()).collect()
    }

    fn recorded(&self) -> Vec<DeployKey> {
        let host = store::find(&self.m.data(), "host-1").unwrap().unwrap();
        store::deploy_keys(&self.m.data(), &host.host_id).unwrap()
    }

    fn keep(&self, public: &str, title: Option<&str>) {
        let host = store::find(&self.m.data(), "host-1").unwrap().unwrap();
        let key = DeployKey {
            site: "GitHub".into(),
            host: "forge.test".into(),
            owner: "ada".into(),
            repo: "notes".into(),
            public: public.into(),
            title: title.map(String::from),
        };
        store::keep_deploy_key(&self.m.data(), &host.host_id, key).unwrap();
        let id = self.forge.keys.lock().len() + 1;
        let there = json!({"id": id, "key": public, "read_only": false});
        self.forge.keys.lock().push(there);
    }

    fn on_forge(&self) -> Vec<String> {
        let keys = self.forge.keys.lock();
        keys.iter()
            .map(|k| k["key"].as_str().unwrap().to_string())
            .collect()
    }
}

fn status(url: &str, host: &str, port: u16, verified: bool) -> Value {
    let key = json!({"source": "made", "public": format!("{PUBLIC}\n"), "fingerprint": "SHA256:k"});
    json!({
        "auth": "deploy-key", "sshReady": true, "remote": "forge.test/ada/notes",
        "ssh": {
            "url": url, "host": host, "port": port, "key": key, "nextKey": null,
            "scanned": [{"algorithm": "ED25519", "fingerprint": ED25519}],
            "hostKeyAccepted": verified, "verified": verified
        }
    })
}

fn git(root: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}");
}

/// The repository offered is the one the vault in the window has, in both forms.
#[test]
fn the_vaults_own_remote_is_offered() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    let none = r.call("server_git_defaults", json!({"url": null})).unwrap();
    assert_eq!((&none["ssh"], &none["https"]), (&Value::Null, &Value::Null));
    assert_eq!(none["deployKey"], true);

    let root = r.m.root.clone();
    git(&root, &["init", "-q"]);
    git(&root, &["config", "user.name", "Ada Writer"]);
    git(&root, &["config", "user.email", "ada@example.test"]);
    // a login in the desktop's address goes no further
    let url = "https://ada:pw@github.com/ada/notes.git";
    git(&root, &["remote", "add", "origin", url]);
    let d = r.call("server_git_defaults", json!({"url": null})).unwrap();
    assert_eq!(d["https"], "https://github.com/ada/notes.git");
    assert_eq!(d["ssh"], "git@github.com:ada/notes.git");
    assert_eq!(
        (&d["name"], &d["email"]),
        (&json!("Ada Writer"), &json!("ada@example.test"))
    );
    assert_eq!(d["deployKey"], true);
    assert!(d["tokenHint"].as_str().unwrap().contains("fine-grained"));

    // a forge nobody is signed in to: a token, and its other address is a guess
    git(
        &root,
        &[
            "remote",
            "set-url",
            "origin",
            "https://forge.test/ada/notes.git",
        ],
    );
    let d = r.call("server_git_defaults", json!({"url": null})).unwrap();
    assert_eq!(d["deployKey"], false);
    assert_eq!(d["ssh"], "git@forge.test:ada/notes.git");
    assert!(
        r.forge.asked().is_empty(),
        "nobody was asked without a login"
    );

    let typed = |url: &str| r.call("server_git_defaults", json!({"url": url}));
    let e = typed("git@work:ada/notes").unwrap_err();
    assert!(e.contains("Type the full address"), "{e}");
    let d = typed("ssh://git@ssh.github.com:443/ada/notes.git").unwrap();
    assert_eq!(d["https"], "https://github.com/ada/notes.git");

    // the forge's own word for it, with a login there
    r.sign_in("git.home.test");
    r.forge.answer(
        "GET git.home.test/api/v3/repos/ada/notes",
        200,
        json!({"ssh_url": "ssh://git@git.home.test:2222/ada/notes.git", "clone_url": "https://git.home.test/ada/notes.git"}),
    );
    let d = typed("https://git.home.test/ada/notes").unwrap();
    assert_eq!(d["ssh"], "ssh://git@git.home.test:2222/ada/notes.git");
    assert_eq!(d["deployKey"], true);
}

#[test]
fn a_published_host_key_is_told_from_one_that_is_not() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    let github = "git@github.com:ada/notes.git";
    let view = |s: Value| {
        r.on_server("git.status", s);
        r.call("server_git_view", json!({"id": "host-1"})).unwrap()
    };
    let v = view(status(github, "github.com", 22, false));
    assert_eq!(
        (&v["site"], &v["repo"]),
        (&json!("GitHub"), &json!("ada/notes"))
    );
    assert_eq!(v["hostKey"], "published");
    assert_eq!(
        v["keysPage"],
        "https://github.com/ada/notes/settings/keys/new"
    );
    assert_eq!(v["otherPort"], "ssh://git@ssh.github.com:443/ada/notes.git");
    assert_eq!(
        view(status(SSH, "forge.test", 2222, false))["hostKey"],
        "unknown"
    );

    // accepted by the click that syncs
    r.on_server("git.setup", status(github, "github.com", 22, true));
    let known = status(github, "github.com", 22, false);
    r.on_server("git.status", known.clone());
    let setup = |keys: &[&str]| {
        let setup = json!({"url": github, "auth": "deploy-key", "hostKeys": keys});
        r.call("server_git_setup", json!({"id": "host-1", "setup": setup}))
    };
    assert_eq!(
        setup(&[ED25519]).unwrap()["status"]["ssh"]["verified"],
        true
    );
    let sent = r.sent("git.setup").remove(0);
    assert_eq!(sent["auth"], "deploy-key");
    assert_eq!(sent["hostKeys"], json!([ED25519]));

    // one GitHub does not publish: its own list is read, then the user is asked, natively
    let stranger = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let asked = ask_in(&r.m.app, false, || {});
    assert_eq!(setup(&[stranger]).unwrap(), Value::Null);
    assert_eq!(
        r.sent("git.setup").len(),
        1,
        "nothing is sent without a yes"
    );
    assert!(asked.messages.lock().unwrap()[0].contains("not a key GitHub publishes"));
    assert_eq!(r.forge.asked(), ["GET api.github.com/meta"]);
    ask_in(&r.m.app, true, || {});
    assert!(setup(&[stranger]).unwrap().is_object());
    assert_eq!(r.sent("git.setup").len(), 2);
}

/// A server from before SSH refuses a field it does not know.
#[test]
fn a_token_is_set_up_as_it_always_was() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    r.on_server("git.setup", json!({"remote": "forge.test/ada/notes"}));
    let setup = json!({"url": "https://forge.test/ada/notes.git", "auth": "token"});
    let v = r
        .call("server_git_setup", json!({"id": "host-1", "setup": setup}))
        .unwrap();
    assert_eq!(v["status"]["sshReady"], Value::Null);
    assert_eq!(
        r.sent("git.setup"),
        [json!({"url": "https://forge.test/ada/notes.git", "tokenForUrl": true})]
    );
}

#[test]
fn the_key_is_added_with_the_users_own_login_and_no_login_reaches_the_server() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    r.on_server("git.status", status(SSH, "forge.test", 2222, false));
    let id = json!({"id": "host-1"});
    assert_eq!(r.call("server_git_can_add", id.clone()).unwrap(), false);
    let e = r.call("server_git_key_add", id.clone()).unwrap_err();
    assert!(e.contains("not signed in"), "{e}");
    assert!(r.recorded().is_empty());

    r.sign_in("forge.test");
    // the forge of before is remembered for a while: a new look
    let forges = crate::features::state_of::<MockRuntime, Forges>(r.m.app.handle(), "server");
    forges.unwrap().forget();
    *r.forge.admin.lock() = false;
    let mine = |forge: &FakeForge| {
        // `gh`'s kind of forge has its API on another path
        let there = json!({"permissions": {"admin": *forge.admin.lock()}});
        forge.answer("GET forge.test/api/v3/repos/ada/notes", 200, there);
    };
    mine(&r.forge);
    assert_eq!(r.call("server_git_can_add", id.clone()).unwrap(), false);
    r.forge.instead.lock().clear();
    *r.forge.admin.lock() = true;
    assert_eq!(r.call("server_git_can_add", id.clone()).unwrap(), true);
    let done = r.call("server_git_key_add", id.clone()).unwrap();
    assert_eq!(done, json!({"line": null, "next": null}));
    assert_eq!(r.on_forge(), [PUBLIC]);
    assert_eq!(r.forge.keys.lock()[0]["title"], "Writer: Studio");
    assert_eq!(r.recorded()[0].title.as_deref(), Some("Writer: Studio"));

    // refused: nothing of it is kept, and the page is told what to do instead
    let why = json!({"message": "Deploy keys are disabled for this repository"});
    let post = "POST forge.test/api/v3/repos/ada/notes/keys";
    r.forge.keys.lock().clear();
    r.forge.answer(post, 422, why);
    let no = r.call("server_git_key_add", id).unwrap();
    assert_eq!(no["next"], "token");
    assert!(r.recorded().is_empty());

    let sent = format!("{:?}", r.m.stub.call_args.lock().unwrap());
    assert!(!sent.contains(SENTINEL));
    let file = std::fs::read_to_string(store::path(&r.m.data())).unwrap();
    assert!(!file.contains(SENTINEL));
}

/// The old key goes once the new one works, and never before.
#[test]
fn a_key_that_is_of_no_use_any_more_is_taken_off_its_forge() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    r.sign_in("forge.test");
    r.keep(OLD, Some("Writer: Studio"));
    r.keep(PUBLIC, Some("Writer: Studio"));
    let id = json!({"id": "host-1"});
    r.on_server("git.status", status(SSH, "forge.test", 2222, false));
    let v = r.call("server_git_view", id.clone()).unwrap();
    assert_eq!(v["oldKeys"], false, "the new one is not seen to work yet");
    assert_eq!(r.call("server_git_tidy", id.clone()).unwrap(), json!([]));
    assert_eq!(r.on_forge(), [OLD, PUBLIC]);

    r.on_server("git.status", status(SSH, "forge.test", 2222, true));
    let v = r.call("server_git_view", id.clone()).unwrap();
    assert_eq!(v["oldKeys"], true);
    assert_eq!(r.call("server_git_tidy", id.clone()).unwrap(), json!([]));
    assert_eq!(r.on_forge(), [PUBLIC]);
    assert_eq!(r.recorded().len(), 1);

    // one the user added themselves is theirs to delete, and they are told
    r.keep(OLD, None);
    let said = r.call("server_git_tidy", id.clone()).unwrap();
    assert_eq!(
        said,
        json!([{"line": "Delete the deploy key on GitHub", "page": "https://forge.test/ada/notes/settings/keys/new"}])
    );
    assert_eq!(r.on_forge(), [PUBLIC, OLD]);
    assert_eq!(
        r.call("server_git_tidy", id).unwrap(),
        json!([]),
        "said once"
    );
}

#[test]
fn a_remote_and_a_server_take_their_key_with_them_on_a_yes() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    r.sign_in("forge.test");
    r.keep(PUBLIC, Some("Writer: Studio"));
    r.on_server("git.status", status(SSH, "forge.test", 2222, true));
    r.on_server("git.remote.remove", json!({"sshReady": true}));
    let id = json!({"id": "host-1"});
    let asked = ask_in(&r.m.app, false, || {});
    let no = r.call("server_git_remove", id.clone()).unwrap();
    assert_eq!(no, Value::Null);
    assert!(r.sent("git.remote.remove").is_empty());
    let message = asked.messages.lock().unwrap()[0].clone();
    assert!(message.contains("forge.test/ada/notes"), "{message}");
    assert!(
        message.ends_with("Its deploy key on GitHub is removed too."),
        "{message}"
    );

    ask_in(&r.m.app, true, || {});
    let done = r.call("server_git_remove", id.clone()).unwrap();
    assert_eq!(done["keysLeft"], json!([]));
    assert_eq!(done["view"]["status"]["remote"], Value::Null);
    assert!(r.on_forge().is_empty() && r.recorded().is_empty());

    // the forge does not answer: the entry goes, and the key is named
    r.keep(PUBLIC, Some("Writer: Studio"));
    let keys = "GET forge.test/api/v3/repos/ada/notes/keys";
    r.forge.answer(keys, 0, Value::Null);
    let asked = ask_in(&r.m.app, true, || {});
    let done = r.call("server_host_remove", id).unwrap();
    assert!(asked.messages.lock().unwrap()[0].contains("Its deploy key on GitHub"));
    assert_eq!(done["end"], "removed");
    assert_eq!(
        done["keysLeft"][0]["line"],
        "Delete the deploy key \u{201c}Writer: Studio\u{201d} on GitHub"
    );
    let file = std::fs::read_to_string(store::path(&r.m.data())).unwrap();
    assert!(!file.contains("AAAAC3Nz"), "{file}");
}
