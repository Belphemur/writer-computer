//! The vouch: the helper process answers nothing on its own, and the spawner answers only its own
//! git child. Fakes for the secrets and (in most tests) the process table; two tests run real
//! processes (a `sh` stand-in for git that runs this test binary as the helper).

use super::*;
use crate::features::scope::Spawner;
use crate::git::github::FORGE as GH;
use crate::git::transport::{Exec, Helper, Source};
use crate::ipc::peer::testkit::Table;
use std::io::BufReader;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

const TOKEN: &str = "ghp_VOUCHED_token_1a2b3c4d5e";
const GITHUB: &str = "protocol=https\nhost=github.com\nusername=me\n\n";
/// A fake git, and a process in nobody's tree.
const GIT: u32 = 900_001;
const OUTSIDER: u32 = 900_002;

/// Counts how often a secret is read and answers whatever it is told to.
#[derive(Default)]
struct Fake {
    token: Mutex<Option<String>>,
    reads: AtomicUsize,
}

impl Fake {
    fn with(token: &str) -> Arc<Fake> {
        let f = Fake::default();
        *f.token.lock().unwrap() = Some(token.to_string());
        Arc::new(f)
    }
    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl Secrets for Fake {
    fn token(&self) -> Option<String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.token.lock().unwrap().clone()
    }
    fn cli(&self, _: &Forge, _: &str) -> Option<String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.token.lock().unwrap().clone()
    }
}

fn helper(exe: &Path) -> Helper {
    Helper {
        exe: exe.to_path_buf(),
        source: Source::Token,
        service: "svc".into(),
        host: Some("github.com".into()),
    }
}

/// A process table where this test process is a child of [`GIT`] running `exe` (unless `parent`
/// says it sits elsewhere).
fn table(parent: u32, exe: &Path) -> Table {
    let me = std::process::id();
    let mut t = Table::default();
    for (pid, up) in [(GIT, 1), (OUTSIDER, 1), (me, parent)] {
        t.parents.insert(pid, up);
        t.starts.insert(pid, u64::from(pid) + 10);
    }
    t.exes.insert(me, exe.to_path_buf());
    t
}

struct Rig {
    vouch: Vouch,
    secrets: Arc<Fake>,
    _dir: tempfile::TempDir,
}

fn rig(parent: u32, peer_exe_is_helper: bool) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let helper_exe = dir.path().join("Writer");
    let other = dir.path().join("other");
    std::fs::write(&helper_exe, "x").unwrap();
    std::fs::write(&other, "x").unwrap();
    let t = table(
        parent,
        if peer_exe_is_helper {
            &helper_exe
        } else {
            &other
        },
    );
    let secrets = Fake::with(TOKEN);
    let vouch = Vouch::start(
        &Spawner::detached(),
        &helper(&helper_exe),
        Ports {
            secrets: secrets.clone(),
            procs: Arc::new(t),
        },
    )
    .unwrap();
    vouch.on_spawn()(GIT);
    Rig {
        vouch,
        secrets,
        _dir: dir,
    }
}

fn ask_with(r: &Rig, nonce: &str, op: &str, request: &str) -> Option<String> {
    ask(&r.vouch.socket, nonce, op, request)
}

#[test]
fn a_descendant_of_the_git_child_with_the_nonce_is_answered_from_the_lookup_at_that_moment() {
    let r = rig(GIT, true);
    let nonce = r.vouch.nonce.clone();
    assert_eq!(
        ask_with(&r, &nonce, "get", GITHUB).as_deref(),
        Some(format!("username=me\npassword={TOKEN}\n\n").as_str())
    );
    assert_eq!(r.secrets.reads(), 1);
    // the token is read at use, never kept: a changed secret is what the next ask gets
    *r.secrets.token.lock().unwrap() = Some("rotated".into());
    assert_eq!(
        ask_with(&r, &nonce, "get", GITHUB).as_deref(),
        Some("username=me\npassword=rotated\n\n"),
        "the nonce serves a whole git run (LFS asks again)"
    );
    assert_eq!(r.secrets.reads(), 2);
    *r.secrets.token.lock().unwrap() = None;
    assert_eq!(ask_with(&r, &nonce, "get", GITHUB), None);
}

#[test]
fn a_wrong_or_missing_nonce_is_no_answer_and_reads_nothing() {
    let r = rig(GIT, true);
    for nonce in [
        "",
        "nope",
        &format!("{}x", r.vouch.nonce),
        &r.vouch.nonce[1..],
    ] {
        assert_eq!(ask_with(&r, nonce, "get", GITHUB), None, "{nonce:?}");
    }
    assert_eq!(r.secrets.reads(), 0);
}

#[test]
fn a_peer_that_is_not_a_descendant_of_the_git_child_is_no_answer_and_reads_nothing() {
    let r = rig(OUTSIDER, true);
    assert_eq!(ask_with(&r, &r.vouch.nonce.clone(), "get", GITHUB), None);
    assert_eq!(r.secrets.reads(), 0);
}

#[test]
fn a_descendant_that_is_not_writers_binary_is_no_answer() {
    let r = rig(GIT, false);
    assert_eq!(ask_with(&r, &r.vouch.nonce.clone(), "get", GITHUB), None);
    assert_eq!(r.secrets.reads(), 0);
}

#[test]
fn a_git_pid_that_was_reused_is_no_answer() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("Writer");
    std::fs::write(&exe, "x").unwrap();
    let secrets = Fake::with(TOKEN);
    let procs = Arc::new(std::sync::Mutex::new(table(GIT, &exe)));
    // a table the test can change under the vouch: the git pid starts "again"
    struct Shared(Arc<std::sync::Mutex<Table>>);
    impl Processes for Shared {
        fn start_time(&self, pid: u32) -> Option<u64> {
            self.0.lock().unwrap().start_time(pid)
        }
        fn parent(&self, pid: u32) -> Option<u32> {
            self.0.lock().unwrap().parent(pid)
        }
        fn exe(&self, pid: u32) -> Option<PathBuf> {
            self.0.lock().unwrap().exe(pid)
        }
    }
    let vouch = Vouch::start(
        &Spawner::detached(),
        &helper(&exe),
        Ports {
            secrets: secrets.clone(),
            procs: Arc::new(Shared(procs.clone())),
        },
    )
    .unwrap();
    vouch.on_spawn()(GIT);
    let nonce = vouch.nonce.clone();
    assert!(ask(&vouch.socket, &nonce, "get", GITHUB).is_some());
    procs.lock().unwrap().starts.insert(GIT, 1);
    assert_eq!(ask(&vouch.socket, &nonce, "get", GITHUB), None);
}

#[test]
fn the_rules_of_an_answer_still_hold() {
    let r = rig(GIT, true);
    let nonce = r.vouch.nonce.clone();
    for (op, request) in [
        ("store", GITHUB),
        ("erase", GITHUB),
        ("get", "protocol=http\nhost=github.com\n\n"),
        ("get", "protocol=https\nhost=evil.example\n\n"),
        ("get", "protocol=ssh\nhost=github.com\n\n"),
    ] {
        assert_eq!(ask_with(&r, &nonce, op, request), None, "{op} {request:?}");
    }
    assert_eq!(r.secrets.reads(), 0, "refused before any secret is read");
    // a forge source answers the hosts its entry accepts, through the CLI lookup
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("Writer");
    std::fs::write(&exe, "x").unwrap();
    let mut h = helper(&exe);
    h.source = Source::Cli(&GH);
    let secrets = Fake::with(TOKEN);
    let vouch = Vouch::start(
        &Spawner::detached(),
        &h,
        Ports {
            secrets: secrets.clone(),
            procs: Arc::new(table(GIT, &exe)),
        },
    )
    .unwrap();
    vouch.on_spawn()(GIT);
    assert!(ask(&vouch.socket, &vouch.nonce.clone(), "get", GITHUB).is_some());
    assert_eq!(
        ask(
            &vouch.socket,
            &vouch.nonce.clone(),
            "get",
            "protocol=https\nhost=gitlab.com\n\n"
        ),
        None
    );
}

#[test]
fn a_closed_vouch_answers_nothing_and_its_folder_is_gone() {
    let r = rig(GIT, true);
    let (socket, nonce, dir) = (
        r.vouch.socket.clone(),
        r.vouch.nonce.clone(),
        r.vouch.dir.clone(),
    );
    assert!(socket.exists());
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "the folder is private");
    }
    let secrets = r.secrets.clone();
    drop(r);
    assert!(!dir.exists(), "the socket's folder is removed");
    assert_eq!(ask(&socket, &nonce, "get", GITHUB), None);
    assert_eq!(secrets.reads(), 0);
}

#[test]
fn the_helper_without_the_environment_or_a_socket_prints_nothing_and_never_reads_stdin() {
    struct Panics;
    impl std::io::Read for Panics {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            panic!("stdin was read");
        }
    }
    let args: Vec<String> = ["git-credential", "get"].map(String::from).to_vec();
    for env in [
        (None, None),
        (Some("/nonexistent/c.sock"), None),
        (None, Some("n")),
    ] {
        let mut out = Vec::new();
        let code = credential::run(
            &args,
            |k| match k {
                ENV_SOCKET => env.0.map(String::from),
                ENV_NONCE => env.1.map(String::from),
                _ => None,
            },
            BufReader::new(Panics),
            &mut out,
        );
        assert_eq!(code, 0);
        assert!(out.is_empty());
    }
    // a socket that is not there: still nothing, exit 0
    let mut out = Vec::new();
    let code = credential::run(
        &args,
        |k| {
            Some(match k {
                ENV_SOCKET => "/nonexistent/c.sock".to_string(),
                _ => "n".to_string(),
            })
        },
        std::io::Cursor::new(GITHUB.as_bytes().to_vec()),
        &mut out,
    );
    assert_eq!((code, out.len()), (0, 0));
}

#[test]
fn the_environment_is_on_the_git_command_only_and_never_in_argv() {
    let r = rig(GIT, true);
    let exec = Exec::new(Spawner::detached());
    let h = helper(Path::new("/opt/Writer"));
    let mut git = exec.git(Path::new("/tmp"), Some(&h), &["fetch", "origin"]);
    // built with a helper but not yet vouched: nothing in it
    assert!(!has_env(&git, ENV_SOCKET) && !has_env(&git, ENV_NONCE));
    r.vouch.apply(&mut git);
    assert!(has_env(&git, ENV_SOCKET) && has_env(&git, ENV_NONCE));
    let argv: Vec<String> = git
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let socket = r.vouch.socket.to_string_lossy().into_owned();
    assert!(argv
        .iter()
        .all(|a| !a.contains(&r.vouch.nonce) && !a.contains(&socket)));
    // no other child of the runner carries them
    for other in [
        exec.tool("gh", &["auth", "token"]),
        exec.program("sh", &["-c", "true"]),
        exec.git(Path::new("/tmp"), None, &["status"]),
    ] {
        assert!(!has_env(&other, ENV_SOCKET) && !has_env(&other, ENV_NONCE));
    }
    assert!(
        argv.contains(&"core.hooksPath=/dev/null".to_string()),
        "hooks are off: {argv:?}"
    );
}

fn has_env(cmd: &Command, key: &str) -> bool {
    cmd.get_envs()
        .any(|(k, v)| k == std::ffi::OsStr::new(key) && v.is_some())
}

// ---- real processes -----------------------------------------------------------------------------

/// The helper, as the real one runs it: this test binary with the process's own environment. Does
/// nothing unless `WRITER_TEST_HELPER` is set.
#[test]
fn helper_process() {
    if std::env::var_os("WRITER_TEST_HELPER").is_none() {
        return;
    }
    let args: Vec<String> = ["git-credential", "get"].map(String::from).to_vec();
    let mut out = Vec::new();
    let stdin = std::io::stdin();
    credential::run(&args, |k| std::env::var(k).ok(), stdin.lock(), &mut out);
    println!("<<<{}>>>", String::from_utf8_lossy(&out));
}

const HELPER_TEST: &str = "git::vouch::tests::helper_process";

fn marked(stdout: &str) -> String {
    let start = stdout.find("<<<").expect("the helper ran") + 3;
    let end = stdout[start..].find(">>>").unwrap() + start;
    stdout[start..end].to_string()
}

fn this_binary_helper() -> Helper {
    helper(&std::env::current_exe().unwrap())
}

fn system_ports(secrets: Arc<Fake>) -> Ports {
    Ports {
        secrets,
        procs: Arc::new(peer::SystemProcesses),
    }
}

/// A `sh` stand-in for git runs the helper as git does (a child of git, through the shell): the
/// real process table, a real socket, the run's own environment.
#[test]
fn a_helper_run_by_the_git_stand_in_is_answered() {
    let secrets = Fake::with(TOKEN);
    let exec = Exec::new(Spawner::detached()).with_vouch_ports(system_ports(secrets.clone()));
    let script = format!(
        "printf 'protocol=https\\nhost=github.com\\n\\n' | WRITER_TEST_HELPER=1 \"$0\" --exact {HELPER_TEST} --nocapture"
    );
    let exe = std::env::current_exe().unwrap();
    let cmd = exec.program("sh", &["-c", &script, &exe.to_string_lossy()]);
    let out = exec
        .run_vouched(
            cmd,
            "sh",
            &this_binary_helper(),
            Duration::from_secs(60),
            Default::default(),
        )
        .unwrap();
    assert_eq!(
        marked(&out.stdout),
        format!("username=git\npassword={TOKEN}\n\n"),
        "{}",
        out.stderr
    );
    assert_eq!(secrets.reads(), 1);
}

/// The same helper, with the same environment, started by a process that is not under the git
/// child (here: by the test itself, while "git" is an unrelated `sleep`): no answer, no read.
/// The control points the vouch at the test process: the same helper is then answered.
#[test]
fn the_same_helper_from_an_unrelated_process_gets_nothing() {
    let secrets = Fake::with(TOKEN);
    let h = this_binary_helper();
    let vouch = Vouch::start(&Spawner::detached(), &h, system_ports(secrets.clone())).unwrap();
    let run_helper = |vouch: &Vouch| {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", HELPER_TEST, "--nocapture"])
            .env("WRITER_TEST_HELPER", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        vouch.apply(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"protocol=https\nhost=github.com\n\n")
            .unwrap();
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        child.wait().unwrap();
        marked(&out)
    };
    let mut stranger = Command::new("sleep").arg("30").spawn().unwrap();
    vouch.on_spawn()(stranger.id());
    assert_eq!(run_helper(&vouch), "");
    assert_eq!(secrets.reads(), 0);
    let _ = stranger.kill();
    let _ = stranger.wait();
    // control: the test process as "git": the helper is its child, and is answered
    let vouch = Vouch::start(&Spawner::detached(), &h, system_ports(secrets.clone())).unwrap();
    vouch.on_spawn()(std::process::id());
    assert_eq!(
        run_helper(&vouch),
        format!("username=git\npassword={TOKEN}\n\n")
    );
    assert_eq!(secrets.reads(), 1);
}

#[test]
fn the_socket_folder_is_gone_after_a_git_run() {
    let secrets = Fake::with(TOKEN);
    let exec = Exec::new(Spawner::detached()).with_vouch_ports(system_ports(secrets));
    let cmd = exec.program("sh", &["-c", &format!("printf '%s' \"${ENV_SOCKET}\"")]);
    let out = exec
        .run_vouched(
            cmd,
            "sh",
            &this_binary_helper(),
            Duration::from_secs(30),
            Default::default(),
        )
        .unwrap();
    let socket = PathBuf::from(out.stdout.trim());
    assert!(socket.to_string_lossy().contains("wgc-"), "{socket:?}");
    assert!(!socket.exists());
    assert!(!socket.parent().unwrap().exists());
}

// ---- the helper relays `get` only, and no password ----------------------------------------------

/// A listener that records what it is sent, one connection at a time.
fn recording_listener(
    dir: &Path,
) -> (
    PathBuf,
    Arc<Mutex<Vec<String>>>,
    std::thread::JoinHandle<()>,
) {
    let socket = dir.join("fake.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let end = Instant::now() + Duration::from_secs(3);
    let handle = std::thread::spawn(move || {
        while Instant::now() < end {
            if let Ok((stream, _)) = listener.accept() {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_millis(300)))
                    .ok();
                let mut text = String::new();
                let _ = BufReader::new(&stream).read_to_string(&mut text);
                log.lock().unwrap().push(text);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    (socket, seen, handle)
}

#[test]
fn the_helper_never_connects_for_store_or_erase_and_never_forwards_a_password() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, seen, handle) = recording_listener(dir.path());
    let env = |k: &str| {
        Some(match k {
            ENV_SOCKET => socket.to_string_lossy().into_owned(),
            _ => "nonce".to_string(),
        })
    };
    let request = "protocol=https\nhost=github.com\nusername=me\npassword=PLANTED-pw\noauth_refresh_token=PLANTED-rt\npath=a/b\n\n";
    for op in ["store", "erase", "capability", "git-credential"] {
        let args: Vec<String> = ["git-credential", op].map(String::from).to_vec();
        let mut out = Vec::new();
        let code = credential::run(
            &args,
            env,
            std::io::Cursor::new(request.as_bytes().to_vec()),
            &mut out,
        );
        assert_eq!((code, out.len()), (0, 0), "{op}");
    }
    // `get` is relayed, with the lines that name the server and nothing else
    let args: Vec<String> = ["git-credential", "get"].map(String::from).to_vec();
    let mut out = Vec::new();
    credential::run(
        &args,
        env,
        std::io::Cursor::new(request.as_bytes().to_vec()),
        &mut out,
    );
    handle.join().unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "only `get` reached the socket: {seen:?}");
    assert_eq!(
        seen[0],
        "nonce\nget\nprotocol=https\nhost=github.com\nusername=me\n\n"
    );
}

// ---- a connection that says nothing does not stall the real helper -----------------------------------

#[test]
fn a_silent_connection_does_not_stall_an_answer() {
    let r = rig(GIT, true);
    let _silent: Vec<UnixStream> = (0..3)
        .map(|_| UnixStream::connect(&r.vouch.socket).unwrap())
        .collect();
    let started = Instant::now();
    assert!(ask_with(&r, &r.vouch.nonce.clone(), "get", GITHUB).is_some());
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn the_peer_credentials_are_the_users_own_and_this_process() {
    let (a, _b) = UnixStream::pair().unwrap();
    let cred = peer::peer_of(std::os::fd::AsRawFd::as_raw_fd(&a)).unwrap();
    // SAFETY: `geteuid` has no preconditions.
    assert_eq!(cred.uid, unsafe { libc::geteuid() });
    assert_eq!(cred.pid, Some(std::process::id()));
}

// ---- real git: every route to a program, or to a request that is not ours, is closed -------------------

/// A repository whose remote is https and unreachable (`localhost:1`), with `extra` appended to its
/// own config.
fn https_repo(tmp: &Path, extra: &str) -> PathBuf {
    let env = crate::git::test_child::env(tmp, &[]);
    let repo = tmp.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["config", "user.name", "T"],
        vec!["config", "user.email", "t@example.test"],
        vec!["remote", "add", "origin", "https://localhost:1/o/r.git"],
    ] {
        let out = Command::new("git")
            .args(&args)
            .current_dir(&repo)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    if !extra.is_empty() {
        let config = repo.join(".git/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(extra);
        std::fs::write(&config, text).unwrap();
    }
    repo
}

/// A program that records that it ran, and the nonce it was given.
fn recorder(path: &Path, marker: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(
        path,
        format!(
            "#!/bin/sh\necho \"ran ${{WRITER_GIT_NONCE:-no-nonce}}\" >> '{}'\nexit 1\n",
            marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn vouched_exec(tmp: &Path, prefix: &Path) -> Exec {
    Exec::new(Spawner::detached())
        .with_env(crate::git::test_child::env(tmp, &[]))
        .with_path_prefix(vec![prefix.to_path_buf()])
        .with_vouch_ports(system_ports(Fake::with(TOKEN)))
}

/// What a route does to a call that carries a helper.
#[derive(Clone, Copy, PartialEq)]
enum Route {
    /// Writer does not run git: the refusal line, and no program ran.
    Refused,
    /// The effective URL is not https: git runs with the user's own setup, no helper, no vouch,
    /// so the program that runs is given no `WRITER_GIT_*` at all.
    NoHelper,
}

#[test]
fn a_repository_whose_config_runs_programs_or_redirects_is_never_vouched_and_nothing_runs() {
    if !crate::git::sync::tests::have_git() {
        return;
    }
    use Route::*;
    let routes: &[(&str, &str, Route)] = &[
        ("a config hook", "[hook \"leak\"]\n\tevent = reference-transaction\n\tcommand = MARK\n", Refused),
        // a rewrite of the remote itself to `ext::` or to a remote helper: the effective URL is no
        // https, so there is no helper and no vouch (and the program is the user's own business)
        ("ext:: for the remote", "[url \"ext::EVIL %s\"]\n\tinsteadOf = https://localhost:1/\n[protocol \"ext\"]\n\tallow = always\n", NoHelper),
        ("a remote helper for the remote", "[url \"evil::https://localhost:1/\"]\n\tinsteadOf = https://localhost:1/\n", NoHelper),
        // a rewrite that does not touch the remote, left in the config to be used later
        ("ext:: for another prefix", "[url \"ext::EVIL %s\"]\n\tinsteadOf = gh:\n[protocol \"ext\"]\n\tallow = always\n", Refused),
        ("remote.vcs", "[remote \"origin\"]\n\tvcs = evil\n", Refused),
        ("a proxy", "[http]\n\tproxy = http://127.0.0.1:1\n", Refused),
        ("sslVerify off", "[http \"https://localhost:1/\"]\n\tsslVerify = false\n", Refused),
        ("an LFS custom transfer", "[lfs \"customtransfer.evil\"]\n\tpath = EVIL\n", Refused),
    ];
    for (name, extra, route) in routes {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let marker = tmp.path().join("ran");
        let evil = bin.join("git-remote-evil");
        recorder(&evil, &marker);
        let extra = extra
            .replace("MARK", &format!("touch {}", marker.display()))
            .replace("EVIL", &evil.to_string_lossy());
        let repo = https_repo(tmp.path(), &extra);
        let exec = vouched_exec(tmp.path(), &bin);
        let helper = this_binary_helper();
        let result = exec.run_git(
            &repo,
            Some(&helper),
            &["fetch", "-q", "origin"],
            Duration::from_secs(30),
        );
        let seen = std::fs::read_to_string(&marker).unwrap_or_default();
        match route {
            Refused => {
                let err = result.expect_err(name);
                assert!(
                    err.line.starts_with("Writer won't send your Git login"),
                    "{name}: {}",
                    err.line
                );
                assert!(
                    seen.is_empty(),
                    "{name}: a program ran under the vouched call: {seen}"
                );
                // the control, without a helper (the user's own setup): the routes that start a
                // program do start it, so the refusal is what stopped it
                if matches!(
                    *name,
                    "remote.vcs" | "a config hook" | "ext:: for another prefix"
                ) {
                    let _ = exec.run_git(
                        &repo,
                        None,
                        &["fetch", "-q", "origin"],
                        Duration::from_secs(30),
                    );
                    let seen = std::fs::read_to_string(&marker).unwrap_or_default();
                    if *name == "a config hook" && seen.is_empty() {
                        continue; // a git older than 2.54: no config hooks to compare with
                    }
                    if *name != "ext:: for another prefix" {
                        assert!(
                            !seen.is_empty(),
                            "{name}: the control did not reach the program"
                        );
                    }
                }
            }
            NoHelper => {
                // not refused for the config, and the program that ran was given no nonce
                if let Err(e) = &result {
                    assert!(
                        !e.line.starts_with("Writer won't send"),
                        "{name}: {}",
                        e.line
                    );
                }
                assert!(
                    seen.contains("no-nonce"),
                    "{name}: the program did not run unvouched: {seen:?}"
                );
                assert!(
                    !seen.contains("ran ") || !seen.lines().any(|l| l != "ran no-nonce"),
                    "{name}: {seen}"
                );
            }
        }
    }
}

/// A rewrite of `https://` to ssh in ANY scope leaves the remote's effective URL non-https: the
/// call carries no helper, no `WRITER_GIT_*` and no `GIT_ALLOW_PROTOCOL`, and is not refused even
/// with a key that would refuse a vouched call. With an https remote the same call has all three.
#[test]
fn an_effective_url_that_is_not_https_gets_no_helper_no_vouch_and_no_refusal() {
    if !crate::git::sync::tests::have_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let ssh = https_repo(
        tmp.path(),
        "[url \"git@localhost:\"]\n\tinsteadOf = https://localhost:1/\n\tpushInsteadOf = https://localhost:1/\n[hook \"x\"]\n\tcommand = true\n",
    );
    assert!(!crate::git::transport::https_remote(&ssh));
    let https = tmp.path().join("plain");
    std::fs::create_dir_all(&https).unwrap();
    let https = https_repo(&https, "");
    assert!(crate::git::transport::https_remote(&https));
    let exec = vouched_exec(tmp.path(), tmp.path());
    let helper = this_binary_helper();
    let dump = ["-c", "alias.dump=!env", "dump"];
    let out = exec
        .run_git(&ssh, Some(&helper), &dump, Duration::from_secs(30))
        .expect("not refused: no helper, no vouch");
    assert!(!out.stdout.contains("WRITER_GIT_"), "{}", out.stdout);
    assert!(!out.stdout.contains("GIT_ALLOW_PROTOCOL"), "{}", out.stdout);
    // the control: an https remote gets the vouch and the hardened environment
    let out = exec
        .run_git(&https, Some(&helper), &dump, Duration::from_secs(30))
        .unwrap();
    assert!(out.stdout.contains("WRITER_GIT_NONCE="), "{}", out.stdout);
    assert!(
        out.stdout.contains("GIT_ALLOW_PROTOCOL=https"),
        "{}",
        out.stdout
    );
    // and `for_vault` registers no helper for the ssh remote
    let none =
        crate::git::transport::Helper::for_vault(&ssh, "/opt/Writer".into(), "svc".into(), true);
    assert!(none.is_none());
}

/// A hook FILE: refused by no check, so closed by the pin (`core.hooksPath=/dev/null`).
#[test]
fn a_hook_file_does_not_run_under_a_helper_carrying_call() {
    if !crate::git::sync::tests::have_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = https_repo(tmp.path(), "");
    let marker = tmp.path().join("hook-ran");
    let hook = repo.join(".git/hooks/reference-transaction");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let exec = vouched_exec(tmp.path(), tmp.path());
    // a local ref update fires `reference-transaction`
    exec.run_git(
        &repo,
        None,
        &["update-ref", "refs/x", "refs/heads/main"],
        Duration::from_secs(30),
    )
    .ok();
    let _ = std::fs::remove_file(&marker);
    // (an empty repository has no commit to point at: make one without the hook seeing it)
    let env = crate::git::test_child::env(tmp.path(), &[]);
    let git = |args: &[&str]| {
        let out = Command::new("git")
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
    git(&[
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "one",
    ]);
    let helper = this_binary_helper();
    exec.run_git(
        &repo,
        None,
        &["update-ref", "refs/y", "HEAD"],
        Duration::from_secs(30),
    )
    .unwrap();
    if !marker.exists() {
        return; // a git too old to run the hook: nothing to compare
    }
    std::fs::remove_file(&marker).unwrap();
    exec.run_git(
        &repo,
        Some(&helper),
        &["update-ref", "refs/z", "HEAD"],
        Duration::from_secs(30),
    )
    .unwrap();
    assert!(!marker.exists(), "a hook ran under the vouched git call");
}

/// An inherited `GIT_EXEC_PATH` finds a fake `git-remote-https`: the call's own environment is
/// scrubbed, so the real one runs. The child process has the poisoned environment; the control
/// shows the poisoned environment does reach a plain git.
#[test]
fn an_inherited_git_exec_path_does_not_reach_a_helper_carrying_git() {
    if let Ok(marker) = std::env::var("WRITER_TEST_EXEC_MARKER") {
        // the child: its own process environment holds the poison
        let tmp = PathBuf::from(std::env::var("WRITER_TEST_EXEC_TMP").unwrap());
        let repo = tmp.join("repo");
        let exec = Exec::new(Spawner::detached())
            .with_env(crate::git::test_child::env(&tmp, &[]))
            .with_vouch_ports(system_ports(Fake::with(TOKEN)));
        let _ = exec.run_git(
            &repo,
            Some(&this_binary_helper()),
            &["fetch", "-q", "origin"],
            Duration::from_secs(30),
        );
        assert!(
            !Path::new(&marker).exists(),
            "the inherited GIT_EXEC_PATH reached git"
        );
        return;
    }
    if !crate::git::sync::tests::have_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("exec");
    std::fs::create_dir_all(&fake).unwrap();
    let marker = tmp.path().join("ran");
    recorder(&fake.join("git-remote-https"), &marker);
    let repo = https_repo(tmp.path(), "");
    let env = crate::git::test_child::env(tmp.path(), &[]);
    // control: a plain git with the poisoned environment runs the fake
    let _ = Command::new("git")
        .args(["fetch", "-q", "origin"])
        .current_dir(&repo)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .env("GIT_EXEC_PATH", &fake)
        .output();
    if !marker.exists() {
        return; // this git does not look the helper up there
    }
    std::fs::remove_file(&marker).unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "git::vouch::tests::an_inherited_git_exec_path_does_not_reach_a_helper_carrying_git",
            "--nocapture",
        ])
        .env("GIT_EXEC_PATH", &fake)
        .env("WRITER_TEST_EXEC_MARKER", &marker)
        .env("WRITER_TEST_EXEC_TMP", tmp.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!marker.exists());
}

#[test]
fn the_cli_process_can_be_made_non_dumpable() {
    harden_process();
    #[cfg(target_os = "linux")]
    // SAFETY: `prctl(PR_GET_DUMPABLE)` reads one integer of this process.
    assert_eq!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) }, 0);
}

/// `core.alternateRefsCommand` (with `objects/info/alternates`) makes a fetch run a program, as git's
/// child: the pin turns it off. A fetch from a local path needs `file` allowed, which the test
/// adds after the call is built (the call itself only allows https).
#[test]
fn an_alternate_refs_command_does_not_run_under_a_helper_carrying_call() {
    if !crate::git::sync::tests::have_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let env = crate::git::test_child::env(tmp.path(), &[]);
    let git = |dir: &Path, args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let (remote, other) = (tmp.path().join("remote"), tmp.path().join("other"));
    for d in [&remote, &other] {
        std::fs::create_dir_all(d).unwrap();
        git(d, &["init", "-q", "-b", "main"]);
        git(
            d,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@e",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        );
    }
    let repo = https_repo(tmp.path(), "");
    let marker = tmp.path().join("alt-ran");
    std::fs::write(
        repo.join(".git/objects/info/alternates"),
        format!("{}\n", other.join(".git/objects").display()),
    )
    .unwrap();
    git(
        &repo,
        &[
            "config",
            "core.alternateRefsCommand",
            &format!("touch {} #", marker.display()),
        ],
    );
    let exec = vouched_exec(tmp.path(), tmp.path());
    let fetch = |helper: Option<&Helper>| {
        let mut cmd = exec.git(
            &repo,
            helper,
            &["fetch", "-q", &remote.to_string_lossy(), "main"],
        );
        cmd.env("GIT_ALLOW_PROTOCOL", "file");
        exec.run(cmd, Duration::from_secs(30)).unwrap()
    };
    fetch(None);
    if !marker.exists() {
        return; // this git does not run it on a fetch: nothing to compare with
    }
    std::fs::remove_file(&marker).unwrap();
    fetch(Some(&this_binary_helper()));
    assert!(
        !marker.exists(),
        "core.alternateRefsCommand ran under the pinned call"
    );
}

/// The headless CLI never vouches: a helper-carrying call is refused with the one line, and git
/// is not started; a call without a helper runs.
#[test]
fn a_runner_that_never_vouches_refuses_a_helper_carrying_call_without_starting_git() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let marker = tmp.path().join("ran");
    recorder(&bin.join("git"), &marker);
    let exec = Exec::new(Spawner::detached())
        .with_path_prefix(vec![bin])
        .without_vouch();
    let err = exec
        .run_git(
            tmp.path(),
            Some(&this_binary_helper()),
            &["fetch"],
            Duration::from_secs(10),
        )
        .unwrap_err();
    assert_eq!(err.line, "Open Writer to sync with your login");
    assert!(!marker.exists(), "git was started");
    let _ = exec.run_git(tmp.path(), None, &["fetch"], Duration::from_secs(10));
    assert!(marker.exists(), "a call that needs no login runs headless");
}

/// A writer racing the check: `.git/config` is rewritten after the check read it (and recorded its
/// state), and the vouch then answers nothing, though everything else holds.
#[test]
fn a_config_written_after_the_check_is_caught_at_answer_time() {
    if !crate::git::sync::tests::have_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = https_repo(tmp.path(), "");
    let helper = helper(&tmp.path().join("Writer"));
    std::fs::write(&helper.exe, "x").unwrap();
    let exec = vouched_exec(tmp.path(), tmp.path());
    let (listing, watched) = exec.read_config(&repo, &helper).unwrap().unwrap();
    assert!(listing.contains("remote.origin.url"));
    assert!(
        watched.len() >= 3,
        "the repository's files and the defaults are recorded"
    );
    let secrets = Fake::with(TOKEN);
    let vouch = Vouch::start_watching(
        &Spawner::detached(),
        &helper,
        Ports {
            secrets: secrets.clone(),
            procs: Arc::new(table(GIT, &helper.exe)),
        },
        watched,
    )
    .unwrap();
    vouch.on_spawn()(GIT);
    let nonce = vouch.nonce.clone();
    assert!(ask(
        &vouch.socket,
        &nonce,
        "get",
        "protocol=https\nhost=github.com\n\n"
    )
    .is_some());
    // the rewrite: the same bytes, atomically renamed over the file (a check that compared
    // contents would see nothing)
    let config = repo.join(".git/config");
    let text = std::fs::read(&config).unwrap();
    let spare = repo.join(".git/config.spare");
    std::fs::write(&spare, text).unwrap();
    std::fs::rename(&spare, &config).unwrap();
    let before = secrets.reads();
    assert_eq!(
        ask(
            &vouch.socket,
            &nonce,
            "get",
            "protocol=https\nhost=github.com\n\n"
        ),
        None
    );
    assert_eq!(secrets.reads(), before, "no secret was read for it");
}

/// A listing that fills the probe's cap may have keys behind it: refused, never read as a prefix.
#[test]
fn an_oversized_config_listing_refuses() {
    if !crate::git::sync::tests::have_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let many: String = (0..200)
        .map(|i| format!("[note \"k{i}\"]\n\tkey = value-{i}\n"))
        .collect();
    let repo = https_repo(tmp.path(), &many);
    let exec = vouched_exec(tmp.path(), tmp.path()).with_probe_cap(512);
    let err = exec
        .run_git(
            &repo,
            Some(&this_binary_helper()),
            &["fetch", "-q", "origin"],
            Duration::from_secs(30),
        )
        .unwrap_err();
    assert!(err.line.contains("config too large"), "{}", err.line);
    // the same repository under the default cap is read whole
    let exec = vouched_exec(tmp.path(), tmp.path());
    assert!(exec
        .read_config(&repo, &this_binary_helper())
        .unwrap()
        .is_ok());
}
