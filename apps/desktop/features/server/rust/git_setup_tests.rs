//! Git on a server, from the desktop's side: the server is a [`ControlStub`], the forge a
//! [`FakeForge`], `fj` and `gh` are scripts.

use super::super::git_setup::Forges;
use super::super::store::DeployKey;
use super::*;
use crate::features::scope::Spawner;
use crate::git::deploy_keys::{self, tests::FakeForge};
use crate::git::test_child;
use crate::git::transport::Exec;
use crate::test_script;
use serde_json::Value;
use std::sync::Arc;

const PUBLIC: &str = "ssh-ed25519 AAAAC3Nz writer-server";
const OLD: &str = "ssh-ed25519 AAAAC3N0 writer-server";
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
        let mut replies = self.m.stub.replies.lock().unwrap();
        replies.insert(cmd, Some(Ok(status)));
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
        let there = json!({"id": id, "title": title, "key": public, "read_only": false});
        self.forge.keys.lock().push(there);
    }

    /// The user chose the repository at `url` in the form.
    fn choose(&self, url: &str) {
        self.on_server("git.ssh.prepare", self.server_says());
        self.prepare(url, true);
    }

    fn prepare(&self, url: &str, chosen: bool) {
        let args =
            json!({"id": "host-1", "url": url, "key": "made", "newKey": false, "chosen": chosen});
        self.call("server_git_prepare", args).unwrap();
    }

    fn server_says(&self) -> Value {
        let replies = self.m.stub.replies.lock().unwrap();
        let status = replies.get("git.status").cloned().flatten();
        status.unwrap().unwrap()
    }

    /// "Add it for me", of what the page shows.
    fn add(&self, url: &str, public: &str) -> Result<Value, String> {
        let args = json!({"id": "host-1", "url": url, "publicKey": public});
        self.call("server_git_key_add", args)
    }

    fn posts(&self) -> usize {
        let asked = self.forge.asked();
        asked.iter().filter(|a| a.starts_with("POST")).count()
    }

    fn tidy(&self, dismissed: &[&str]) -> Value {
        let args = json!({"id": "host-1", "dismissed": dismissed});
        self.call("server_git_tidy", args).unwrap()
    }

    fn on_forge(&self) -> Vec<String> {
        let keys = self.forge.keys.lock();
        keys.iter()
            .map(|k| k["key"].as_str().unwrap().to_string())
            .collect()
    }
}

/// `status` with another key of the server's.
fn with_key(mut status: Value, public: &str) -> Value {
    status["ssh"]["key"]["public"] = json!(public);
    status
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
    let home = tempfile::tempdir().unwrap();
    test_child::git(&test_child::env(home.path(), &[]), root, args);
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

    // the CLI has the login by the port of the forge's web
    r.sign_in("git.home.test:8443");
    let forges = crate::features::state_of::<MockRuntime, Forges>(r.m.app.handle(), "server");
    forges.unwrap().forget();
    let d = typed("https://git.home.test:8443/ada/notes").unwrap();
    assert_eq!(d["deployKey"], true, "{d}");
    assert_eq!(d["https"], "https://git.home.test:8443/ada/notes");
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
    let mut known = status(github, "github.com", 22, false);
    r.on_server("git.status", known.clone());
    let try_setup = |keys: &[&str], by_itself: bool| {
        let setup =
            json!({"url": github, "auth": "deploy-key", "hostKeys": keys, "byItself": by_itself});
        r.call("server_git_setup", json!({"id": "host-1", "setup": setup}))
    };
    let setup = |keys: &[&str]| try_setup(keys, false);
    assert_eq!(
        setup(&[ED25519]).unwrap()["status"]["ssh"]["verified"],
        true
    );
    let sent = r.sent("git.setup").remove(0);
    assert_eq!(sent["auth"], "deploy-key");
    assert_eq!(sent["hostKeys"], json!([ED25519]));

    // one GitHub does not publish, beside its own: GitHub's list is read, then the user is asked,
    // natively, about the stranger and not about the genuine one
    let stranger = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let both = [ED25519, stranger];
    known["ssh"]["scanned"] = json!([
        {"algorithm": "ED25519", "fingerprint": ED25519},
        {"algorithm": "RSA", "fingerprint": stranger}
    ]);
    let v = view(known.clone());
    assert_eq!(
        (&v["hostKey"], &v["unpublished"]),
        (&json!("mismatch"), &json!([stranger]))
    );
    // nobody clicked: nothing is asked, and nothing sent
    let asked = ask_in(&r.m.app, true, || {});
    assert_eq!(try_setup(&both, true).unwrap(), Value::Null);
    assert!(asked.messages.lock().unwrap().is_empty());
    let asked = ask_in(&r.m.app, false, || {});
    assert_eq!(setup(&both).unwrap(), Value::Null);
    assert_eq!(
        r.sent("git.setup").len(),
        1,
        "nothing is sent without a yes"
    );
    let message = asked.messages.lock().unwrap()[0].clone();
    assert!(message.contains("not a key GitHub publishes"), "{message}");
    assert!(message.contains(&format!("RSA {stranger}")), "{message}");
    assert!(!message.contains(ED25519), "{message}");
    assert_eq!(r.forge.asked(), ["GET api.github.com/meta"]);
    ask_in(&r.m.app, true, || {});
    assert!(setup(&both).unwrap().is_object());
    assert_eq!(r.sent("git.setup").len(), 2);

    // accepted once: these are not asked about again, others are
    known["ssh"]["hostKeyAccepted"] = json!(true);
    r.on_server("git.status", known);
    let asked = ask_in(&r.m.app, false, || {});
    assert!(setup(&both).unwrap().is_object());
    assert!(asked.messages.lock().unwrap().is_empty());
    assert_eq!(setup(&[stranger]).unwrap(), Value::Null);
    assert_eq!(asked.messages.lock().unwrap().len(), 1);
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
    r.choose(SSH);
    let e = r.add(SSH, PUBLIC).unwrap_err();
    assert!(e.contains("not signed in"), "{e}");
    assert_eq!(r.recorded()[0].title, None, "shown, so it may be added");

    r.sign_in("forge.test");
    // the forge of before is remembered for a while: a new look
    let forges = crate::features::state_of::<MockRuntime, Forges>(r.m.app.handle(), "server");
    forges.unwrap().forget();
    r.choose(SSH);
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
    let done = r.add(SSH, PUBLIC).unwrap();
    assert_eq!(done, json!({"line": null, "next": null}));
    assert_eq!(r.on_forge(), [PUBLIC]);
    let title = deploy_keys::title("Studio", PUBLIC);
    assert_eq!(r.forge.keys.lock()[0]["title"], title);
    assert_eq!(r.recorded()[0].title.as_ref(), Some(&title));

    // again, with a login that expired: that says nothing of the key that is there
    let post = "POST forge.test/api/v3/repos/ada/notes/keys";
    r.forge.answer(post, 401, Value::Null);
    let no = r.add(SSH, PUBLIC).unwrap();
    assert!(no["line"].as_str().unwrap().contains("Sign in again"));
    assert_eq!(r.recorded()[0].title.as_ref(), Some(&title));

    // refused the first time: nothing of it is kept, and the page is told what to do instead
    let data = r.m.data();
    let host = store::find(&data, "host-1").unwrap().unwrap();
    store::forget_deploy_key(&data, &host.host_id, PUBLIC).unwrap();
    let why = json!({"message": "Deploy keys are disabled for this repository"});
    r.forge.keys.lock().clear();
    r.forge.instead.lock().clear();
    r.forge.answer(post, 422, why);
    let no = r.add(SSH, PUBLIC).unwrap();
    assert_eq!(no["next"], "token");
    assert!(r.recorded().is_empty());

    let sent = format!("{:?}", r.m.stub.call_args.lock().unwrap());
    assert!(!sent.contains(SENTINEL));
    let file = std::fs::read_to_string(store::path(&r.m.data())).unwrap();
    assert!(!file.contains(SENTINEL));
}

/// A write key goes where the user said, and nowhere a server says.
#[test]
fn a_key_is_added_only_to_the_repository_the_user_chose() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    r.sign_in("forge.test");
    r.on_server("git.status", status(SSH, "forge.test", 2222, false));
    r.choose(SSH);
    let other = "ssh://git@forge.test:2222/ada/diary.git";

    // the server has another repository, or another key, than the page showed
    r.on_server("git.status", status(other, "forge.test", 2222, false));
    let e = r.add(SSH, PUBLIC).unwrap_err();
    assert!(e.contains("another key or repository"), "{e}");
    let swapped = with_key(status(SSH, "forge.test", 2222, false), OLD);
    r.on_server("git.status", swapped);
    let e = r.add(SSH, PUBLIC).unwrap_err();
    assert!(e.contains("another key or repository"), "{e}");
    // it named another one, and the page showed that: not the one chosen here, also when the page asks
    // the server to scan the host again
    r.on_server("git.status", status(other, "forge.test", 2222, false));
    r.prepare(other, false);
    let e = r.add(other, PUBLIC).unwrap_err();
    assert!(e.contains("not the repository you chose"), "{e}");
    assert_eq!((r.posts(), r.recorded()[0].title.as_ref()), (0, None));

    // nothing was chosen since the app started: the user is asked, by the repository's name
    let forges = crate::features::state_of::<MockRuntime, Forges>(r.m.app.handle(), "server");
    let forges = forges.unwrap();
    forges.forget();
    r.on_server("git.status", status(SSH, "forge.test", 2222, false));
    let asked = ask_in(&r.m.app, false, || {});
    assert_eq!(r.add(SSH, PUBLIC).unwrap(), Value::Null);
    let message = asked.messages.lock().unwrap()[0].clone();
    assert!(
        message.contains("Add a write key to ada/notes on"),
        "{message}"
    );
    assert_eq!(r.posts(), 0);
    // what the server has is looked at again after the yes
    let replies = r.m.stub.replies.clone();
    ask_in(&r.m.app, true, move || {
        let swapped = status(other, "forge.test", 2222, false);
        let mut replies = replies.lock().unwrap();
        replies.insert("git.status", Some(Ok(swapped)));
    });
    r.add(SSH, PUBLIC).unwrap_err();
    assert_eq!(r.posts(), 0);
    r.on_server("git.status", status(SSH, "forge.test", 2222, false));
    let asked = ask_in(&r.m.app, true, || {});
    assert_eq!(r.add(SSH, PUBLIC).unwrap()["line"], Value::Null);
    assert_eq!(r.add(SSH, PUBLIC).unwrap()["line"], Value::Null);
    assert_eq!(asked.messages.lock().unwrap().len(), 1, "asked once");
    assert_eq!(r.on_forge(), [PUBLIC]);
}

/// Forgejo takes no second key of a title.
#[test]
fn a_new_key_is_added_beside_the_old_one_which_then_goes() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    r.sign_in("forge.test");
    r.on_server(
        "git.status",
        with_key(status(SSH, "forge.test", 2222, true), OLD),
    );
    r.choose(SSH);
    assert_eq!(r.add(SSH, OLD).unwrap()["line"], Value::Null);
    let mut both = with_key(status(SSH, "forge.test", 2222, true), OLD);
    both["ssh"]["nextKey"] = json!({"source": "made", "public": PUBLIC, "fingerprint": "SHA256:n"});
    r.on_server("git.status", both);
    assert_eq!(r.add(SSH, PUBLIC).unwrap()["line"], Value::Null);
    assert_eq!(r.on_forge(), [OLD, PUBLIC]);
    r.on_server("git.status", status(SSH, "forge.test", 2222, true));
    assert_eq!(r.tidy(&[]), json!([]));
    assert_eq!(r.on_forge(), [PUBLIC]);
}

/// A key the user put on the forge themselves is never taken off it.
#[test]
fn a_key_added_by_hand_is_not_writers_to_remove() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    r.sign_in("forge.test");
    r.on_server("git.status", status(SSH, "forge.test", 2222, true));
    r.choose(SSH);
    let there = json!({"id": 1, "title": "server", "key": PUBLIC, "read_only": false});
    r.forge.keys.lock().push(there);
    assert_eq!(r.add(SSH, PUBLIC).unwrap()["line"], Value::Null);
    assert_eq!(r.recorded()[0].title, None);
    // one that cannot write stays too, and a new key is what helps
    r.forge.keys.lock()[0]["read_only"] = json!(true);
    let no = r.add(SSH, PUBLIC).unwrap();
    assert_eq!(no["next"], "new-key");
    assert!(no["line"]
        .as_str()
        .unwrap()
        .contains("without write access"));
    r.on_server(
        "git.remote.remove",
        json!({"kind": "private", "sshReady": true}),
    );
    ask_in(&r.m.app, true, || {});
    let done = r
        .call("server_git_remove", json!({"id": "host-1"}))
        .unwrap();
    assert_eq!(done["keysLeft"].as_array().unwrap().len(), 1);
    assert_eq!(r.on_forge(), [PUBLIC]);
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
    assert_eq!(r.tidy(&[]), json!([]));
    assert_eq!(r.on_forge(), [OLD, PUBLIC]);

    r.on_server("git.status", status(SSH, "forge.test", 2222, true));
    let v = r.call("server_git_view", id).unwrap();
    assert_eq!(v["oldKeys"], true);
    assert_eq!(r.tidy(&[]), json!([]));
    assert_eq!(r.on_forge(), [PUBLIC]);
    assert_eq!(r.recorded().len(), 1);

    // one the user added themselves is theirs to delete, and they are told until they say they know
    r.keep(OLD, None);
    let left = json!([{
        "line": "If you added the server's deploy key on GitHub, delete it",
        "page": "https://forge.test/ada/notes/settings/keys/new",
        "public": OLD
    }]);
    assert_eq!(r.tidy(&[]), left);
    assert_eq!(r.tidy(&[]), left, "the page may have been closed before");
    assert_eq!(r.on_forge(), [PUBLIC, OLD]);
    // (the key in use is not forgotten by a word about another)
    assert_eq!(r.tidy(&[OLD, PUBLIC]), json!([]));
    assert_eq!(r.recorded().len(), 1);
    // nor is any while the vault is not open: such a server says nothing
    r.on_server("git.status", json!({}));
    assert_eq!(r.tidy(&[]), json!([]));
    assert_eq!(r.recorded().len(), 1);
}

#[test]
fn a_remote_and_a_server_take_their_key_with_them_on_a_yes() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    r.sign_in("forge.test");
    r.keep(PUBLIC, Some("Writer: Studio"));
    r.on_server("git.status", status(SSH, "forge.test", 2222, true));
    r.on_server(
        "git.remote.remove",
        json!({"kind": "private", "sshReady": true}),
    );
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

    // another remote came while the question was open: the yes was not about that one
    let replies = r.m.stub.replies.clone();
    ask_in(&r.m.app, true, move || {
        let mut other = status(SSH, "forge.test", 2222, true);
        other["remote"] = json!("forge.test/ada/other");
        let mut replies = replies.lock().unwrap();
        replies.insert("git.status", Some(Ok(other)));
    });
    let e = r.call("server_git_remove", id.clone()).unwrap_err();
    assert!(e.contains("another remote"), "{e}");
    assert!(r.sent("git.remote.remove").is_empty());
    r.on_server("git.status", status(SSH, "forge.test", 2222, true));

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
    // and stays on record after its server, to be tried again and told of
    let left = |dismissed: &[&str]| {
        let args = json!({"dismissed": dismissed});
        r.call("server_git_keys_left", args).unwrap()
    };
    assert_eq!(left(&[]), done["keysLeft"]);
    assert_eq!(r.on_forge(), [PUBLIC]);
    r.forge.instead.lock().clear();
    assert_eq!(left(&[]), json!([]));
    let file = || std::fs::read_to_string(store::path(&r.m.data())).unwrap();
    assert!(r.on_forge().is_empty() && !file().contains("AAAAC3Nz"));
    // one the user knows of is not said again
    let by_hand = DeployKey {
        site: "Forge".into(),
        host: "elsewhere.test".into(),
        owner: "ada".into(),
        repo: "notes".into(),
        public: OLD.into(),
        title: None,
    };
    store::keep_deploy_key(&r.m.data(), "gone", by_hand).unwrap();
    assert_eq!(left(&[]).as_array().unwrap().len(), 1);
    assert_eq!(left(&[OLD]), json!([]));
    assert!(!file().contains("AAAAC3N0"));
}

/// Another window gives the server a key while this one unlinks it, or asks it what is in use: that key
/// is not one of those that go.
#[test]
fn a_key_that_comes_meanwhile_is_not_taken_away() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    r.sign_in("forge.test");
    let (data, forge) = (r.m.data(), r.forge.clone());
    let host_id = store::find(&data, "host-1").unwrap().unwrap().host_id;
    let comes = |cmd: &'static str| {
        let (data, forge, host_id) = (data.clone(), forge.clone(), host_id.clone());
        let act = move || {
            let key = DeployKey {
                site: "GitHub".into(),
                host: "forge.test".into(),
                owner: "ada".into(),
                repo: "notes".into(),
                public: PUBLIC.into(),
                title: Some("Writer: Studio".into()),
            };
            store::keep_deploy_key(&data, &host_id, key).unwrap();
            let there =
                json!({"id": 9, "title": "Writer: Studio", "key": PUBLIC, "read_only": false});
            forge.keys.lock().push(there);
        };
        let mut during = r.m.stub.during.lock().unwrap();
        during.insert(cmd, Box::new(act));
    };
    let old = with_key(status(SSH, "forge.test", 2222, true), OLD);
    for cmd in ["git.remote.remove", "git.status"] {
        r.forge.keys.lock().clear();
        for key in r.recorded() {
            store::forget_deploy_key(&data, &host_id, &key.public).unwrap();
        }
        r.keep(OLD, Some("Writer: Studio"));
        let alone = json!({"kind": "private", "sshReady": true});
        r.on_server("git.status", old.clone());
        r.on_server("git.remote.remove", alone.clone());
        ask_in(&r.m.app, true, || {});
        if cmd == "git.status" {
            r.on_server("git.status", alone);
            comes(cmd);
            assert_eq!(r.tidy(&[]), json!([]));
        } else {
            comes(cmd);
            let args = json!({"id": "host-1"});
            let done = r.call("server_git_remove", args).unwrap();
            assert_eq!(done["keysLeft"], json!([]), "{cmd}");
        }
        assert_eq!(r.on_forge(), [PUBLIC], "{cmd}");
        assert_eq!(r.recorded().len(), 1, "{cmd}");
    }
}

/// The key was copied and added on the forge, and the setup was given up before it was seen to work.
#[test]
fn a_key_that_was_shown_is_one_to_tell_of() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let r = Rig::new();
    let id = json!({"id": "host-1"});
    // a key file is to take over for another repository: the address is not the one of the key in use
    let mut other = status(SSH, "forge.test", 2222, true);
    other["ssh"]["nextKey"] =
        json!({"source": "mounted", "public": OLD, "fingerprint": "SHA256:n"});
    r.on_server("git.status", other);
    r.call("server_git_view", id.clone()).unwrap();
    assert!(r.recorded().is_empty());
    r.on_server("git.status", status(SSH, "forge.test", 2222, false));
    for _ in 0..2 {
        r.call("server_git_view", id.clone()).unwrap();
    }
    assert_eq!(r.recorded().len(), 1, "once");
    let alone = json!({"kind": "private", "sshReady": true});
    r.on_server("git.remote.remove", alone.clone());
    ask_in(&r.m.app, true, || {});
    let done = r.call("server_git_remove", id.clone()).unwrap();
    let line = done["keysLeft"][0]["line"].as_str().unwrap();
    assert!(line.starts_with("If you added"), "{line}");
    // signed in, the forge says whether it is there
    r.on_server("git.status", alone);
    r.sign_in("forge.test");
    let forges = crate::features::state_of::<MockRuntime, Forges>(r.m.app.handle(), "server");
    forges.unwrap().forget();
    r.forge
        .keys
        .lock()
        .push(json!({"id": 1, "title": "mine", "key": PUBLIC, "read_only": false}));
    assert_eq!(r.tidy(&[]).as_array().unwrap().len(), 1);
    assert_eq!(r.on_forge(), [PUBLIC], "the user's to delete");
    r.forge.keys.lock().clear();
    assert_eq!(r.tidy(&[]), json!([]));
    assert!(r.recorded().is_empty());
}
