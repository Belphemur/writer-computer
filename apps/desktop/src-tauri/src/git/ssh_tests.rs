//! A host's calls over SSH with a fake `ssh` that writes down how it was started, reads the key it was
//! told of, and starts the asked `git-upload-pack` or `git-receive-pack` on a bare repository of this
//! disk. Keys are read by the machine's own `ssh-keygen`.
//! No host is contacted.

use super::super::host_rig::Rig;
use super::super::transport::{Access, Fetched, Transport, REMOTE, TWO_ADDRESSES};
use super::super::{config_write, guard, test_child, vouch};
use super::*;
use crate::features::scope::Spawner;
use crate::ipc::peer::SystemProcesses;
use crate::test_script::{openssh, write_program, HANG};
use std::time::Instant;

const BLOB: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIFfov8/YijVUvWv1KwWEcflwlW3MEA9/PvxjjCjfZ4Rd";

/// The store of a host that holds these keys.
struct Store(BTreeMap<Slot, String>);

impl vouch::Secrets for Store {
    fn token(&self) -> Option<String> {
        None
    }
    fn cli(&self, _: &super::super::forge::Forge, _: &str) -> Option<String> {
        None
    }
    fn deploy_key(&self, slot: Slot) -> Option<SecretValue> {
        self.0.get(&slot).cloned().map(SecretValue::new)
    }
}

struct World {
    rig: Rig,
    bin: PathBuf,
    bare: PathBuf,
    url: RemoteUrl,
    private: String,
    exec: Exec,
}

fn plain(bin: &Path) -> Exec {
    let git = crate::test_script::git_dir().unwrap().to_path_buf();
    Exec::new(Spawner::detached()).with_path_prefix(vec![bin.to_path_buf(), git])
}

/// A served vault with one version, a deploy key, an accepted host key and an SSH remote.
fn world() -> World {
    let rig = Rig::new();
    rig.write("Plan.md", "one\n");
    rig.init();
    rig.commit().unwrap();
    let (bin, bare) = (rig.outside.join("bin"), rig.outside.join("bare.git"));
    std::fs::create_dir(&bin).unwrap();
    let env = test_child::env(rig.outside.as_path(), &[]);
    test_child::git(
        &env,
        &rig.outside,
        &["init", "-q", "--bare", "-b", "main", "bare.git"],
    );
    let text = format!("ssh://git@forge.test:2222{}", bare.display());
    let url = RemoteUrl::for_server(&text).unwrap();
    config_write::set_remote(&rig.root, REMOTE, &text).unwrap();
    let (private, public) = make_key().unwrap();
    let private = private.expose().to_string();
    Known::update(&rig.root, |k| {
        let key = Key {
            public,
            repo: url.repo_id(),
            opens_account: false,
        };
        k.keys.insert(Slot::Made, key);
        k.in_use = Some(Slot::Made);
        k.scanned = Some(HostKeys {
            host: "forge.test".into(),
            port: 2222,
            keys: host_keys(&format!("x ssh-ed25519 {BLOB}\n")),
        });
        k.accepted = k.scanned.clone();
    })
    .unwrap();
    let ports = vouch::Ports {
        secrets: Arc::new(Store([(Slot::Made, private.clone())].into())),
        procs: Arc::new(SystemProcesses),
    };
    let exec = plain(&bin).with_vouch_ports(ports);
    let w = World {
        rig,
        bin,
        bare,
        url,
        private,
        exec,
    };
    w.ssh("");
    w
}

impl World {
    /// The fake `ssh`; `first` runs before it serves.
    fn ssh(&self, first: &str) {
        let git = crate::test_script::git_dir().unwrap().join("git");
        let out = self.rig.outside.display().to_string();
        let body = format!(
            r#"#!/bin/sh
printf '%s\n' "$@" > '{out}/args'
env > '{out}/env'
echo $$ > '{out}/pid'
was=
for a in "$@"; do
  last=$a
  if [ "$was" = -i ]; then key=$a; fi
  case "$a" in UserKnownHostsFile=*) hosts=${{a#*=}};; esac
  was=$a
done
cat "$hosts" > '{out}/hosts'
printf '%s\n' "$key" "$hosts" > '{out}/files'
stat -L -c %i "$key" "$hosts" > '{out}/inodes' 2>/dev/null
ssh-keygen -y -P '' -f "$key" > '{out}/held'
{first}
case "$last" in git-upload-pack*|git-receive-pack*) eval "exec '{}' ${{last#git-}}";; esac
echo 'no such command' >&2; exit 1
"#,
            git.display()
        );
        write_program(&self.bin.join("ssh"), &body);
    }

    fn seen(&self, name: &str) -> String {
        std::fs::read_to_string(self.rig.outside.join(name)).unwrap_or_default()
    }

    fn over(&self) -> Transport<'_> {
        Transport {
            exec: &self.exec,
            root: &self.rig.root,
            helper: None,
            secrets: Vec::new(),
        }
    }

    /// What the last call was handed is gone with it.
    fn handed_is_gone(&self) {
        let files = self.seen("files");
        assert_eq!(files.lines().count(), 2, "a call was made: {files}");
        for file in files.lines().map(Path::new) {
            assert!(file.is_absolute() && !file.exists(), "{file:?}");
            if cfg!(target_os = "linux") {
                // in the shell before it, which a real `ssh` needs: that one closes its own files
                let own = format!("/proc/{}/", self.seen("pid").trim());
                assert!(file.starts_with("/proc") && !file.starts_with(own));
            }
        }
        // nor does this process, which is the server's in a server, keep one open
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let inodes = self.seen("inodes");
            assert_eq!(inodes.lines().count(), 2, "{inodes}");
            for open in std::fs::read_dir("/proc/self/fd").unwrap().flatten() {
                let name = std::fs::read_link(open.path()).unwrap_or_default();
                if name.to_string_lossy().starts_with("/memfd:writer-git") {
                    // (another test's may be open now)
                    let inode = std::fs::metadata(open.path()).map_or(0, |m| m.ino());
                    assert!(!inodes.lines().any(|i| i == inode.to_string()), "{name:?}");
                }
            }
        }
    }
}

#[test]
fn a_call_is_handed_the_key_and_leaves_none() {
    if !openssh() {
        return;
    }
    let w = world();
    w.over().push("main").unwrap();
    let public = Known::read(&w.rig.root).unwrap().keys[&Slot::Made]
        .public
        .clone();
    assert_eq!(w.seen("held").trim(), public);
    w.handed_is_gone();
    assert_eq!(w.over().fetch("main").unwrap(), Fetched::Updated);
    w.handed_is_gone();
    // exactly the options there are, and where to
    let args = w.seen("args");
    for option in OPTIONS {
        assert!(args.contains(&format!("-o\n{option}\n")), "{option}");
    }
    assert!(args.starts_with("-F\n/dev/null\n-i\n"), "{args}");
    assert!(args.contains("-p\n2222\ngit@forge.test\n"), "{args}");
    assert_eq!(args.matches("-o\n").count(), OPTIONS.len() + 2, "{args}"); // SendEnv is git's
    assert_eq!(
        w.seen("hosts"),
        format!("[forge.test]:2222 ssh-ed25519 {BLOB}\n")
    );
    // and nothing of the private half, nor a way to another agent
    let env = w.seen("env");
    assert!(
        !env.contains("SSH_AUTH_SOCK") && !env.contains("WRITER_GIT_"),
        "{env}"
    );
    assert!(env.contains("GIT_ALLOW_PROTOCOL=ssh\n"), "{env}");
    let secret = w.private.lines().nth(1).unwrap();
    assert!(![env, args].iter().any(|t| t.contains(secret)));
}

#[test]
fn the_key_goes_with_a_call_that_fails_or_is_cut() {
    if !openssh() {
        return;
    }
    let w = world();
    w.ssh("echo 'git@forge.test: Permission denied (publickey).' >&2; exit 255");
    assert_eq!(w.over().fetch("main").unwrap_err().kind, Kind::Auth);
    w.handed_is_gone();
    // cut by its deadline, once it runs
    w.ssh(HANG);
    std::fs::remove_file(w.rig.outside.join("files")).unwrap();
    let cut = w.exec.run_git(
        &w.rig.root,
        None,
        &["fetch", REMOTE],
        Duration::from_secs(4),
    );
    assert_eq!(cut.unwrap_err().kind, Kind::Timeout);
    if !w.seen("files").is_empty() {
        w.handed_is_gone();
    }
}

/// The feature stops while a call runs.
#[test]
fn the_key_goes_when_the_feature_stops() {
    if !openssh() {
        return;
    }
    let mut w = world();
    w.ssh(&format!(
        ": > '{}'\n{HANG}",
        w.rig.outside.join("runs").display()
    ));
    let scope = crate::features::scope::FeatureScope::new("git", None);
    let ports = vouch::Ports {
        secrets: Arc::new(Store([(Slot::Made, w.private.clone())].into())),
        procs: Arc::new(SystemProcesses),
    };
    let git = crate::test_script::git_dir().unwrap().to_path_buf();
    w.exec = Exec::new(scope.spawner())
        .with_path_prefix(vec![w.bin.clone(), git])
        .with_vouch_ports(ports);
    let runs = w.rig.outside.join("runs");
    std::thread::scope(|s| {
        let stop = s.spawn(|| {
            let until = Instant::now() + crate::test_script::PATIENCE;
            while !runs.exists() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            scope.shutdown(Duration::from_secs(5));
        });
        assert_eq!(w.over().fetch("main").unwrap_err().kind, Kind::Cancelled);
        stop.join().unwrap();
    });
    w.handed_is_gone();
}

#[test]
fn the_check_finds_a_key_that_cannot_write_and_changes_nothing() {
    if !openssh() {
        return;
    }
    let w = world();
    let halves = std::cell::RefCell::new(Vec::new());
    let told = |a| halves.borrow_mut().push(a);
    w.over().check_access(&told).unwrap();
    assert_eq!(halves.take(), [Access::Read, Access::Write]);
    w.ssh("case \"$last\" in git-receive-pack*) echo 'ERROR: The key you are authenticating with has been marked as read only.' >&2; exit 1;; esac");
    let err = w.over().check_access(&told).unwrap_err();
    assert_eq!((err.kind, halves.take().len()), (Kind::ReadOnly, 2));
    w.ssh("echo 'ERROR: Repository not found.' >&2; exit 1");
    let err = w.over().check_access(&told).unwrap_err();
    assert_eq!((err.kind, halves.take().len()), (Kind::NotFound, 1));
    let env = test_child::env(w.rig.outside.as_path(), &[]);
    let refs = || test_child::git(&env, &w.bare, &["for-each-ref"]);
    assert_eq!(refs(), "");
    // a branch of the check's name that is there says nothing about the key, and stays
    w.ssh("");
    w.over().push("main").unwrap();
    let branch = ["branch", "writer-access-check", "main"];
    test_child::git(&env, &w.bare, &branch);
    let before = refs();
    w.over().check_access(&told).unwrap();
    assert_eq!(refs(), before);
}

#[test]
fn a_host_that_was_not_accepted_or_changed_is_not_talked_to() {
    if !openssh() {
        return;
    }
    let w = world();
    w.ssh("echo '@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @' >&2; echo 'Host key verification failed.' >&2; exit 255");
    let err = w.over().fetch("main").unwrap_err();
    assert_eq!(err.kind, Kind::HostKey, "{err:?}");
    std::fs::remove_file(w.rig.outside.join("args")).unwrap();
    Known::update(&w.rig.root, |k| k.accepted = None).unwrap();
    assert_eq!(w.over().fetch("main").unwrap_err().kind, Kind::HostKey);
    assert_eq!(w.seen("args"), "", "no ssh was started");
}

#[test]
fn a_config_that_names_an_ssh_command_stops_a_hosts_call() {
    if !openssh() {
        return;
    }
    for (section, sub, key) in [
        ("core", None, "sshCommand"),
        ("core", None, "gitProxy"),
        ("ssh", None, "variant"),
        ("lfs", Some("ssh"), "retries"),
    ] {
        let w = world();
        let entry = config_write::Entry {
            section,
            subsection: sub,
            key,
            value: "1",
        };
        config_write::set_local(&w.rig.root, &[entry]).unwrap();
        let err = w.over().fetch("main").unwrap_err();
        assert!(err.line.contains(&key.to_lowercase()), "{}", err.line);
        assert_eq!(w.seen("args"), "", "{key}");
        // on a desktop it is the user's own
        let listing = format!("global\0file:x\0{section}.{key}\n1\0");
        assert_eq!(guard::refusal_from(listing.as_bytes(), false), None);
    }
}

#[test]
fn a_remote_that_is_read_one_way_and_written_another_is_refused() {
    if !openssh() {
        return;
    }
    // git pushes to every `pushurl`: another scheme, another repository of the same host, and one more
    // beside the right one
    let right = world().url.text().to_string();
    let other = "ssh://git@forge.test:2222/ada/other.git";
    for urls in [
        vec!["https://forge.test/ada/notes.git"],
        vec![other],
        vec![right.as_str(), other],
    ] {
        let w = world();
        let own = w.url.text().to_string();
        let lines: String = urls
            .iter()
            .map(|u| if *u == right { own.as_str() } else { *u })
            .map(|u| format!("\tpushurl = {u}\n"))
            .collect();
        append(&w, &format!("[remote \"{REMOTE}\"]\n{lines}"));
        assert_eq!(w.over().push("main").unwrap_err().line, TWO_ADDRESSES);
        assert_eq!(w.seen("args"), "", "{urls:?}");
    }
}

fn append(w: &World, text: &str) {
    use std::io::Write;
    let file = w.rig.git_dir().join("config");
    let mut file = std::fs::OpenOptions::new().append(true).open(file).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

/// A store that takes a while to answer, in which somebody writes to the repository's config.
struct Slow(Store, PathBuf);

impl vouch::Secrets for Slow {
    fn token(&self) -> Option<String> {
        None
    }
    fn cli(&self, _: &super::super::forge::Forge, _: &str) -> Option<String> {
        None
    }
    fn deploy_key(&self, slot: Slot) -> Option<SecretValue> {
        let text = std::fs::read_to_string(&self.1).unwrap();
        std::fs::write(&self.1, text + "[core]\n\tpager = x\n").unwrap();
        self.0.deploy_key(slot)
    }
}

/// What was looked at before the store answered is looked at again.
#[test]
fn a_config_that_changes_while_the_key_is_read_stops_the_call() {
    if !openssh() {
        return;
    }
    let mut w = world();
    let store = Store([(Slot::Made, w.private.clone())].into());
    let ports = vouch::Ports {
        secrets: Arc::new(Slow(store, w.rig.git_dir().join("config"))),
        procs: Arc::new(SystemProcesses),
    };
    w.exec = plain(&w.bin).with_vouch_ports(ports);
    let err = w.over().fetch("main").unwrap_err();
    assert!(err.line.contains("config changed"), "{}", err.line);
    assert_eq!(w.seen("args"), "", "no ssh was started");
}

/// `sh -c <script>` of a test, which prints.
fn shell(script: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script]).stderr(std::process::Stdio::null());
    cmd
}

#[test]
fn what_is_handed_over_is_read_by_the_child_it_is_given_to() {
    let handed = Handed::new("a text").unwrap();
    let script = format!("cat {}; exit 3", handed.name);
    let mut cmd = shell(&script);
    handed.give(&mut cmd);
    let read = |mut cmd: Command| String::from_utf8(cmd.output().unwrap().stdout).unwrap();
    assert_eq!(read(cmd), "a text");
    if cfg!(target_os = "linux") {
        assert!(matches!(handed.at, Place::Memory(_)), "no file on a server");
        assert_eq!(read(shell(&script)), "", "another child has it not");
    }
    drop(handed);
    assert_eq!(read(shell(&script)), "");

    // a system without such memory
    let tmp = tempfile::tempdir().unwrap();
    let file = Handed::in_folder(tmp.path(), "a text").unwrap();
    assert_eq!(std::fs::read_to_string(&file.name).unwrap(), "a text");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let at = Path::new(&file.name);
        assert_eq!((mode(at), mode(at.parent().unwrap())), (0o600, 0o700));
    }
    drop(file);
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}

/// What a program of a call starts with: no core file, and a shell that is still there, whose open files
/// are what [`Handed::name`] names.
#[cfg(unix)]
#[test]
fn a_program_that_is_handed_something_leaves_no_core_file_and_its_shell_stays() {
    let handed = Handed::new("a text").unwrap();
    let line = Handed::line(
        Path::new("/bin/sh"),
        "-c 'ulimit -c; echo $PPID $$; exit 3'",
    );
    let mut cmd = shell(&line);
    handed.give(&mut cmd);
    let child = cmd.stdout(std::process::Stdio::piped()).spawn().unwrap();
    let shell = child.id().to_string();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(3), "the program's own answer");
    let said = String::from_utf8(out.stdout).unwrap();
    let said: Vec<&str> = said.split_whitespace().collect();
    assert_eq!(said[..2], ["0", &shell], "{said:?}");
    assert_ne!(said[2], shell, "the shell is not the program");
}

/// Also a process that may open it, such as an agent that nothing confines.
#[cfg(target_os = "linux")]
#[test]
fn nobody_changes_what_was_handed_over() {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    let handed = Handed::new("a text").unwrap();
    let Place::Memory(file) = &handed.at else {
        panic!("no file on a server");
    };
    let at = format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd());
    let open = |o: &mut std::fs::OpenOptions| o.open(&at);
    let mut options = std::fs::OpenOptions::new();
    if let Ok(mut more) = open(options.append(true)) {
        assert!(more.write_all(b" more").is_err());
        assert!(more.set_len(0).is_err());
    }
    assert_eq!(std::fs::read_to_string(&at).unwrap(), "a text");
    // SAFETY: asks a descriptor of this test for its seals, and the system for a file it gives back.
    let (seals, known) = unsafe {
        let seals = libc::fcntl(file.as_raw_fd(), libc::F_GET_SEALS);
        let flags = libc::MFD_CLOEXEC | libc::MFD_NOEXEC_SEAL;
        let asked = libc::memfd_create(c"writer-test".as_ptr(), flags);
        if asked >= 0 {
            libc::close(asked);
        }
        (seals, asked >= 0)
    };
    assert_ne!(seals & libc::F_SEAL_SEAL, 0);
    assert_eq!(
        seals & libc::F_SEAL_EXEC != 0,
        known,
        "where the kernel has it"
    );
}

/// What a server on a Mac leaves when it is killed in a call, and what is not that.
#[test]
fn a_key_that_was_left_is_removed_once_no_call_can_have_it() {
    let tmp = tempfile::tempdir().unwrap();
    let hour = Duration::from_secs(3600);
    let folder = |name: &str, file: &str, age: Duration| {
        let dir = tmp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        let file = std::fs::File::create(dir.join(file)).unwrap();
        file.set_modified(std::time::SystemTime::now() - age)
            .unwrap();
        dir
    };
    let left = folder("wgc-1", HANDED_FILE, hour);
    let others = [
        folder("wgc-2", HANDED_FILE, Duration::ZERO),
        folder("wgc-3", "c.sock", hour),
        folder("mine", HANDED_FILE, hour),
    ];
    remove_left(tmp.path(), LEFT_AFTER);
    assert!(!left.exists() && others.iter().all(|d| d.exists()));
    assert!(LEFT_AFTER > LFS_TIMEOUT, "the longest call");
}

/// The kernel's own answer, under each confinement this machine has: an agent child does not read what
/// a child outside was handed.
#[cfg(target_os = "linux")]
#[test]
fn an_agent_child_does_not_read_what_was_handed_over() {
    use crate::agent_confinement::{tests_support::skip, Confinement};
    use crate::pysandbox::landlock_sandbox;
    use crate::spawn_identity::tests_support::{confined_identity, run_script};
    use std::io::{BufRead, BufReader};
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("writer");
    let Some(mut identity) = confined_identity(&data, "a handed key") else {
        return;
    };
    let handed = Handed::new("the key").unwrap();
    let mut holder = shell(&format!("echo {}; read -r end", handed.name));
    handed.give(&mut holder);
    let mut holder = holder
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut at = String::new();
    BufReader::new(holder.stdout.take().unwrap())
        .read_line(&mut at)
        .unwrap();
    let at = at.trim();
    let mut all = vec![identity.rule.by.clone()];
    match landlock_sandbox::check() {
        Ok(()) => {
            // as a kernel before 6.12 has it, and as this one does where it is newer
            let scoped = landlock_sandbox::kernel_scopes().then_some(true);
            let all_of_it = std::iter::once(false).chain(scoped);
            all.extend(all_of_it.map(|scoped| Confinement::Landlock { scoped }));
        }
        Err(e) => skip(&e),
    }
    for by in all {
        identity.rule.by = by.clone();
        let script = "cat \"$1\"; echo looked";
        let out = run_script(&identity, script, &[at.as_ref()]);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("looked") && !text.contains("the key"),
            "{by:?}"
        );
    }
    // and the name is the right one: outside a confinement it is there
    assert_eq!(std::fs::read_to_string(at).unwrap(), "the key");
    drop(holder.stdin.take());
    holder.wait().unwrap();
}

#[test]
fn a_made_key_leaves_no_file_and_has_the_fingerprint_openssh_prints() {
    if !openssh() {
        return;
    }
    let w = world();
    assert!(w.private.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----") && w.private.len() < 2048);
    assert!(!locked(&w.private));
    // OpenSSH reads the public half out of it, and what the private one signs is the public one's
    let file = w.rig.outside.join("made");
    crate::plugins::write_atomic_private(&w.rig.outside, "made", w.private.as_bytes(), 0o600)
        .unwrap();
    let keygen = |args: &[&str], input: &str| {
        let mut cmd = std::process::Command::new("ssh-keygen");
        cmd.args(args).arg(&file);
        cmd.stdout(std::process::Stdio::piped());
        let text = Some(input.as_bytes().to_vec());
        w.exec.run_with(cmd, KEYGEN_LIMIT, text).unwrap().stdout
    };
    let public = &Known::read(&w.rig.root).unwrap().keys[&Slot::Made].public;
    assert_eq!(keygen(&["-y", "-P", "", "-f"], "").trim(), public);
    let signed = keygen(&["-Y", "sign", "-q", "-n", "test", "-f"], "a text");
    std::fs::write(&file, signed).unwrap();
    let checks = ["-Y", "check-novalidate", "-n", "test", "-s"];
    let good = keygen(&checks, "a text");
    assert!(good.contains(&public_fingerprint(public)), "{good}");
    assert_ne!(make_key().unwrap().1, *public, "each is a new one");
    // of every length, which decides how the secret part is filled up
    for comment in ["", "a", "writer", "a longer comment"] {
        let (private, public) = new_key(comment).unwrap();
        std::fs::write(&file, private.expose()).unwrap();
        assert_eq!(keygen(&["-y", "-P", "", "-f"], "").trim(), public.trim());
    }
    for (path, bytes, _) in super::super::host_rig::snapshot(&w.rig.data) {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert!(!text.contains("PRIVATE KEY"), "{path:?}");
    }
    // recorded from `ssh-keygen -l`
    let key = Key {
        public: format!("ssh-ed25519 {BLOB} writer-server"),
        repo: String::new(),
        opens_account: false,
    };
    let printed = "SHA256:jkb6fokQm6AEg00e6qkr+pbHI5N55P1X+Kh2tnAoYXw";
    assert_eq!(key.fingerprint(), printed);
}

#[test]
fn a_mounted_key_is_read_and_a_passphrase_refused() {
    if !openssh() {
        return;
    }
    let w = world();
    let root = &w.rig.root;
    let confined = w.exec.clone().with_agents_confined(true);
    let inspect = || inspect_mounted(&confined, root);
    assert_eq!(inspect().unwrap_err().line, "This server has no key file");
    mount(root, read_mounted(w.private.trim_end().as_bytes()));
    let public = Known::read(root).unwrap().keys[&Slot::Made].public.clone();
    assert_eq!(inspect().unwrap(), public);
    let file = w.rig.outside.join("locked");
    let made = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "correct horse", "-f"])
        .arg(&file)
        .status();
    assert!(made.unwrap().success());
    mount(root, read_mounted(std::fs::File::open(&file).unwrap()));
    assert_eq!(inspect().unwrap_err().kind, Kind::Passphrase);
    for bad in [
        &b""[..],
        b" \n",
        b"\xff\xfe",
        b"not a key\n",
        &[b'x'; MAX_KEY as usize + 1],
    ] {
        mount(root, read_mounted(bad));
        assert_eq!(inspect().unwrap_err().kind, Kind::KeyFile);
    }
    assert!(locked(
        "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n"
    ));
    assert!(!locked("-----BEGIN RSA PRIVATE KEY-----\nMII\n"));
}

/// The server was started again, with another file, or with agents that nothing confines.
#[test]
fn a_mounted_key_is_used_only_as_it_was_checked_and_beside_confined_agents() {
    if !openssh() {
        return;
    }
    let mut w = world();
    let open = w.exec.clone();
    w.exec = open.clone().with_agents_confined(true);
    let root = w.rig.root.clone();
    let given = |key: &str| mount(&root, read_mounted(key.as_bytes()));
    given(&w.private);
    Known::update(&root, |k| {
        let mut key = k.keys.remove(&Slot::Made).unwrap();
        // (the comment is no part of the key)
        key.public = key.public.replace("writer-server", "mine");
        k.keys.insert(Slot::Mounted, key);
        k.in_use = Some(Slot::Mounted);
    })
    .unwrap();
    w.over().push("main").unwrap();
    assert!(w.seen("held").starts_with("ssh-ed25519 "));
    w.handed_is_gone();
    let refused = |w: &World, line: &str| {
        let _ = std::fs::remove_file(w.rig.outside.join("args"));
        let err = w.over().fetch("main").unwrap_err();
        assert_eq!((err.kind, err.line.as_str()), (Kind::KeyFile, line));
        assert_eq!(w.seen("args"), "", "no ssh was started");
    };
    given(make_key().unwrap().0.expose());
    refused(&w, OTHER_KEY_FILE);
    given(&w.private);
    w.over().fetch("main").unwrap();
    w.exec = open;
    refused(&w, UNCONFINED);
    let none = inspect_mounted(&w.exec, &root).unwrap_err();
    assert_eq!(none.line, UNCONFINED);
}

#[test]
fn a_scan_is_read_as_data() {
    let rig = Rig::new();
    rig.init();
    let bin = rig.outside.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let url = RemoteUrl::for_server("ssh://git@forge.test:443/ada/notes.git").unwrap();
    let says = |body: &str| {
        write_program(
            &bin.join("ssh-keyscan"),
            &format!(
                "#!/bin/sh\necho \"$*\" > '{}/asked'\n{body}\n",
                rig.outside.display()
            ),
        );
        scan(&plain(&bin), &rig.root, &url)
    };
    let rsa = STANDARD.encode(b"\0\0\0\x07ssh-rsaxyz");
    let found = says(&format!(
        "echo '# forge.test:443 SSH-2.0-x'\necho '[forge.test]:443 ssh-rsa {rsa}'\necho '[forge.test]:443 ssh-ed25519 {BLOB}'\necho '[forge.test]:443 ssh-ed25519 {rsa}'\necho 'a b c d'\necho '@cert-authority * ssh-rsa {rsa}'\nexit 0"
    ))
    .unwrap();
    let asked = std::fs::read_to_string(rig.outside.join("asked")).unwrap();
    assert_eq!(asked.trim(), "-T 5 -p 443 forge.test");
    let names: Vec<_> = found.keys.iter().map(HostKey::algorithm).collect();
    assert_eq!(names, ["ED25519", "RSA"]);
    let err = says("exit 1").unwrap_err();
    assert_eq!(err.line, "forge.test did not answer on port 443");
    assert_eq!(err.kind, Kind::Offline);

    // exactly these are accepted, or none
    let mut known = Known {
        scanned: Some(found.clone()),
        ..Known::default()
    };
    let all: Vec<String> = found.keys.iter().map(HostKey::fingerprint).collect();
    for wrong in [
        vec![],
        vec![all[0].clone()],
        vec![all[0].clone(), "SHA256:x".into()],
    ] {
        assert_eq!(known.accept(&url, &wrong).unwrap_err().line, HOST_CHANGED);
        assert_eq!(known.accepted, None);
    }
    let elsewhere = RemoteUrl::for_server("git@forge.test:ada/notes.git").unwrap();
    assert!(known.accept(&elsewhere, &all).is_err(), "another port");
    known.accept(&url, &all).unwrap();
    assert!(known.host_accepted(&url) && !known.host_accepted(&elsewhere));
    known.scanned.as_mut().unwrap().keys.pop();
    assert!(known.host_accepted(&url), "one kind missed");
    known.scanned.as_mut().unwrap().keys[0].blob = rsa;
    assert!(!known.host_accepted(&url), "another key");
}

#[test]
fn a_forges_greeting_tells_an_account_from_a_repository() {
    if !openssh() {
        return;
    }
    let w = world();
    w.ssh("echo \"Hi ada/notes! You've successfully authenticated, but GitHub does not provide shell access.\" >&2; exit 1");
    let hi = w.exec.ssh_greeting(&w.rig.root, &w.url);
    assert_eq!(hi.as_deref(), Some("ada/notes"));
    assert!(w.seen("args").ends_with("-T\n-p\n2222\ngit@forge.test\n"));
    w.handed_is_gone();
}

/// Of a key that is a file: a name is not quoted for `ssh`.
#[test]
fn a_path_ssh_would_read_otherwise_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    for bad in ["a b", "a'b", "%h", "a\"b", "$x"] {
        let dir = tmp.path().join(bad);
        std::fs::create_dir(&dir).unwrap();
        assert!(Handed::in_folder(&dir, "x").is_err(), "{bad}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "{bad}");
    }
}

#[test]
fn a_failed_clone_keeps_the_key() {
    let rig = Rig::new();
    rig.init();
    let key = Key {
        public: "ssh-ed25519 A".into(),
        repo: "r".into(),
        opens_account: false,
    };
    let kept = Known::update(&rig.root, |k| {
        k.keys.insert(Slot::Made, key);
    })
    .unwrap();
    location::of(&rig.root).remove_private().unwrap();
    assert!(!rig.git_dir().exists());
    assert_eq!(Known::read(&rig.root).unwrap(), kept);
    // one that does not read is an error, not "nothing"
    let file = location::of(&rig.root).private().unwrap().join(FILE);
    std::fs::write(file, "{").unwrap();
    assert!(Known::read(&rig.root).is_err() && Known::update(&rig.root, |_| {}).is_err());
}
