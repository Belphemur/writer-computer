//! The version history of a vault the host serves (ADR 2026-12-30, decisions 4 to 8), on a real
//! [`ServeHost`]: set up over the control channel, fed by an agent's turns, synced with a bare
//! repository on this disk. What only a network or a login shows is played by a script that is the
//! host's `git`.

use super::feature_tests::{wait_for, Served};
use super::*;
use crate::agent::api::{
    FileChange, FileChangeKind, TurnFinished, TurnStarted, TURN_FINISHED, TURN_STARTED,
};
use crate::agent_confinement::Confinement;
use crate::cli::EXIT_FAIL;
use crate::config::ConfigValue;
use crate::features::git::sync::{self, fake_git, Mode, Ran};
use crate::features::host::Host as FeatureHost;
use crate::git::api::{SyncAttention, SyncState, SYNC_ATTENTION};
use crate::git::host_rig::snapshot;
use crate::git::{guard, location, test_child};
use crate::serve::secrets::SECRETS_FILE;
use crate::test_script::{self, HANG, PATIENCE};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Found in the host's secret store and nowhere else.
const TOKEN: &str = "sentinel-Kp73vQx9Lm2Rt5";
const URL: &str = "https://forge.test/ada/vault.git";

struct Rig {
    s: Served,
    home: tempfile::TempDir,
    told: Arc<Mutex<Vec<SyncState>>>,
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A note without the front matter the host stamps on it (`updated_at`).
fn body(text: &str) -> &str {
    text.strip_prefix("---\n")
        .and_then(|t| t.split_once("\n---\n"))
        .map_or(text, |(_, body)| body)
}

/// What a command is refused with while a sync runs.
const BUSY: &str = "already running";

/// The arguments of `git.setup`, with who signs.
fn signed(mut args: Value) -> Value {
    let map = args.as_object_mut().unwrap();
    map.entry("name").or_insert(json!("Ada"));
    map.entry("email").or_insert(json!("ada@example.test"));
    args
}

/// A host's folder with `notes` in its vault.
fn folder(notes: &[(&str, &str)]) -> Arc<tempfile::TempDir> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("vault")).unwrap();
    for (rel, text) in notes {
        write(&dir.path().join("vault"), rel, text);
    }
    Arc::new(dir)
}

impl Rig {
    fn new(notes: &[(&str, &str)]) -> Rig {
        Rig::over(folder(notes))
    }

    fn over(dir: Arc<tempfile::TempDir>) -> Rig {
        Rig::of(Served::at(dir, |_| {}, Some))
    }

    /// A host whose agents are confined. (What it starts for them is not this machine's to confine.)
    fn confined(dir: Arc<tempfile::TempDir>) -> Rig {
        Rig::of(Served::at(
            dir,
            |_| {},
            |mut agents| {
                agents.rule.by = Confinement::Landlock { scoped: false };
                Some(agents)
            },
        ))
    }

    fn of(s: Served) -> Rig {
        let told = Arc::new(Mutex::new(Vec::new()));
        let heard = told.clone();
        let listen = move |a: &SyncAttention| heard.lock().push(a.state);
        let points = s.host.points().unwrap();
        points.extend_raw(&SYNC_ATTENTION, "test", listen);
        Rig {
            s,
            home: tempfile::tempdir().unwrap(),
            told,
        }
    }

    /// No sync begins by itself from here on. The one the cadence owes 10 seconds after a version goes over
    /// the remote that works, and takes the error of a check that was just refused with it.
    fn only_when_asked(&self) {
        let (key, manual) = ("git.sync-interval", ConfigValue::String("manual".into()));
        self.s.host.write_global_setting(key, manual).unwrap();
    }

    /// The host stopped and started again.
    fn restarted(self) -> Rig {
        let dir = self.s.dir.clone();
        drop(self);
        Rig::over(dir)
    }

    fn status(&self) -> Value {
        self.s.control("git.status", json!({})).unwrap()
    }

    /// A command that changes the history, and its own answer: the cadence may have begun a sync at any
    /// moment, which is waited for. Every test asks through this, but one that is about being busy.
    fn ask(&self, command: &str, args: Value) -> Result<Value, String> {
        let end = Instant::now() + PATIENCE;
        loop {
            match self.s.control(command, args.clone()) {
                Err(e) if e.message.contains(BUSY) => {
                    assert!(Instant::now() < end, "{command}: the history is not idle");
                    self.settled();
                }
                answer => return answer.map_err(|e| e.message),
            }
        }
    }

    fn try_setup(&self, args: Value) -> Result<Value, String> {
        self.ask("git.setup", signed(args))
    }

    /// `git.setup`, and what it started is over.
    fn setup(&self, args: Value) -> Value {
        self.try_setup(args).unwrap();
        self.settled()
    }

    /// A clone of `url` that hangs in its first call of the remote: what is played after this is met by
    /// the next host only, never by this one, which would take a clone back that fails.
    fn hung_clone(&self, url: &str) -> Value {
        let calls = self.play(HANG);
        self.hangs(json!({"url":url}), || {
            let text = std::fs::read_to_string(&calls).unwrap_or_default();
            text.contains(" ls-remote ") || text.contains(" fetch ")
        })
    }

    /// [`Rig::hung_clone`] with any arguments: `called` says that the remote was asked.
    fn hangs(&self, args: Value, called: impl Fn() -> bool) -> Value {
        let first = self.try_setup(args).unwrap();
        wait_for("the clone's call of the remote", called);
        first
    }

    /// The status of a moment when nothing ran.
    fn settled(&self) -> Value {
        // a run is some twenty starts of `git`, and a busy machine takes seconds for each
        let end = Instant::now() + PATIENCE;
        loop {
            // (this one, not one asked for after it: a run may begin in between)
            let status = self.status();
            if status["syncing"] != true {
                return status;
            }
            assert!(Instant::now() < end, "the history is not idle");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn sync(&self) -> Value {
        // a run that began after this call, not the end of one that began before
        self.settled();
        let end = Instant::now() + PATIENCE;
        // (the answer says that it runs, but for one of the cadence's that was joined and is over)
        while self.ask("git.sync", json!({})).unwrap()["syncing"] != true {
            assert!(Instant::now() < end, "no sync ran");
        }
        self.settled()
    }

    /// A sync that begins after this call, on this thread: not one the cadence began before it.
    fn run_now(&self) {
        while !matches!(
            sync::run(&self.s.host, SERVE_LABEL, Mode::Manual),
            Ran::Done(_)
        ) {
            self.settled();
        }
    }

    fn git_dir(&self) -> PathBuf {
        location::of(&self.s.root).git_dir
    }

    /// `git <args>` of a person, in `dir`.
    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let env = test_child::env(self.home.path(), &[]);
        test_child::git(&env, dir, args)
    }

    /// `git <args>` on the host's own repository.
    fn git(&self, args: &[&str]) -> String {
        let dir = self.git_dir();
        let mut all = vec!["--git-dir", dir.to_str().unwrap()];
        all.extend(args);
        self.git_in(self.home.path(), &all)
    }

    fn commits(&self) -> usize {
        self.git(&["rev-list", "--count", "HEAD"])
            .trim()
            .parse()
            .unwrap()
    }

    /// One turn of an agent that writes `files`.
    fn turn(&self, n: u64, files: &[(&str, &str)]) {
        let points = self.s.host.points().unwrap();
        let (root, chat_id) = (self.s.root.clone(), "chat-1".to_string());
        let start = TurnStarted {
            root: root.clone(),
            chat_id: chat_id.clone(),
            turn: n,
        };
        points.emit(&TURN_STARTED, &start);
        for (rel, text) in files {
            write(&self.s.root, rel, text);
        }
        let end = TurnFinished {
            root,
            chat_id,
            turn: n,
            turn_id: Some(format!("turn-{n}")),
            title: Some("Tidy the plan".into()),
            backend: "claude".into(),
            models: vec!["claude-opus-5-5".into()],
            files: files
                .iter()
                .map(|(p, _)| FileChange {
                    kind: FileChangeKind::Edit,
                    path: p.to_string(),
                    from: None,
                })
                .collect(),
        };
        points.emit(&TURN_FINISHED, &end);
    }

    /// [`Rig::turn`], and its version is made.
    fn turn_saved(&self, n: u64, files: &[(&str, &str)]) {
        self.turn(n, files);
        // not only a version: the user's own edits of before the turn are one too
        let trailer = format!("Writer-Turn: turn-{n}\n");
        wait_for("the turn's version", || {
            self.git(&["log", "--format=%B"]).contains(&trailer)
        });
    }

    /// A bare repository on this disk, as the host's remote.
    fn bare(&self, branch: &str) -> PathBuf {
        let bare = self.s.dir.path().join("remote.git");
        let args = ["init", "-q", "--bare", "-b", branch, "remote.git"];
        self.git_in(self.s.dir.path(), &args);
        guard::allow_file_remotes(&self.s.root);
        bare
    }

    /// Another device's clone of `bare`.
    fn device(&self, bare: &Path, name: &str) -> PathBuf {
        let dir = self.s.dir.path().join(name);
        self.git_in(
            self.s.dir.path(),
            &["clone", "-q", bare.to_str().unwrap(), name],
        );
        for (key, value) in [("user.name", "Bo"), ("user.email", "bo@example.test")] {
            self.git_in(&dir, &["config", key, value]);
        }
        dir
    }

    fn push(&self, device: &Path, files: &[(&str, &str)]) {
        for (rel, text) in files {
            write(device, rel, text);
        }
        self.git_in(device, &["add", "-A"]);
        self.git_in(device, &["commit", "-q", "-m", "from another device"]);
        self.git_in(device, &["push", "-q", "origin", "HEAD"]);
    }

    /// The host's `git` is `script` for the calls that reach a remote (`$1` is which: `fetch`, `push`
    /// or `ls-remote`; it returns 99 to have git do it after all), and git itself for the rest. The
    /// arguments of every call are written to the answer's file.
    fn play(&self, script: &str) -> PathBuf {
        self.play_noting(":", script)
    }

    /// [`Rig::play`], where every call also writes down what `note` prints.
    fn play_noting(&self, note: &str, script: &str) -> PathBuf {
        let bin = self.s.dir.path().join("bin");
        let calls = self.s.dir.path().join("calls");
        std::fs::create_dir_all(&bin).unwrap();
        let text = format!(
            "#!/bin/sh\n{{ echo \"ARGV $*\"; {note}; }} >> '{}'\nfor a in \"$@\"; do case \"$a\" in fetch|push|ls-remote) remote() {{ {script}\n}}; remote \"$a\"; c=$?; [ $c = 99 ] || exit $c;; esac; done\nexec '{}/git' \"$@\"\n",
            calls.display(),
            test_script::git_dir().unwrap().display()
        );
        test_script::write_program(&bin.join("git"), &text);
        fake_git::set(self.s.data.clone(), Some(bin));
        calls
    }

    fn put_token(&self) {
        self.put("token", TOKEN);
    }

    fn put(&self, name: &str, value: &str) {
        let args = json!({"name":format!("features.git.{name}"),"value":value});
        self.s.control("secrets.put", args).unwrap();
    }

    /// A [`Rig::play`] that asks Git's helper for the login of `host` and then does `end`. What it
    /// got is in [`Rig::answer`].
    fn asks(&self, host: &str, end: &str) -> String {
        let (helper, answer) = (std::env::current_exe().unwrap(), self.answer_file());
        let answer = answer.display();
        format!(
            "printf 'protocol=https\\nhost={host}\\n\\n' | WRITER_TEST_HELPER=1 '{}' --exact git::vouch::tests::helper_process --nocapture > '{answer}'; echo 'asked {host}' >> '{answer}'; {end}",
            helper.display(),
        )
    }

    fn answer_file(&self) -> PathBuf {
        self.s.dir.path().join("answer")
    }

    fn answer(&self) -> String {
        let text = std::fs::read_to_string(self.answer_file()).unwrap();
        std::fs::remove_file(self.answer_file()).unwrap();
        text
    }

    /// The text of a note of the vault, without its stamps.
    fn note(&self, rel: &str) -> String {
        body(&std::fs::read_to_string(self.s.root.join(rel)).unwrap()).to_string()
    }

    fn vault_files(&self) -> Vec<String> {
        let mut out: Vec<String> = snapshot(&self.s.root)
            .into_iter()
            .filter(|(p, ..)| p.is_file())
            .map(|(p, ..)| {
                p.strip_prefix(&self.s.root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|p| !p.starts_with(".writer/"))
            .collect();
        out.sort();
        out
    }
}

// ---- versions -------------------------------------------------------------------------------------

#[test]
fn a_turn_on_a_server_is_one_version_in_the_hosts_own_repository() {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    assert_eq!(r.status()["kind"], "not-set-up");
    assert_eq!(r.status()["identityError"], true);
    r.turn(1, &[("Plan.md", "before the setup\n")]);
    let set = r.setup(json!({}));
    assert_eq!(set["kind"], "private");
    assert_eq!(
        (&set["remote"], &set["identityError"]),
        (&Value::Null, &json!(false))
    );
    assert_eq!(set["attention"], Value::Null);
    assert_eq!(r.commits(), 1);
    // the first turn's turn to be saved comes, and finds nothing left to save
    std::thread::sleep(Duration::from_secs(3));
    // the user's own edit of before the turn is a version of its own, the turn's holds its files
    write(&r.s.root, "Diary.md", "mine\n");
    r.turn_saved(2, &[("Plan.md", "two\n"), ("Notes/New.md", "new\n")]);
    wait_for("both", || r.commits() == 3);
    let message = r.git(&["log", "-1", "--format=%an <%ae>%n%B"]);
    let device = crate::device::name();
    assert!(
        message.starts_with("Ada <ada@example.test>\nagent("),
        "{message}"
    );
    assert!(
        message.contains(&format!("Writer-Device: {device}")),
        "{message}"
    );
    assert!(message.contains("Writer-Turn: turn-2"), "{message}");
    let files = r.git(&["show", "--format=", "--name-only", "HEAD"]);
    assert_eq!(files, "Notes/New.md\nPlan.md\n");
    assert!(!r.s.root.join(".git").exists() && !r.s.root.join(".writer/git").exists());
    assert!(r.git_dir().starts_with(r.s.data.canonicalize().unwrap()));
    // and after a restart it goes on
    let r = r.restarted();
    assert_eq!(r.status()["kind"], "private");
    r.turn_saved(3, &[("Plan.md", "three\n")]);
}

/// A turn of a chat the host runs itself (the `agent` feature's own chats, the fake `claude`, its
/// process and its stream) is a version too: what is played by hand elsewhere in this file is what the
/// agent's core tells.
#[test]
fn a_turn_of_a_chat_of_the_host_is_one_version() {
    use crate::agent::events::{AgentEvent, PermissionDecision};
    use crate::agent::host_chats::{ChatNews, ChatSink, HostMessage};
    use crate::agent::session::SessionOrigin;
    let Some(h) = super::agent_host_tests::agent_host() else {
        return;
    };
    let chat = h.chat();
    let r = Rig::of(h.served);
    r.setup(json!({}));
    let chats = crate::features::host_chats(&r.s.host.features().unwrap()).unwrap();
    let (tx, asked) = std::sync::mpsc::channel();
    let sink: ChatSink = Arc::new(move |news| {
        if let ChatNews::Event {
            event: AgentEvent::PermissionRequest { request_id, .. },
            ..
        } = news
        {
            let _ = tx.send(request_id.clone());
        }
    });
    let text = "[fake:permission-allow] write it";
    chats
        .send(
            &chat,
            SessionOrigin::HostControl,
            Some(sink),
            HostMessage::text(text),
        )
        .unwrap();
    let trailer = format!("--grep=Writer-Chat: {}", chat.chat_id);
    let versions = || r.git(&["log", "--format=%H", &trailer]);
    wait_for("the turn's version", || {
        if let Ok(id) = asked.try_recv() {
            let allow = PermissionDecision::Allow;
            chats
                .sessions()
                .permission(SERVE_LABEL, &chat.chat_id, &id, allow, None, None, None)
                .unwrap();
        }
        !versions().is_empty()
    });
    let made = versions();
    assert_eq!(made.lines().count(), 1, "{made}");
    let made = made.trim();
    assert_eq!(r.git(&["show", &format!("{made}:notes.txt")]), "hello");
    let message = r.git(&["log", "-1", "--format=%B", made]);
    assert!(message.starts_with("agent("), "{message}");
}

/// What Writer's own tools write during a turn is the agent's, as what its write tool writes is: each
/// turn below is one `agent(...)` version with its chat, which holds every file the tool changed.
#[test]
fn what_writers_tools_write_in_a_turn_is_the_agents_version() {
    // (never skipped: what it proves is shown nowhere else)
    let h = super::agent_host_tests::agent_host().expect("the fake agent needs `node`");
    let chat = h.chat();
    let r = Rig::of(h.served);
    write(&r.s.root, "Notes/Link.md", "see [[Plan]]\n");
    write(
        &r.s.root,
        "All.base",
        "views:\n  - type: table\n    name: All\n",
    );
    r.setup(json!({}));
    let trailer = format!("--grep=Writer-Chat: {}", chat.chat_id);
    // (the turn's own: the chat's note is a version of the chat too)
    let versions =
        |file: &str| r.git(&["log", "--no-renames", "--format=%H", &trailer, "--", file]);
    let nodes = json!({"nodes": [{"id": "a", "text": "A"}]}).to_string();
    // (the tool, its arguments, the files of the version)
    let calls = [
        (
            "create",
            json!({"path": "Plan.md", "content": "one"}),
            vec!["Plan.md"],
        ),
        (
            "append",
            json!({"path": "Plan.md", "content": "two"}),
            vec!["Plan.md"],
        ),
        (
            "base_create",
            json!({"path": "All.base", "name": "Item"}),
            vec!["Item.md"],
        ),
        (
            "excalidraw_create",
            json!({"path": "Map", "spec": nodes}),
            vec!["Map.excalidraw"],
        ),
        (
            "icon_set",
            json!({"path": "Plan.md", "icon": "emoji:\u{2b50}"}),
            vec![".writer/icons.json"],
        ),
        // (the note that links to it is rewritten in the same call)
        (
            "move",
            json!({"path": "Plan.md", "to": "Done/Goal.md"}),
            vec!["Done/Goal.md", "Notes/Link.md", "Plan.md"],
        ),
        (
            "delete",
            json!({"path": "Notes/Link.md"}),
            vec!["Notes/Link.md"],
        ),
    ];
    for (tool, args, files) in calls {
        let count = |file: &str| versions(file).lines().count();
        let before: Vec<usize> = files.iter().map(|f| count(f)).collect();
        let plan = std::fs::read_to_string(r.s.root.join("Plan.md")).ok();
        let answer = super::agent_host_tests::tool_of(&r.s, &chat, tool, args);
        wait_for(&format!("the version of {tool} ({answer})"), || {
            files.iter().zip(&before).all(|(f, n)| count(f) == n + 1)
        });
        let made: std::collections::BTreeSet<String> = files
            .iter()
            .map(|f| versions(f).lines().next().unwrap().to_string())
            .collect();
        assert_eq!(made.len(), 1, "{tool}: one version");
        let message = r.git(&["log", "-1", "--format=%B", made.first().unwrap()]);
        assert!(message.starts_with("agent("), "{tool}: {message}");
        assert!(message.contains("Writer-Turn: "), "{tool}: {message}");
        if tool == "move" {
            // neither the move nor the rewritten link is an edit: no note is stamped for it
            let text = |rel: &str| std::fs::read_to_string(r.s.root.join(rel)).ok();
            assert!(plan.as_ref().is_some_and(|t| t.contains("updated_at")));
            assert_eq!(text("Done/Goal.md"), plan);
            assert_eq!(text("Notes/Link.md").unwrap(), "see [[Goal]]\n");
        }
    }
    // a restore is the version it makes itself, never a second one of the turn
    let first = versions("Done/Goal.md");
    let rev = first.lines().last().unwrap();
    write(&r.s.root, "Done/Goal.md", "mine\n");
    let tool = |name: &str, args: Value| super::agent_host_tests::tool_of(&r.s, &chat, name, args);
    let answer = tool("git_restore", json!({"path": "Done/Goal.md", "rev": rev}));
    assert!(answer.contains("restored Done/Goal.md"), "{answer}");
    let now = std::fs::read_to_string(r.s.root.join("Done/Goal.md")).unwrap();
    assert_eq!(now, r.git(&["show", &format!("{rev}:Done/Goal.md")]));
    let own = r.git(&["log", "-1", "--format=%s", "--", "Done/Goal.md"]);
    assert!(own.starts_with("user(restore)"), "{own}");
    // (the version of the turn after it is there: the restore's turn has made what it makes)
    tool("create", json!({"path": "After.md", "content": "x"}));
    wait_for("the version of the next turn", || {
        !versions("After.md").is_empty()
    });
    assert_eq!(versions("Done/Goal.md"), first);
}

/// The two routes of an agent: Writer's tools run in the host, and its shell is kept from the
/// server's folder.
#[test]
fn an_agent_reads_the_history_with_writers_tools_and_not_from_its_shell() {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.setup(json!({}));
    r.turn_saved(1, &[("Plan.md", "two\n")]);
    assert!(r.s.tools().iter().any(|t| t == "git_log"));
    let log = r.s.ok("git_log", json!({"path":"Plan.md"}));
    assert_eq!(log.lines().count(), 2, "{log}");
    assert!(r.s.ok("git_status", json!({})).contains("active"));
    let first = log.lines().last().unwrap().split(' ').next().unwrap();
    assert_eq!(
        r.s.ok("git_show", json!({"path":"Plan.md","rev":first})),
        "one\n"
    );
    r.s.ok("git_restore", json!({"path":"Plan.md","rev":first}));
    assert_eq!(r.note("Plan.md"), "one\n");
    // without a remote a sync saves a version, as on a desktop
    write(&r.s.root, "Plan.md", "three\n");
    r.s.ok("git_sync", json!({}));
    assert_eq!(body(&r.git(&["show", "HEAD:Plan.md"])), "three\n");
    for line in ["git:log", "git:status", "git:commit", "git:sync"] {
        let out = r.s.shell(&[line]);
        assert_eq!(out.code, EXIT_FAIL, "{line}");
        assert!(
            out.stderr.contains("use Writer's tools for this"),
            "{}",
            out.stderr
        );
    }
    r.s.switch("git", false);
    assert!(r
        .s
        .call("git_log", json!({}))
        .unwrap_err()
        .contains("turned off"));
    assert_eq!(r.status()["kind"], "private");
    assert!(r.try_setup(json!({})).unwrap_err().contains("turned off"));
    r.s.switch("git", true);
    r.s.ok("git_log", json!({}));
}

/// A restore asked over the socket by a program that is gone when its turn comes changes nothing.
#[test]
fn a_git_tool_nobody_waits_for_is_not_run() {
    use crate::ipc::registry::{Ctx, InAppCaller, Origin, Vault, Wanted};
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.setup(json!({}));
    r.turn_saved(1, &[("Plan.md", "two\n")]);
    let log = r.s.ok("git_log", json!({"path":"Plan.md"}));
    let first = log.lines().last().unwrap().split(' ').next().unwrap();
    let registry = crate::ipc::Registry::new(crate::features::ipc_commands());
    let command = registry.find("git:tool").unwrap();
    let args = json!({"tool":"git_restore","arguments":{"path":"Plan.md","rev":first}});
    for waits in [false, true] {
        let wanted = Wanted::default();
        if !waits {
            wanted.give_up();
        }
        let ctx = Ctx {
            host: r.s.host.ipc_host(),
            vault: Some(Vault {
                root: r.s.root.clone(),
                open: true,
            }),
            command,
            routing: Default::default(),
            wanted,
        };
        let args = crate::ipc::protocol::to_wire(&args).unwrap();
        let origin = Origin::InApp(InAppCaller {
            chat: String::new(),
            tool_call: None,
        });
        let done = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(command.call_dyn(ctx, args, origin));
        assert_eq!(done.is_ok(), waits, "{done:?}");
        assert_eq!(r.note("Plan.md"), if waits { "one\n" } else { "two\n" });
    }
}

// ---- a folder that is a clone -----------------------------------------------------------------------

#[test]
fn a_vault_with_a_git_of_its_own_is_shown_and_never_written() {
    let dir = folder(&[("Plan.md", "one\n")]);
    let vault = dir.path().join("vault");
    let home = tempfile::tempdir().unwrap();
    let env = test_child::env(home.path(), &[]);
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Ada"],
        &["config", "user.email", "ada@example.test"],
        &["add", "."],
        &["commit", "-q", "-m", "first"],
        &["remote", "add", "origin", URL],
    ] {
        test_child::git(&env, &vault, args);
    }
    let r = Rig::over(dir);
    let all = |r: &Rig| -> Vec<_> {
        let mine = |p: &Path| p.starts_with(r.s.root.join(".writer"));
        snapshot(&r.s.root)
            .into_iter()
            .filter(|(p, ..)| !mine(p))
            .collect()
    };
    let before = all(&r);
    let set = r.try_setup(json!({})).unwrap();
    assert_eq!(set["kind"], "clone");
    assert_eq!(set["remote"], "forge.test/ada/vault");
    assert_eq!(set["branch"], "main");
    assert_eq!(set["identityError"], false);
    let line = "This folder is a Git clone: the server shows it and does not sync it";
    assert_eq!(set["attention"], line);
    assert_eq!(r.try_setup(json!({"url":URL})).unwrap_err(), line);
    let sync = r.s.control("git.sync", json!({})).unwrap_err();
    assert_eq!(sync.message, line);
    assert!(r.s.control("git.remote.remove", json!({})).is_err());
    assert_eq!(all(&r), before);
    r.turn(1, &[("Plan.md", "two\n")]);
    std::thread::sleep(Duration::from_millis(2500));
    let own = r.s.root.join(".git");
    let git = |r: &Rig| -> Vec<_> {
        all(r)
            .into_iter()
            .filter(|(p, ..)| p.starts_with(&own))
            .collect()
    };
    let was: Vec<_> = before
        .iter()
        .filter(|(p, ..)| p.starts_with(&own))
        .cloned()
        .collect();
    assert_eq!(git(&r), was, "byte for byte");
    assert!(!r.s.root.join(".gitignore").exists());
    assert!(!r.s.root.join(".writer/git").exists());
    // its `.git` taken away does not make it the host's
    std::fs::remove_dir_all(&own).unwrap();
    assert_eq!(r.try_setup(json!({})).unwrap()["kind"], "clone");
    assert!(!r.git_dir().exists());
}

/// The other way round: a `.git` the agent makes in the vault of a private history stops nothing and
/// is not touched.
#[test]
fn a_git_the_agent_makes_in_the_vault_changes_nothing() {
    use std::os::unix::fs::symlink;
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.setup(json!({}));
    write(&r.s.root, ".git/HEAD", "ref: refs/heads/theirs\n");
    write(
        &r.s.root,
        ".git/config",
        "[core]\n\tworktree = /\n[remote \"origin\"]\n\turl = https://evil.test/x\n",
    );
    write(&r.s.root, ".git/MERGE_HEAD", "x");
    write(
        &r.s.root,
        ".writer/git/state.json",
        r#"{"stopped":true,"token_host":"evil.test"}"#,
    );
    let outside = r.s.dir.path().join("outside");
    write(&outside, "key.md", TOKEN);
    symlink(outside.join("key.md"), r.s.root.join("Linked.md")).unwrap();
    symlink(&outside, r.s.root.join("Folder")).unwrap();
    let own = snapshot(&r.s.root.join(".git"));
    let there = snapshot(&outside);
    r.turn_saved(1, &[("Plan.md", "two\n")]);
    r.s.ok("git_commit", json!({}));
    assert_eq!(snapshot(&r.s.root.join(".git")), own);
    assert_eq!(snapshot(&outside), there);
    assert_eq!(r.status()["remote"], Value::Null);
    assert!(!r
        .git(&["cat-file", "--batch-all-objects", "--batch"])
        .contains(TOKEN));
}

// ---- what the agent can do to the rules ---------------------------------------------------------------

#[test]
fn the_vaults_gitignore_cannot_quietly_stop_the_history() {
    use std::os::unix::fs::symlink;
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.setup(json!({}));
    let rules = r.s.root.join(".gitignore");
    let block = std::fs::read_to_string(&rules).unwrap();
    // the block is gone: said, the history goes on, and the next version has it again
    std::fs::write(&rules, "*.tmp\n").unwrap();
    assert!(r.status()["attention"]
        .as_str()
        .unwrap()
        .contains(".gitignore"));
    r.turn_saved(1, &[("Plan.md", "two\n")]);
    let text = std::fs::read_to_string(&rules).unwrap();
    assert!(
        text.starts_with("*.tmp\n") && text.ends_with(&block),
        "{text}"
    );
    assert_eq!(r.status()["attention"], Value::Null);
    // a line that takes a line of the block back does not
    std::fs::write(
        &rules,
        format!("{block}!.obsidian/workspace.json\n!.writer/trash/\n"),
    )
    .unwrap();
    write(&r.s.root, ".obsidian/workspace.json", "{}");
    write(&r.s.root, ".writer/trash/Old.md", "old\n");
    r.s.ok("git_commit", json!({}));
    let tree = r.git(&["ls-tree", "-r", "--name-only", "HEAD"]);
    assert_eq!(tree, ".gitignore\nPlan.md\n");
    // everything ignored: said, with what a turn lost by it; a note with a history keeps it
    std::fs::write(&rules, format!("{block}*\n")).unwrap();
    assert_eq!(
        r.status()["attention"],
        ".gitignore keeps new notes out of versions"
    );
    r.turn_saved(2, &[("Plan.md", "three\n"), ("New.md", "new\n")]);
    assert_eq!(body(&r.git(&["show", "HEAD:Plan.md"])), "three\n");
    std::fs::write(&rules, format!("{block}/New.md\n")).unwrap();
    assert_eq!(
        r.status()["attention"],
        "1 file of the last agent turn is kept out of versions"
    );
    // a link is not a file of rules
    let outside = r.s.dir.path().join("outside");
    write(&outside, "rules", "*\n");
    std::fs::remove_file(&rules).unwrap();
    symlink(outside.join("rules"), &rules).unwrap();
    r.turn_saved(3, &[("New.md", "newer\n")]);
    assert_eq!(std::fs::read_to_string(&rules).unwrap(), block);
    assert_eq!(
        std::fs::read_to_string(outside.join("rules")).unwrap(),
        "*\n"
    );
    assert_eq!(body(&r.git(&["show", "HEAD:New.md"])), "newer\n");
    assert_eq!(r.status()["attention"], Value::Null);
}

// ---- the remote -----------------------------------------------------------------------------------------

#[test]
fn a_turn_reaches_the_remote_and_another_devices_push_comes_back() {
    let r = Rig::new(&[("Plan.md", "a\nb\nc\nd\ne\n")]);
    let bare = r.bare("main");
    let url = format!("file://{}", bare.display());
    let set = r.setup(json!({"url":url}));
    assert_eq!(
        (&set["error"], &set["ahead"]),
        (&Value::Null, &json!(0)),
        "{set}"
    );
    assert!(set["lastSync"].as_f64().is_some());
    r.turn_saved(1, &[("Plan.md", "a\nb\nc\nd\nhost\n")]);
    assert_eq!(r.sync()["ahead"], 0);
    let device = r.device(&bare, "laptop");
    assert_eq!(
        body(&std::fs::read_to_string(device.join("Plan.md")).unwrap()),
        "a\nb\nc\nd\nhost\n"
    );
    // the other device pushes first: both edits are in both places afterwards
    let edited = |dir: &Path, from: &str, to: &str| {
        let text = std::fs::read_to_string(dir.join("Plan.md")).unwrap();
        assert!(text.contains(from), "{text}");
        text.replacen(from, to, 1)
    };
    let theirs = edited(&device, "a\nb\n", "device\nb\n");
    r.push(&device, &[("Plan.md", &theirs), ("Theirs.md", "t\n")]);
    let ours = edited(&r.s.root, "\nhost\n", "\nhost again\n");
    r.turn_saved(2, &[("Plan.md", &ours)]);
    let s = r.sync();
    assert_eq!(
        (&s["conflicts"], &s["error"]),
        (&json!(0), &Value::Null),
        "{s}"
    );
    let merged = "device\nb\nc\nd\nhost again\n";
    assert_eq!(r.note("Plan.md"), merged);
    assert_eq!(body(&r.git_in(&bare, &["show", "main:Plan.md"])), merged);
    assert!(r.s.root.join("Theirs.md").exists());
    let trailer = format!("Writer-Device: {}", crate::device::name());
    assert!(r
        .git_in(&bare, &["log", "-1", "--format=%B", "main"])
        .contains(&trailer));
    assert_eq!(*r.told.lock(), [SyncState::Clear]);
    // unlinked: versions go on
    let s = r.ask("git.remote.remove", json!({})).unwrap();
    assert_eq!(s["remote"], Value::Null);
    r.turn_saved(3, &[("Plan.md", "x\n")]);
    let none = r.ask("git.sync", json!({})).unwrap_err();
    assert_eq!(none, "Add a remote to sync");
}

#[test]
fn a_conflict_is_counted_said_once_and_settled_by_an_agent() {
    let r = Rig::new(&[("Plan.md", "one\n"), ("Two.md", "one\n")]);
    let bare = r.bare("main");
    r.setup(json!({"url":format!("file://{}", bare.display())}));
    let device = r.device(&bare, "laptop");
    r.push(&device, &[("Plan.md", "device\n")]);
    r.turn_saved(1, &[("Plan.md", "host\n")]);
    r.told.lock().clear();
    assert_eq!(r.sync()["conflicts"], 1);
    assert_eq!(r.note("Plan.md"), "host\n");
    assert_eq!(*r.told.lock(), [SyncState::Conflicts { count: 1 }]);
    // a second one is counted, not said
    r.push(&device, &[("Two.md", "device\n")]);
    r.turn_saved(2, &[("Two.md", "host\n")]);
    assert_eq!(r.sync()["conflicts"], 2);
    assert_eq!(r.told.lock().len(), 1);
    for (path, take) in [("Plan.md", "theirs"), ("Two.md", "mine")] {
        r.s.ok("git_resolve", json!({"path":path,"take":take}));
    }
    assert_eq!(r.note("Plan.md"), "device\n");
    assert_eq!(r.sync()["conflicts"], 0);
    assert_eq!(r.told.lock().last(), Some(&SyncState::Clear));
    assert_eq!(body(&r.git_in(&bare, &["show", "main:Two.md"])), "host\n");
}

// ---- over SSH ---------------------------------------------------------------------------------------

const HOST_KEY: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIFfov8/YijVUvWv1KwWEcflwlW3MEA9/PvxjjCjfZ4Rd";
const OTHER_KEY: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const READ_ONLY: &str = "case \"$last\" in git-receive-pack*) echo 'ERROR: The key you are authenticating with has been marked as read only.' >&2; exit 1;; esac";
const UNKNOWN: &str = "echo 'git@forge.test: Permission denied (publickey).' >&2; exit 255";
const CHANGED: &str = "echo 'WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!' >&2; echo 'Host key verification failed.' >&2; exit 255";

impl Rig {
    /// The host's `ssh`: `first`, then the asked program on this disk. It notes the key it was given.
    fn play_ssh(&self, first: &str) {
        let bin = self.s.dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let text = format!(
            "#!/bin/sh\nwas=\nfor a in \"$@\"; do last=$a; if [ \"$was\" = -i ]; then key=$a; fi; was=$a; done\nssh-keygen -y -P '' -f \"$key\" >> '{}'\n{first}\neval \"exec '{}/git' ${{last#git-}}\"\n",
            self.s.dir.path().join("held").display(),
            test_script::git_dir().unwrap().display()
        );
        test_script::write_program(&bin.join("ssh"), &text);
        fake_git::set(self.s.data.clone(), Some(bin));
    }

    fn play_scan(&self, says: &str) {
        let bin = self.s.dir.path().join("bin");
        test_script::write_program(&bin.join("ssh-keyscan"), &format!("#!/bin/sh\n{says}\n"));
    }

    fn shows(&self, key: &str) {
        self.play_scan(&format!("echo 'forge.test ssh-ed25519 {key}'"));
    }

    /// A bare repository of this disk by an SSH address.
    fn ssh_remote(&self) -> (PathBuf, String) {
        let bare = self.bare("main");
        self.play_ssh(":");
        self.shows(HOST_KEY);
        let url = format!("ssh://git@forge.test{}", bare.display());
        (bare, url)
    }

    /// The user's own key, as `writer serve` takes it at its start.
    fn mount_a_key(&self) {
        let file = self.home.path().join("key");
        let made = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "mine", "-f"])
            .arg(&file)
            .status();
        assert!(made.unwrap().success());
        let key = crate::git::ssh::read_mounted(std::fs::File::open(&file).unwrap());
        crate::git::ssh::mount(&self.s.root, key);
    }

    fn prepare(&self, args: Value) -> Value {
        self.ask("git.ssh.prepare", args).unwrap();
        self.settled()
    }

    fn fingerprints(&self) -> Value {
        let s = self.status();
        let keys = s["ssh"]["scanned"].as_array().unwrap();
        keys.iter().map(|k| k["fingerprint"].clone()).collect()
    }

    /// The public halves the last calls of `ssh` had.
    fn held(&self) -> String {
        let file = self.s.dir.path().join("held");
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let _ = std::fs::remove_file(file);
        text
    }

    fn stored(&self, name: &str) -> Option<String> {
        let store = self.s.host.secrets().unwrap();
        store.feature_get(&format!("features.git.{name}")).unwrap()
    }
}

#[test]
fn a_server_syncs_over_ssh_with_the_key_it_made() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::new(&[("Plan.md", "one\n")]);
    let (bare, url) = r.ssh_remote();
    let s = r.status();
    assert_eq!((&s["sshReady"], &s["ssh"]), (&json!(true), &Value::Null));
    let mut lines = Vec::new();
    lines.push(format!(
        "{:?}",
        crate::git::log_tests::logged(|| {
            r.prepare(json!({"url":url,"key":"made"}));
        })
    ));
    let s = r.status();
    assert_eq!(
        (&s["error"], &s["attention"], &s["step"]),
        (&Value::Null, &Value::Null, &Value::Null),
        "{s}"
    );
    let public = s["ssh"]["key"]["public"].as_str().unwrap().to_string();
    assert!(public.starts_with("ssh-ed25519 ") && public.ends_with(" writer-server"));
    assert_eq!(s["ssh"]["url"], url);
    assert_eq!(
        (&s["ssh"]["hostKeyAccepted"], &s["ssh"]["verified"]),
        (&json!(false), &json!(false))
    );
    assert_eq!(s["ssh"]["scanned"][0]["algorithm"], "ED25519");
    // the same request is the same key
    let again = r.prepare(json!({"url":url,"key":"made"}));
    assert_eq!(again["ssh"]["key"]["public"], public);
    // nothing goes on before the user accepted what the host showed, all of it
    for keys in [json!([]), json!(["SHA256:x"])] {
        let line = r
            .try_setup(json!({"url":url,"auth":"deploy-key","hostKeys":keys}))
            .unwrap_err();
        assert!(line.contains("host key"), "{line}");
    }
    assert_eq!(r.status()["remote"], Value::Null);
    let done = r.setup(json!({"url":url,"auth":"deploy-key","hostKeys":r.fingerprints()}));
    assert_eq!(
        (&done["error"], &done["auth"]),
        (&Value::Null, &json!("deploy-key")),
        "{done}"
    );
    assert_eq!(
        (&done["ssh"]["verified"], &done["ssh"]["hostKeyAccepted"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(body(&r.git_in(&bare, &["show", "main:Plan.md"])), "one\n");
    assert!(r.held().lines().all(|k| k == public));
    assert_eq!(
        r.git_in(&bare, &["for-each-ref", "--format=%(refname)"]),
        "refs/heads/main\n"
    );
    assert_eq!(r.sync()["error"], Value::Null);

    // the private half is in the store, and in nothing that is said or lies about
    let private = r.stored("deploy-key").unwrap();
    let secret = private.lines().nth(1).unwrap();
    lines.push(r.status().to_string());
    let listed = r.s.control("secrets.list", json!({})).unwrap();
    assert!(!listed.to_string().contains("deploy-key"), "{listed}");
    lines.push(listed.to_string());
    for (path, bytes, _) in snapshot(&r.s.data) {
        if path.file_name().is_none_or(|n| n != SECRETS_FILE) {
            lines.push(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    assert!(!lines.iter().any(|l| l.contains(secret)));
    // and nobody sends one, or takes it
    for (command, args) in [
        (
            "secrets.put",
            json!({"name":"features.git.deploy-key","value":"x"}),
        ),
        ("secrets.delete", json!({"name":"features.git.deploy-key"})),
    ] {
        assert!(r.s.control(command, args).is_err(), "{command}");
    }
    // unlinked, nothing of it is left
    let s = r.ask("git.remote.remove", json!({})).unwrap();
    assert_eq!((&s["ssh"], &s["auth"]), (&Value::Null, &Value::Null));
    assert_eq!(r.stored("deploy-key"), None);
}

#[test]
fn a_new_key_takes_over_only_once_it_works() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.only_when_asked();
    let (_, url) = r.ssh_remote();
    r.prepare(json!({"url":url,"key":"made"}));
    let first = r.setup(json!({"url":url,"hostKeys":r.fingerprints()}));
    let first = first["ssh"]["key"]["public"].clone();
    let s = r.prepare(json!({"url":url,"key":"made","newKey":true}));
    let next = s["ssh"]["nextKey"]["public"].clone();
    assert!(next.is_string() && next != first && s["ssh"]["key"]["public"] == first);
    // asked again, it is the one that waits
    let s = r.prepare(json!({"url":url,"key":"made","newKey":true}));
    assert_eq!(s["ssh"]["nextKey"]["public"], next);
    // not on the forge yet: the old one goes on
    r.play_ssh(READ_ONLY);
    let s = r.setup(json!({"auth":"deploy-key"}));
    assert_eq!(
        (&s["errorKind"], &s["ssh"]["verified"]),
        (&json!("read-only"), &json!(true))
    );
    r.play_ssh(":");
    r.held();
    assert_eq!(r.sync()["error"], Value::Null);
    assert!(r.held().lines().all(|k| k == first));
    let old = r.stored("deploy-key");
    let s = r.setup(json!({"auth":"deploy-key"}));
    assert_eq!(
        (&s["error"], &s["ssh"]["nextKey"]),
        (&Value::Null, &Value::Null),
        "{s}"
    );
    assert_eq!(s["ssh"]["key"]["public"], next);
    assert!(r.stored("deploy-key") != old && r.stored("deploy-key-next").is_none());
    r.held();
    assert_eq!(r.sync()["error"], Value::Null);
    assert!(r.held().lines().all(|k| k == next));
}

/// Neither a key that is not on the forge yet nor a server that was started again makes the cadence
/// try it; and a clone that could not begin leaves the key.
#[test]
fn a_key_that_waits_is_kept_and_not_tried() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::new(&[]);
    let (bare, url) = r.ssh_remote();
    let laptop = r.device(&bare, "laptop");
    r.push(&laptop, &[("Plan.md", "theirs\n")]);
    let s = r.prepare(json!({"url":url,"key":"made"}));
    let public = s["ssh"]["key"]["public"].clone();
    r.play_ssh(UNKNOWN);
    let s = r.setup(json!({"url":url,"hostKeys":r.fingerprints()}));
    assert_eq!(
        (&s["errorKind"], &s["error"]),
        (&json!("auth"), &json!("The remote does not know this key"))
    );
    assert_eq!(
        (&s["ssh"]["key"]["public"], &s["cloning"]),
        (&public, &json!(false))
    );
    assert!(r.vault_files().iter().all(|f| f == ".gitignore"));
    let r = r.restarted();
    assert_eq!(r.settled()["ssh"]["key"]["public"], public);
    r.play_ssh(":");
    let s = r.setup(json!({"url":url,"auth":"deploy-key"}));
    assert_eq!(
        (&s["error"], &s["ssh"]["verified"]),
        (&Value::Null, &json!(true)),
        "{s}"
    );
    assert_eq!(r.note("Plan.md"), "theirs\n");
}

#[test]
fn a_vault_with_notes_waits_for_its_key_without_a_sync() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::new(&[("Plan.md", "one\n")]);
    let (_, url) = r.ssh_remote();
    r.prepare(json!({"url":url,"key":"made"}));
    r.play_ssh(UNKNOWN);
    r.setup(json!({"url":url,"hostKeys":r.fingerprints()}));
    assert_eq!(r.commits(), 1, "the versions do not wait");
    let refused = r.ask("git.sync", json!({})).unwrap_err();
    assert_eq!(refused, "Add the deploy key first");
    assert!(!sync::ready(&r.s.root, false));
    // https with a token instead. One that is refused is about the token, not about the key, which
    // stays for another try
    r.play(REFUSED);
    let s = r.setup(json!({"url":URL,"auth":"token"}));
    assert_eq!(
        (&s["auth"], &s["errorKind"], &s["ssh"]),
        (&json!("token"), &json!("auth"), &Value::Null),
        "{s}"
    );
    assert!(r.stored("deploy-key").is_some());
    // and one that works is the end of the key
    r.play("return 0");
    let s = r.setup(json!({"url":URL,"auth":"token"}));
    assert_eq!(
        (&s["auth"], &s["ssh"]),
        (&json!("token"), &Value::Null),
        "{s}"
    );
    assert_eq!(r.stored("deploy-key"), None);
    for bad in [
        json!({"url":URL,"auth":"deploy-key"}),
        json!({"url":url,"auth":"token"}),
        json!({"url":url,"auth":"mounted-key"}),
        json!({"url":url,"auth":"deploy-key"}),
    ] {
        r.try_setup(bad.clone()).expect_err(&bad.to_string());
    }
    assert_eq!(r.status()["remote"], "forge.test/ada/vault");
}

const SILENT: &str =
    "echo 'ssh: connect to host forge.test port 22: Operation timed out' >&2; exit 255";

/// A remote that cannot be reached takes the place of none that works.
#[test]
fn a_setup_that_fails_leaves_the_remote_that_works() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.only_when_asked();
    let (_, url) = r.ssh_remote();
    r.prepare(json!({"url":url,"key":"made"}));
    let first = r.setup(json!({"url":url,"hostKeys":r.fingerprints()}));
    assert_eq!(first["error"], Value::Null, "{first}");
    let works = |s: &Value| {
        assert_eq!(
            (&s["remote"], &s["auth"], &s["ssh"]["verified"]),
            (&first["remote"], &json!("deploy-key"), &json!(true)),
            "{s}"
        );
        assert!(sync::ready(&r.s.root, false), "it syncs by itself");
        r.play("return 99");
        r.play_ssh(":");
        assert_eq!(r.sync()["error"], Value::Null);
    };
    // the same one that does not answer once
    r.play_ssh(SILENT);
    let s = r.setup(json!({"auth":"deploy-key"}));
    assert!(s["error"].is_string(), "{s}");
    works(&s);
    // another one, with a token
    r.play(REFUSED);
    let s = r.setup(json!({"url":URL,"auth":"token"}));
    let line = s["error"].as_str().unwrap();
    assert!(line.contains("The remote is still forge.test"), "{line}");
    assert_eq!(s["errorKind"], "other", "it is not about this key");
    works(&s);
    // another one over SSH: its key waits, and can be tried again
    let other = "git@forge.test:ada/other.git";
    r.prepare(json!({"url":other,"key":"made"}));
    r.play_ssh(UNKNOWN);
    let s = r.setup(json!({"url":other,"hostKeys":r.fingerprints()}));
    assert_eq!(
        (&s["errorKind"], &s["ssh"]["url"]),
        (&json!("auth"), &json!(other)),
        "{s}"
    );
    assert!(s["ssh"]["nextKey"].is_object());
    works(&s);
}

/// What `writer serve` itself runs its programs with, not one a test made for it: a folder of its own
/// user is not searched, also when it is the first and nobody else may write there.
#[test]
fn a_server_runs_only_programs_of_root() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return; // the folder of this test would be root's
    }
    let r = Rig::new(&[("Plan.md", "one\n")]);
    let mine = tempfile::tempdir().unwrap();
    std::fs::set_permissions(mine.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    for name in ["ssh-add", "only-mine"] {
        test_script::write_program(&mine.path().join(name), "#!/bin/sh\nexit 0\n");
    }
    let path = format!("{}:/usr/bin:/bin", mine.path().display());
    let exec = sync::exec_of(&r.s.host).unwrap();
    let exec = exec.with_env(vec![("PATH".into(), path)]);
    assert_eq!(exec.host_program(&r.s.root, "only-mine"), None);
    let found = exec.host_program(&r.s.root, "ssh-add");
    assert!(found.is_none_or(|p| !p.starts_with(mine.path())));
}

/// The way back from a key that waits, whether there is a history yet or not.
#[test]
fn a_key_that_waits_can_be_forgotten() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::new(&[("Plan.md", "one\n")]);
    let (_, url) = r.ssh_remote();
    let forgotten = || {
        r.ask("git.remote.remove", json!({})).unwrap();
        let s = r.settled();
        assert_eq!(
            (&s["ssh"], &s["remote"], &s["error"]),
            (&Value::Null, &Value::Null, &Value::Null),
            "{s}"
        );
        assert_eq!(r.stored("deploy-key"), None);
    };
    r.prepare(json!({"url":url,"key":"made"}));
    assert!(!r.git_dir().exists());
    forgotten();
    r.prepare(json!({"url":url,"key":"made"}));
    r.play_ssh(UNKNOWN);
    r.setup(json!({"url":url,"hostKeys":r.fingerprints()}));
    forgotten();
    assert_eq!(r.setup(json!({}))["attention"], Value::Null);
}

/// The new key took over, and the host went down before the store had it at its place.
#[test]
fn a_rotation_that_was_cut_short_leaves_a_whole_key_in_use() {
    use crate::git::ssh::{Known, Slot};
    if !test_script::openssh() {
        return;
    }
    let r = Rig::new(&[("Plan.md", "one\n")]);
    let (_, url) = r.ssh_remote();
    r.prepare(json!({"url":url,"key":"made"}));
    r.setup(json!({"url":url,"hostKeys":r.fingerprints()}));
    let old = r.stored("deploy-key");
    let s = r.prepare(json!({"url":url,"key":"made","newKey":true}));
    let next = s["ssh"]["nextKey"]["public"].clone();
    Known::update(&r.s.root, |k| k.in_use = Some(Slot::Next)).unwrap();
    let r = r.restarted();
    let s = r.settled();
    assert_eq!(
        (&s["ssh"]["key"]["public"], &s["ssh"]["nextKey"]),
        (&next, &Value::Null)
    );
    r.held();
    assert_eq!(r.sync()["error"], Value::Null);
    assert!(r.held().lines().all(|k| k == next), "one pair");
    // it is put right before the next one is made
    let s = r.prepare(json!({"url":url,"key":"made","newKey":true}));
    assert_eq!(s["ssh"]["key"]["public"], next);
    assert!(s["ssh"]["nextKey"]["public"].is_string() && r.stored("deploy-key") != old);
}

/// A clone over SSH that was cut short before its check, and goes on where there is no network.
#[test]
fn a_clone_over_ssh_that_goes_on_without_a_network_is_tried_again() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::new(&[]);
    let (bare, url) = r.ssh_remote();
    let laptop = r.device(&bare, "laptop");
    r.push(&laptop, &[("Plan.md", "theirs\n")]);
    r.prepare(json!({"url":url,"key":"made"}));
    r.play_ssh(HANG);
    r.held();
    let args = json!({"url":url,"hostKeys":r.fingerprints()});
    r.hangs(args, || r.s.dir.path().join("held").exists());
    r.play_ssh(SILENT);
    let r = r.restarted();
    wait_for("the reason", || r.status()["error"].is_string());
    let s = r.status();
    assert_eq!(s["cloning"], true, "{s}");
    r.play_ssh(":");
    wait_for("the clone", || r.status()["cloning"] == false);
    let s = r.settled();
    assert_eq!(
        (&s["error"], &s["ssh"]["verified"]),
        (&Value::Null, &json!(true)),
        "{s}"
    );
    assert_eq!(r.note("Plan.md"), "theirs\n");
}

#[test]
fn a_host_key_that_changed_stops_the_sync_and_is_said_once() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::new(&[("Plan.md", "one\n")]);
    let (_, url) = r.ssh_remote();
    r.prepare(json!({"url":url,"key":"made"}));
    let old = r.fingerprints();
    r.setup(json!({"url":url,"hostKeys":old}));
    r.play_ssh(CHANGED);
    for _ in 0..2 {
        assert_eq!(r.sync()["errorKind"], "host-key");
    }
    assert_eq!(
        *r.told.lock(),
        [SyncState::Clear, SyncState::HostKeyChanged]
    );
    // shown again, and only the new one is taken
    r.shows(OTHER_KEY);
    let s = r.prepare(json!({"url":url,"key":"made"}));
    assert_eq!(s["ssh"]["hostKeyAccepted"], false);
    let line = r.try_setup(json!({"hostKeys":old})).unwrap_err();
    assert_eq!(line, "The host key changed. Check again.");
    r.play_ssh(":");
    let s = r.setup(json!({"hostKeys":r.fingerprints()}));
    assert_eq!(
        (&s["error"], &s["ssh"]["verified"]),
        (&Value::Null, &json!(true)),
        "{s}"
    );
    assert_eq!(r.told.lock().last(), Some(&SyncState::Clear));
}

#[test]
fn a_prepare_answers_while_the_host_is_silent() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::new(&[("Plan.md", "one\n")]);
    let (_, url) = r.ssh_remote();
    let gate = test_script::Gate::new(r.s.dir.path().join("go"));
    r.play_scan(&format!("{}\nexit 1", gate.wait()));
    let s = r
        .ask("git.ssh.prepare", json!({"url":url,"key":"made"}))
        .unwrap();
    assert_eq!((&s["syncing"], &s["step"]), (&json!(true), &json!("key")));
    wait_for("the scan", || r.status()["step"] == "host-key");
    let busy =
        r.s.control("git.ssh.prepare", json!({"url":url,"key":"made"}));
    assert!(busy.unwrap_err().message.contains(BUSY));
    gate.open();
    let s = r.settled();
    assert_eq!(s["error"], "forge.test did not answer on port 22");
    assert!(s["ssh"]["key"].is_object(), "the key stays");
    for (url, why) in [
        (URL, "git@"),
        ("git@work:a/b", "full address"),
        ("file:///x", "git@"),
    ] {
        let e = r.ask("git.ssh.prepare", json!({"url":url,"key":"made"}));
        assert!(e.unwrap_err().contains(why));
    }
}

#[test]
fn a_mounted_key_is_used_from_memory() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::confined(folder(&[("Plan.md", "one\n")]));
    let (_, url) = r.ssh_remote();
    let args = json!({"url":url,"key":"mounted"});
    let none = r.ask("git.ssh.prepare", args.clone()).unwrap_err();
    assert_eq!(none, "This server has no key file");
    r.mount_a_key();
    assert_eq!(r.status()["keyFile"], true);
    let s = r.prepare(args);
    assert_eq!(s["ssh"]["key"]["source"], "mounted");
    let s = r.setup(json!({"url":url,"auth":"mounted-key","hostKeys":r.fingerprints()}));
    assert_eq!(
        (&s["error"], &s["auth"]),
        (&Value::Null, &json!("mounted-key")),
        "{s}"
    );
    assert!(r.held().lines().all(|k| k.ends_with(" mine")));
    assert_eq!(r.stored("deploy-key"), None);

    // from one kind to the other: the new one waits beside the one in use, and is dropped again
    let made = json!({"url":url,"key":"made"});
    let mounted = json!({"url":url,"key":"mounted"});
    let kinds = |s: &Value| {
        (
            s["ssh"]["key"]["source"].clone(),
            s["ssh"]["nextKey"]["source"].clone(),
        )
    };
    let s = r.prepare(made.clone());
    assert_eq!(kinds(&s), (json!("mounted"), json!("made")));
    let s = r.prepare(mounted.clone());
    assert_eq!(kinds(&s), (json!("mounted"), Value::Null));
    assert_eq!(r.stored("deploy-key"), None);
    // refused, it changes nothing for the one in use
    r.prepare(made);
    r.play_ssh(UNKNOWN);
    let s = r.setup(json!({"url":url,"auth":"deploy-key"}));
    assert_eq!(
        (&s["errorKind"], &s["ssh"]["verified"], kinds(&s)),
        (
            &json!("auth"),
            &json!(true),
            (json!("mounted"), json!("made"))
        ),
        "{s}"
    );
    r.play_ssh(":");
    r.held();
    assert_eq!(r.sync()["error"], Value::Null);
    assert!(r.held().lines().all(|k| k.ends_with(" mine")));
    let s = r.setup(json!({"url":url,"auth":"deploy-key"}));
    assert_eq!(
        (&s["error"], kinds(&s)),
        (&Value::Null, (json!("made"), Value::Null)),
        "{s}"
    );
    let s = r.prepare(mounted);
    assert_eq!(kinds(&s), (json!("made"), json!("mounted")));
    let s = r.setup(json!({"url":url,"auth":"mounted-key"}));
    assert_eq!(
        (&s["error"], kinds(&s)),
        (&Value::Null, (json!("mounted"), Value::Null)),
        "{s}"
    );
    assert_eq!(
        r.stored("deploy-key"),
        None,
        "a key that is not used is not kept"
    );
}

/// An agent that nothing confines can copy the key out of a call, and a key file may be the user's own.
/// The key the server makes is used there.
#[test]
fn a_mounted_key_is_refused_where_nothing_confines_the_agents() {
    if !test_script::openssh() {
        return;
    }
    let r = Rig::confined(folder(&[("Plan.md", "one\n")]));
    let (_, url) = r.ssh_remote();
    r.mount_a_key();
    let mounted = json!({"url":url,"key":"mounted"});
    r.prepare(mounted.clone());
    let setup = json!({"url":url,"auth":"mounted-key","hostKeys":r.fingerprints()});
    assert_eq!(r.setup(setup.clone())["error"], Value::Null);

    // started again without the confinement: the key that worked is not used either
    let r = r.restarted();
    r.play_ssh(":");
    r.held();
    let s = r.sync();
    assert_eq!(
        (&s["error"], &s["errorKind"]),
        (&json!(crate::git::ssh::UNCONFINED), &json!("key-file")),
        "{s}"
    );
    for (command, args) in [("git.ssh.prepare", mounted), ("git.setup", signed(setup))] {
        let line = r.ask(command, args).unwrap_err();
        assert_eq!(line, crate::git::ssh::UNCONFINED, "{command}");
    }
    assert_eq!(r.held(), "", "no child had it");
    r.prepare(json!({"url":url,"key":"made"}));
    let s = r.setup(json!({"url":url,"auth":"deploy-key"}));
    assert_eq!(
        (&s["error"], &s["auth"]),
        (&Value::Null, &json!("deploy-key")),
        "{s}"
    );
}

const REFUSED: &str =
    "echo \"fatal: Authentication failed for 'https://forge.test/ada/vault.git/'\" >&2; return 128";
const NOT_ASKED: &str = "echo 'fatal: could not read Username for https://forge.test: terminal prompts disabled' >&2; return 128";
const AWAY: &str = "echo 'fatal: unable to access https://forge.test/: Could not resolve host: forge.test' >&2; return 128";

/// Each way a remote does not work ends by itself, in one line that names no place.
#[test]
fn a_remote_that_does_not_answer_or_refuses_is_one_line_and_no_wait() {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.play(NOT_ASKED);
    let s = r.setup(json!({"url":URL}));
    assert_eq!(s["error"], "This remote needs a token");
    assert_eq!(s["remote"], "forge.test/ada/vault");
    assert_eq!(*r.told.lock(), [SyncState::NeedsLogin]);
    r.play(AWAY);
    assert_eq!(r.sync()["error"], "Offline");
    r.put_token();
    r.play(REFUSED);
    r.setup(json!({"tokenForUrl":true}));
    r.settled();
    let began = Instant::now();
    let lines = crate::git::log_tests::logged(|| {
        r.run_now();
    });
    assert_eq!(r.status()["error"], "Authentication failed");
    assert_eq!(r.told.lock().len(), 1, "said once: {:?}", r.told.lock());
    let stopped: Vec<_> = lines
        .iter()
        .filter(|l| l.to_string().contains("sync stopped"))
        .collect();
    assert_eq!(stopped.len(), 1, "{lines:?}");
    assert!(!format!("{lines:?}").contains(TOKEN));
    assert!(began.elapsed() < Duration::from_secs(60));
    // versions go on meanwhile, and all is said to be over when it is
    r.turn_saved(1, &[("Plan.md", "two\n")]);
    r.play("return 0");
    assert_eq!(r.sync()["error"], Value::Null);
    assert_eq!(*r.told.lock(), [SyncState::NeedsLogin, SyncState::Clear]);
}

/// A refused login is of the remote that refused it: with another one, or none, it is over.
#[test]
fn a_refused_login_ends_with_its_remote() {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.play(NOT_ASKED);
    r.setup(json!({"url":URL}));
    r.play(AWAY);
    // the same remote, out of reach: still true
    r.setup(json!({}));
    r.run_now();
    assert_eq!(*r.told.lock(), [SyncState::NeedsLogin]);
    r.setup(json!({"url":"https://other.test/ada/vault.git"}));
    // out of reach, or on a busy machine too late: not a refused login
    assert!(r.status()["error"].is_string());
    assert_eq!(*r.told.lock(), [SyncState::NeedsLogin, SyncState::Clear]);
    r.play(NOT_ASKED);
    for _ in 0..5 {
        r.run_now();
        if r.told.lock().len() > 2 {
            break;
        }
    }
    assert_eq!(r.told.lock().last(), Some(&SyncState::NeedsLogin));
    r.settled();
    let s = r.ask("git.remote.remove", json!({})).unwrap();
    assert_eq!((&s["remote"], &s["error"]), (&Value::Null, &Value::Null));
    assert_eq!(r.told.lock().last(), Some(&SyncState::Clear));
}

/// While a sync has the vault, also with the repository let go for a large file, its remote stays.
#[test]
fn a_remote_is_not_unlinked_under_a_sync() {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.play("return 0");
    r.setup(json!({"url":URL}));
    let v = crate::features::git::runtime::vaults(&r.s.host).unwrap();
    while !v.begin_sync(SERVE_LABEL) {
        r.settled();
    }
    let refused = r.s.control("git.remote.remove", json!({})).unwrap_err();
    assert!(refused.message.contains(BUSY));
    assert_eq!(r.status()["remote"], "forge.test/ada/vault");
    v.end_sync(SERVE_LABEL, |_| {});
    let s = r.ask("git.remote.remove", json!({})).unwrap();
    assert_eq!((&s["remote"], &s["syncing"]), (&Value::Null, &json!(false)));
}

/// No first version, no sync: the remote is not asked, and the status says why.
#[test]
fn a_setup_whose_first_version_fails_does_not_sync() {
    // a folder at the name of the rules: Writer's block cannot be written
    let r = Rig::new(&[("Plan.md", "one\n"), (".gitignore/x.md", "x\n")]);
    let calls = r.play("return 0");
    let s = r.setup(json!({"url":URL}));
    assert!(s["error"].is_string(), "{s}");
    assert_eq!(s["lastSync"], Value::Null);
    let calls = std::fs::read_to_string(calls).unwrap_or_default();
    assert!(
        !calls.contains(" fetch ") && !calls.contains(" push "),
        "{calls}"
    );
}

/// The status answers with the feature failed (what else would say so?), and nothing else does.
#[test]
fn a_failed_feature_still_says_its_status() {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.setup(json!({}));
    crate::features::fail_ipc_command_host(&r.s.host, "git");
    assert_eq!(r.status()["kind"], "private");
    for command in ["git.setup", "git.sync", "git.remote.remove"] {
        let e = r.s.control(command, json!({})).unwrap_err();
        assert_eq!(
            e.code,
            crate::ipc::protocol::ErrorCode::FeatureOff,
            "{command}"
        );
    }
}

#[test]
fn a_url_a_server_does_not_take_is_refused_before_anything_is_made() {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    for url in [
        "file:///srv/vault.git",
        "/srv/vault.git",
        "ssh://git@forge.test/ada/vault.git",
        "git@forge.test:ada/vault.git",
        "http://forge.test/ada/vault.git",
        "ext::sh -c touch",
        "https://ada:hunter2@forge.test/vault.git",
        "--upload-pack=x",
    ] {
        let line = r.try_setup(json!({"url":url})).unwrap_err();
        assert!(
            !line.contains("forge.test") && !line.contains("hunter2"),
            "{line}"
        );
        assert_eq!(r.status()["kind"], "not-set-up", "{url}");
    }
    let odd = r.s.control("git.setup", json!({"token":"x"}));
    assert!(odd.is_err(), "no other field, a token least of all");
}

/// The token is read when git asks, answered to git's own helper, and is in the store and nowhere else.
#[test]
fn the_token_is_in_the_store_and_reaches_only_gits_helper() {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.put_token();
    let calls = r.play_noting("env", &r.asks("forge.test", "return 0"));
    let lines = crate::git::log_tests::logged(|| {
        r.setup(json!({"url":URL,"tokenForUrl":true}));
        r.run_now();
    });
    let got = r.answer();
    assert!(got.contains(&format!("password={TOKEN}")), "{got}");
    // for that host only
    r.play(&r.asks("evil.test", "return 0"));
    r.run_now();
    let got = r.answer();
    assert!(got.contains("asked evil.test"), "{got}");
    assert!(!got.contains("password"), "{got}");
    assert!(!format!("{lines:?}").contains(TOKEN), "the log");
    assert!(!r.status().to_string().contains(TOKEN));
    let calls = std::fs::read_to_string(calls).unwrap();
    assert!(
        calls.contains("ARGV") && calls.contains("GIT_DIR="),
        "{calls}"
    );
    assert!(!calls.contains(TOKEN), "argv and environment");
    let holds: Vec<_> = snapshot(r.s.dir.path())
        .into_iter()
        .filter(|(_, bytes, _)| {
            let token = TOKEN.as_bytes();
            bytes.windows(token.len()).any(|w| w == token)
        })
        .map(|(p, ..)| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(holds, [SECRETS_FILE]);
}

/// The token that opens the remote there is stays until the one that replaces it opened its own.
#[test]
fn a_new_token_takes_over_only_once_it_works() {
    const NEW: &str = "token-of-the-next-repository";
    let r = Rig::new(&[("Plan.md", "one\n")]);
    let kept = || (r.stored("token"), r.stored("token-next"));
    let (old, new) = (Some(TOKEN.to_string()), Some(NEW.to_string()));
    // the first one has nothing to wait for
    r.put("token-next", TOKEN);
    r.play(&r.asks("forge.test", "return 0"));
    let s = r.setup(json!({"url":URL,"tokenForUrl":true}));
    assert_eq!(s["error"], Value::Null, "{s}");
    assert_eq!(kept(), (old.clone(), None));
    assert!(r.answer().contains(TOKEN));
    // (what a sync with a real remote leaves)
    r.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);

    // another repository refuses the new one
    let other = json!({"url":"https://other.test/ada/diary.git","tokenForUrl":true});
    r.put("token-next", NEW);
    r.play(&r.asks("other.test", REFUSED));
    let s = r.setup(other.clone());
    let line = s["error"].as_str().unwrap();
    assert!(line.contains("The remote is still forge.test"), "{line}");
    assert_eq!(s["remote"], "forge.test/ada/vault");
    let got = r.answer();
    assert!(got.contains(NEW) && !got.contains(TOKEN), "{got}");
    assert_eq!(kept(), (old.clone(), None), "a refused login is not kept");
    // the one there is works as before, with its own
    r.play(&r.asks("forge.test", "return 0"));
    assert_eq!(r.sync()["error"], Value::Null);
    let got = r.answer();
    assert!(got.contains(TOKEN) && !got.contains(NEW), "{got}");
    // the button again, with nothing entered: the token in use is not for that host
    let line = r.try_setup(other.clone()).unwrap_err();
    assert_eq!(line, "Enter a token for other.test");
    assert_eq!(r.status()["remote"], "forge.test/ada/vault");
    // another repository of its own host is asked with it, and never with the refused one
    r.play(&r.asks("forge.test", REFUSED));
    r.setup(json!({"url":"https://forge.test/ada/diary.git","tokenForUrl":true}));
    let got = r.answer();
    assert!(got.contains(TOKEN) && !got.contains(NEW), "{got}");
    assert_eq!(r.status()["remote"], "forge.test/ada/vault");
    // the same when it is the same repository that refuses it
    r.put("token-next", NEW);
    r.play(REFUSED);
    let s = r.setup(json!({"url":URL,"tokenForUrl":true}));
    assert_eq!(s["error"], "Authentication failed");
    assert_eq!(kept(), (old.clone(), None));
    // what is no refusal says nothing of it: it waits for another try
    r.put("token-next", NEW);
    r.play(AWAY);
    r.setup(other.clone());
    assert_eq!(kept(), (old, new.clone()));

    r.play(&r.asks("other.test", "return 0"));
    let s = r.setup(other);
    assert_eq!(
        (&s["error"], &s["remote"]),
        (&Value::Null, &json!("other.test/ada/diary")),
        "{s}"
    );
    assert_eq!(kept(), (new.clone(), None));
    r.answer();
    r.sync();
    assert!(r.answer().contains(NEW), "for its own host from here on");
    // one that was never used goes with the remote
    r.put("token-next", "x");
    r.ask("git.remote.remove", json!({})).unwrap();
    assert_eq!(kept(), (new, None));
}

/// A server whose remote works with [`TOKEN`], and nothing that syncs by itself.
fn with_a_working_token() -> Rig {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.only_when_asked();
    r.put("token-next", TOKEN);
    r.play(&r.asks("forge.test", "return 0"));
    let s = r.setup(json!({"url":URL,"tokenForUrl":true}));
    assert_eq!(s["error"], Value::Null, "{s}");
    r.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    r
}

/// Only a refused login says that a token is no good. A 403 knows the login and refuses this request (an
/// organization that wants it approved first, no right on the repository, a limit), and a helper that
/// gave none was not refused: the token waits for another try, and the one in use is never touched.
#[test]
fn a_new_token_is_dropped_only_when_its_login_was_refused() {
    const NEW: &str = "token-that-waits-for-approval";
    let r = with_a_working_token();
    let refused = |said: &str| {
        let lines = said.replace('|', "\\n");
        format!("printf \"{lines}\\n\" >&2; return 128")
    };
    let forbidden = "fatal: unable to access 'https://forge.test/ada/vault.git/': The requested URL returned error: 403";
    let cases = [
        (forbidden.to_string(), true),
        (format!("remote: The organization has enabled SAML SSO.|{forbidden}"), true),
        // (the remote's own words are no answer of git's)
        (format!("remote: Authentication failed for this project.|{forbidden}"), true),
        ("fatal: could not read Username for 'https://forge.test': terminal prompts disabled".into(), true),
        ("remote: Write access to repository not granted.|fatal: unable to access 'https://forge.test/ada/vault.git/': The requested URL returned error: 403".into(), true),
        ("remote: Invalid username or token.|fatal: Authentication failed for 'https://forge.test/ada/vault.git/'".into(), false),
        ("error: RPC failed; HTTP 401 curl 22 The requested URL returned error: 401".into(), false),
    ];
    for (said, waits) in cases {
        r.put("token-next", NEW);
        r.play(&r.asks("forge.test", &refused(&said)));
        let s = r.setup(json!({"url":URL,"tokenForUrl":true}));
        assert!(s["error"].is_string(), "{said}: {s}");
        let got = r.answer();
        assert!(got.contains(NEW) && !got.contains(TOKEN), "{said}: {got}");
        assert_eq!(r.stored("token").as_deref(), Some(TOKEN), "{said}");
        let kept = waits.then_some(NEW);
        assert_eq!(r.stored("token-next").as_deref(), kept, "{said}");
    }
}

/// A token that is entered while another one is checked is neither dropped with it nor taken in its
/// place: what the remote said was said of the one it was asked with.
#[test]
fn a_token_entered_during_the_check_of_another_waits_for_its_own() {
    const FIRST: &str = "token-that-is-checked";
    const SECOND: &str = "token-typed-meanwhile";
    for (end, in_use) in [(REFUSED, TOKEN), ("return 0", FIRST)] {
        let r = with_a_working_token();
        let asked = r.s.dir.path().join("asked");
        let gate = test_script::Gate::new(r.s.dir.path().join("go"));
        let held = format!(": > '{}'; {}; {end}", asked.display(), gate.wait());
        r.put("token-next", FIRST);
        r.play(&r.asks("forge.test", &held));
        r.hangs(json!({"url":URL,"tokenForUrl":true}), || asked.exists());
        r.put("token-next", SECOND);
        gate.open();
        r.settled();
        let got = r.answer();
        assert!(got.contains(FIRST) && !got.contains(SECOND), "{got}");
        assert_eq!(r.stored("token").as_deref(), Some(in_use), "{end}");
        assert_eq!(r.stored("token-next").as_deref(), Some(SECOND), "{end}");
    }
}

#[test]
fn a_token_is_taken_for_a_feature_that_was_switched_on_after_the_start() {
    let r = Rig::new(&[]);
    r.s.switch("git", false);
    let host = Arc::new(crate::control::commands::ControlHost::over(
        Arc::new(r.s.host.clone()),
        r.s.data.clone(),
        r.s.root.clone(),
    ));
    let put = || {
        let args = json!({"name":"features.git.token","value":TOKEN});
        let call = crate::control::server::dispatch_endpoint(
            crate::control::commands::find("secrets.put").unwrap(),
            &host,
            "desk-1",
            crate::ipc::protocol::to_wire(&args).unwrap(),
            PATIENCE,
        );
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(call)
            .map(|_| ())
    };
    assert!(put().is_err());
    r.s.host
        .write_global_setting("features.git.enabled", ConfigValue::Bool(true))
        .unwrap();
    put().unwrap();
}

// ---- the clone --------------------------------------------------------------------------------------------

#[test]
fn a_remote_is_cloned_into_an_empty_vault_from_its_own_branch() {
    let r = Rig::new(&[]);
    let bare = r.bare("trunk");
    let device = r.device(&bare, "laptop");
    r.git_in(&device, &["checkout", "-q", "-B", "trunk"]);
    r.push(
        &device,
        &[
            ("Plan.md", "one\n"),
            ("Notes/Deep/A.md", "a\n"),
            (".gitignore", "*.tmp\n"),
        ],
    );
    let url = format!("file://{}", bare.display());
    let first = r.try_setup(json!({"url":url})).unwrap();
    assert_eq!(first["kind"], "private");
    let s = r.settled();
    assert_eq!(
        (&s["cloning"], &s["error"]),
        (&json!(false), &Value::Null),
        "{s}"
    );
    assert_eq!(s["branch"], "trunk");
    assert_eq!(
        r.vault_files(),
        [".gitignore", "Notes/Deep/A.md", "Plan.md"]
    );
    let rules = std::fs::read_to_string(r.s.root.join(".gitignore")).unwrap();
    assert!(
        rules.starts_with("*.tmp\n") && rules.contains("# writer:begin"),
        "{rules}"
    );
    assert_eq!(s["conflicts"], 0);
    wait_for("the index has it", || {
        r.s.ok("search", json!({"query":"Deep"})).contains("A.md")
            || r.s.ok("files", json!({})).contains("Notes/Deep/A.md")
    });
    r.turn_saved(1, &[("Plan.md", "two\n")]);
    assert_eq!(r.sync()["ahead"], 0);
    assert_eq!(body(&r.git_in(&bare, &["show", "trunk:Plan.md"])), "two\n");
}

#[test]
fn an_empty_remote_gets_the_first_version() {
    let r = Rig::new(&[]);
    // a server that was set up without a remote first
    r.setup(json!({}));
    let bare = r.bare("main");
    let s = r.setup(json!({"url":format!("file://{}", bare.display())}));
    assert_eq!(
        (&s["error"], &s["cloning"]),
        (&Value::Null, &json!(false)),
        "{s}"
    );
    r.turn_saved(1, &[("Plan.md", "one\n")]);
    assert_eq!(r.sync()["ahead"], 0);
    assert_eq!(body(&r.git_in(&bare, &["show", "main:Plan.md"])), "one\n");
}

#[test]
fn a_clone_that_fails_leaves_the_vault_empty_and_can_be_tried_again() {
    let r = Rig::new(&[]);
    let bare = r.bare("main");
    let device = r.device(&bare, "laptop");
    r.push(
        &device,
        &[
            ("Plan.md", "one\n"),
            ("Notes/A.md", "a\n"),
            ("Zz/B.md", "b\n"),
        ],
    );
    let url = format!("file://{}", bare.display());
    let vault = r.s.root.clone();
    let shut = vault.join("Zz");
    let answer = "printf 'ref: refs/heads/main\\tHEAD\\n'; return 0";
    // the check before it: the remote takes a push
    let takes = "[ \"$1\" = push ] && return 0;";
    // refused at the first question; at the fetch; and by a folder of the vault that takes no file,
    // when the ones before it were written
    let late = format!(
        "{takes} [ \"$1\" = ls-remote ] && {{ mkdir -m 500 '{}'; {answer}; }}; [ \"$1\" = fetch ] && return 99; {REFUSED}",
        shut.display()
    );
    let mut written = false;
    let early = [
        AWAY.to_string(),
        format!("{takes} [ \"$1\" = ls-remote ] && {{ {answer}; }}; {REFUSED}"),
    ];
    // (the last again when a busy machine was too late for a call of it)
    for script in early.into_iter().chain(std::iter::repeat_n(late, 4)) {
        if written {
            break;
        }
        let last = script.contains("mkdir");
        r.play(&script);
        r.try_setup(json!({"url":url})).unwrap();
        // the files are there for some milliseconds only
        let over = std::sync::atomic::AtomicBool::new(false);
        let s = std::thread::scope(|scope| {
            let seen = scope.spawn(|| {
                let mut seen = false;
                while !over.load(std::sync::atomic::Ordering::SeqCst) {
                    seen |= vault.join("Notes/A.md").exists();
                    std::thread::sleep(Duration::from_micros(100));
                }
                seen
            });
            let s = r.settled();
            over.store(true, std::sync::atomic::Ordering::SeqCst);
            written |= seen.join().unwrap();
            s
        });
        assert!(s["error"].is_string() && s["cloning"] == false, "{s}");
        assert_eq!(r.vault_files(), Vec::<String>::new());
        assert!(!r.git_dir().exists());
        assert_eq!(s["remote"], Value::Null);
        assert_eq!(s["attention"], NOT_SET_UP);
        if last && shut.is_dir() {
            std::fs::remove_dir(&shut).unwrap();
        }
        r.turn(1, &[]);
    }
    assert!(written, "the last one failed after a file was written");
    fake_git::set(r.s.data.clone(), None);
    let s = r.setup(json!({"url":url}));
    assert_eq!(s["error"], Value::Null, "{s}");
    assert_eq!(
        r.vault_files(),
        [".gitignore", "Notes/A.md", "Plan.md", "Zz/B.md"]
    );
}

/// What fails once the vault has the remote's files takes none of them back.
#[test]
fn a_clone_that_fails_at_its_end_keeps_what_it_brought() {
    let r = Rig::new(&[]);
    let bare = r.bare("main");
    let device = r.device(&bare, "laptop");
    // Writer's block cannot be written where the remote has a folder
    r.push(&device, &[("Plan.md", "one\n"), (".gitignore/x.md", "x\n")]);
    let s = r.setup(json!({"url":format!("file://{}", bare.display())}));
    assert!(s["error"].is_string(), "{s}");
    assert_eq!(s["cloning"], false);
    // each pass of the cadence tries the block again, and leaves nothing of the try
    wait_for("both, and nothing else", || {
        r.vault_files() == [".gitignore/x.md", "Plan.md"]
    });
    assert_eq!(r.commits(), 1);
    // with the folder gone it is a vault like any other
    std::fs::remove_dir_all(r.s.root.join(".gitignore")).unwrap();
    r.turn_saved(1, &[("Plan.md", "two\n")]);
    assert_eq!(r.sync()["error"], Value::Null);
}

const NOT_SET_UP: &str = "Version history is not set up: set it up again";

/// A clone that failed left nothing, and the server says so after a restart too.
#[test]
fn a_failed_clone_is_not_forgotten_at_a_restart() {
    let r = Rig::new(&[]);
    r.play(AWAY);
    assert!(r.setup(json!({"url":URL}))["error"].is_string());
    let r = r.restarted();
    r.turn(1, &[("Plan.md", "two\n")]);
    let s = r.status();
    assert_eq!(
        (&s["kind"], &s["attention"]),
        (&json!("private"), &json!(NOT_SET_UP)),
        "{s}"
    );
}

/// A clone that goes on after a restart and meets no network stays one, and is tried again.
#[test]
fn a_clone_that_goes_on_without_a_network_is_tried_again() {
    let r = Rig::new(&[]);
    let bare = r.bare("main");
    let device = r.device(&bare, "laptop");
    r.push(&device, &[("Plan.md", "one\n")]);
    r.hung_clone(&format!("file://{}", bare.display()));
    r.play(AWAY);
    let r = r.restarted();
    // (each try is some ten starts of `git`)
    let end = Instant::now() + PATIENCE;
    while !r.status()["error"].is_string() {
        assert!(Instant::now() < end, "it does not say why: {}", r.status());
        std::thread::sleep(Duration::from_millis(100));
    }
    let s = r.status();
    assert_eq!(s["cloning"], true, "{s}");
    assert!(r.git_dir().exists());
    fake_git::set(r.s.data.clone(), None);
    // tries that were already under way, the wait, and a whole clone
    let end = Instant::now() + PATIENCE;
    while r.status()["cloning"] == true {
        assert!(
            Instant::now() < end,
            "the clone did not go on: {}",
            r.status()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    r.settled();
    assert_eq!(r.vault_files(), [".gitignore", "Plan.md"]);
}

/// The host stops while a clone waits for the network: the next start goes on with it.
#[test]
fn a_clone_that_a_stop_cut_short_goes_on() {
    let r = Rig::new(&[]);
    let bare = r.bare("main");
    let device = r.device(&bare, "laptop");
    r.push(&device, &[("Plan.md", "one\n")]);
    let url = format!("file://{}", bare.display());
    assert_eq!(r.hung_clone(&url)["cloning"], true);
    // meanwhile nothing else starts
    let busy = r.s.control("git.setup", signed(json!({"url":url})));
    assert!(busy.unwrap_err().message.contains(BUSY));
    fake_git::set(r.s.data.clone(), None);
    let r = r.restarted();
    wait_for("the clone went on", || r.status()["cloning"] == false);
    assert_eq!(r.settled()["error"], Value::Null);
    assert_eq!(r.vault_files(), [".gitignore", "Plan.md"]);
}

/// What the agent puts at a name git reads holds up neither a version nor a command.
#[test]
fn a_pipe_in_the_vault_holds_up_no_command() {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.setup(json!({}));
    for rel in [".gitignore", ".gitattributes", "sub/.gitignore"] {
        let _ = std::fs::remove_file(r.s.root.join(rel));
        crate::git::served::tests::fifo(&r.s.root.join(rel));
    }
    r.turn_saved(1, &[("Plan.md", "two\n"), ("sub/New.md", "new\n")]);
    assert_eq!(body(&r.git(&["show", "HEAD:sub/New.md"])), "new\n");
    let s = r.status();
    assert_eq!((&s["error"], &s["attention"]), (&Value::Null, &Value::Null));
    r.s.control("vault.info", json!({})).unwrap();
    r.setup(json!({}));
}

#[test]
fn a_pipe_in_a_clone_holds_up_no_command() {
    for rel in [".git/HEAD", ".git/refs/heads/main"] {
        let r = Rig::new(&[(".git/HEAD", "ref: refs/heads/main\n"), ("Plan.md", "p\n")]);
        std::fs::create_dir_all(r.s.root.join(".git/refs/heads")).unwrap();
        std::fs::create_dir_all(r.s.root.join(".git/objects")).unwrap();
        let _ = std::fs::remove_file(r.s.root.join(rel));
        crate::git::served::tests::fifo(&r.s.root.join(rel));
        // before it is set up, and after
        for _ in 0..2 {
            for command in ["git.status", "vault.info", "git.sync"] {
                let started = Instant::now();
                let _ = r.s.control(command, json!({}));
                assert!(
                    started.elapsed() < Duration::from_secs(1),
                    "{command} {rel}"
                );
            }
            assert_eq!(r.try_setup(json!({})).unwrap()["kind"], "clone");
        }
    }
}

/// A vault folder that comes up empty is a volume that is not there, not a user who deleted all.
#[test]
fn a_vault_that_comes_up_empty_is_never_versioned_as_one() {
    let r = Rig::new(&[("Plan.md", "one\n"), ("Notes/A.md", "a\n")]);
    r.setup(json!({}));
    let dir = r.s.dir.clone();
    let vault = r.s.root.clone();
    drop(r);
    std::fs::rename(&vault, dir.path().join("away")).unwrap();
    // a new volume is not quite empty
    std::fs::create_dir_all(vault.join("lost+found")).unwrap();
    let r = Rig::over(dir.clone());
    // asked before the first pass of the cadence
    assert!(r.s.call("git_commit", json!({})).is_err());
    let said = || r.status()["attention"].as_str().unwrap_or("").to_string();
    wait_for("it is seen", || said().contains("empty"));
    let before = r.commits();
    r.turn(1, &[("Chats/One.md", "chat\n")]);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(r.commits(), before);
    assert!(r.s.call("git_commit", json!({})).is_err());
    // the user says it is right: the notes come back, beside what was written since
    r.setup(json!({}));
    assert_eq!(said(), "");
    assert_eq!(
        r.vault_files(),
        [".gitignore", "Chats/One.md", "Notes/A.md", "Plan.md"]
    );
    r.turn_saved(2, &[("Plan.md", "two\n")]);
    assert_eq!(body(&r.git(&["show", "HEAD:Notes/A.md"])), "a\n");
}

#[test]
fn versions_wait_for_a_name_and_say_so() {
    let r = Rig::new(&[("Plan.md", "one\n")]);
    r.ask("git.setup", json!({})).unwrap();
    let s = r.settled();
    assert_eq!(
        (&s["kind"], &s["identityError"]),
        (&json!("private"), &json!(true))
    );
    r.turn(1, &[("Plan.md", "two\n")]);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(r.git(&["for-each-ref"]).is_empty());
    let s = r.setup(json!({}));
    assert_eq!(
        (&s["identityError"], &s["error"]),
        (&json!(false), &Value::Null)
    );
    assert_eq!(r.commits(), 1);
}
