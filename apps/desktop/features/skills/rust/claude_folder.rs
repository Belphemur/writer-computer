//! `.claude/skills` as links, for Claude Code run outside Writer (ADR 2026-12-02 Addendum (3)
//! point 3): decides what is wanted and keeps the folders of the vault and its projects at it.
//! The links themselves are `managed_skills::claude_folder` (Tauri-free, marker, never through a
//! link); this file owns *when* and *what*:
//!
//! - **what**: the skills of `.agents/skills` that are switched on and valid, per vault and per
//!   project (the same `handed()` rule a chat's plugin folder uses), only while the setting
//!   `workspace.claude-skills-folder` is on;
//! - **when**: the vault opened, the setting written (the page calls `skills_claude_folder_apply`,
//!   which reaches every open vault), and any change under `.agents/skills` (or the folder it
//!   links to) or to `.writer/skills.json` as the app's one file watcher reports it, coalesced on
//!   one thread with a longest wait;
//! - **off**: the setting off, or the feature stopped, removes what the marker says Writer made.
//!   With the setting off nothing is walked: only the vault and the folders this run linked, and
//!   the page's own apply, are looked at.
//!
//! One [`Queue`] holds the gate every refresh passes (so a stop is never overtaken by a queued
//! refresh), what the other parts ask of it (the links for git's ignore block, the paths to
//! watch, what waits for the user) and the sender of the thread. The ignore lines are not written
//! here: git asks for them (`git.ignore-lines`, `git/api.rs`) and writes them itself.

use crate::agent::skills;
use crate::managed_skills::claude_folder;
use crate::skills_state;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long changes are gathered before one refresh runs, and the longest a steady stream of
/// changes may hold it back.
const QUIET: Duration = Duration::from_millis(400);
const LONGEST: Duration = Duration::from_secs(5);

/// What a refresh found that needs the user.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    /// Folders (`.claude/skills`, `Project/.claude/skills`) that are a link to `.agents/skills`
    /// and wait for the user to confirm replacing them.
    pub replace: Vec<String>,
    /// Folders left as they are because Writer may not change them (a link elsewhere, a
    /// `.claude` that is a link).
    pub refused: Vec<String>,
    /// Skills not linked because something else is already at their name.
    pub skipped: u32,
}

/// Which way a refresh goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// What the setting says, read right now.
    Setting,
    /// Off whatever the setting says (the feature stopped).
    Off,
}

/// The vault and each project folder: the places that have an `.agents/skills`.
fn walk_bases(root: &Path) -> Vec<String> {
    let mut out = vec![String::new()];
    if let Ok(list) = crate::agent::project::list(root, true) {
        out.extend(
            list.into_iter()
                .map(|p| p.info.path.trim_matches('/').to_string())
                .filter(|p| !p.is_empty()),
        );
    }
    out
}

/// Per base, the names of the skills of its `.agents/skills` that are on and valid.
fn wanted(root: &Path, data_dir: &Path, bases: &[String]) -> BTreeMap<String, Vec<String>> {
    let projects: Vec<String> = bases.iter().filter(|b| !b.is_empty()).cloned().collect();
    let switches = skills_state::read_switches(root, Some(data_dir));
    let Ok(all) = skills::inventory(root, &projects, None, None, &switches) else {
        return BTreeMap::new();
    };
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for s in all.iter().filter(|s| s.handed()) {
        let base = match s.scope {
            "vault" => String::new(),
            "project" => s.project.clone().unwrap_or_default(),
            _ => continue,
        };
        out.entry(base).or_default().push(s.name.clone());
    }
    out
}

/// Where the folder of `base` is, as the page says it.
fn folder_label(base: &str) -> String {
    if base.is_empty() {
        skills::CLAUDE_DIR.to_string()
    } else {
        format!("{base}/{}", skills::CLAUDE_DIR)
    }
}

/// What one refresh of a vault left behind.
struct Done {
    pending: Pending,
    /// The vault-relative paths git is to keep out of sync (the links and the markers).
    lines: Vec<String>,
    /// Where `.agents/skills` really is when it is a link: changes there are changes of its skills.
    targets: Vec<PathBuf>,
    /// The bases that hold a marker after the pass.
    known: Vec<String>,
}

/// Brings the folders of the vault at `root` to what `want` says. `confirmed` are the folder
/// labels the user agreed to replace (a `.claude/skills` link to `.agents/skills`); any other such
/// link is left and named in the answer. `explicit` is a request (the page, a stop): it walks the
/// projects whatever the setting says; otherwise, with the setting off, only the vault and `known`
/// (the bases that held a marker at the last refresh; `None` before the first one, which walks
/// once) are looked at. A base that cannot be changed is logged (a class, never a path), named in the
/// answer, and the others go on.
fn refresh_vault(
    root: &Path,
    data_dir: &Path,
    want: Want,
    confirmed: &[String],
    explicit: bool,
    known: Option<&[String]>,
) -> Done {
    let on = want == Want::Setting && claude_folder::setting_on(data_dir);
    // with the setting off, a vault this run has not looked at yet is walked once, to find the
    // markers a past run left; after that only the vault and the folders known to hold one
    let bases: Vec<String> = match known {
        Some(known) if !on && !explicit => std::iter::once(String::new())
            .chain(known.iter().filter(|b| !b.is_empty()).cloned())
            .collect(),
        _ => walk_bases(root),
    };
    let wanted = if on {
        wanted(root, data_dir, &bases)
    } else {
        BTreeMap::new()
    };
    let mut done = Done {
        pending: Pending::default(),
        lines: Vec::new(),
        targets: Vec::new(),
        known: Vec::new(),
    };
    for base in &bases {
        let label = folder_label(base);
        let result = if on {
            let names = wanted.get(base).map(Vec::as_slice).unwrap_or(&[]);
            claude_folder::sync(root, base, names, confirmed.contains(&label))
        } else if explicit || claude_folder::has_marker(root, base) {
            claude_folder::clear(root, base)
        } else {
            continue;
        };
        match result {
            Ok(r) => {
                if r.pending_replace {
                    done.pending.replace.push(label);
                }
                done.pending.skipped += u32::try_from(r.skipped).unwrap_or(u32::MAX);
                // a folder with no marker (waiting for the user, or nothing linked) has nothing
                // to keep out of sync
                if on && claude_folder::has_marker(root, base) {
                    done.lines
                        .extend(claude_folder::ignore_paths(base, &r.linked));
                    done.known.push(base.clone());
                }
            }
            Err(e) => {
                log::warn!("claude skills folder: a folder was left as it is: {e}");
                done.pending.refused.push(label);
            }
        }
        if on {
            done.targets
                .extend(claude_folder::agents_target(root, base));
        }
    }
    done
}

/// The folders turning on would replace (a link to `.agents/skills`), for the confirmation.
fn plan(root: &Path) -> Vec<String> {
    walk_bases(root)
        .iter()
        .filter(|b| claude_folder::would_replace(root, b))
        .map(|b| folder_label(b))
        .collect()
}

/// Is `path` something whose change can change what is wanted in the vault `root`: a file below
/// an `.agents/skills`, below the folder one links to (`targets`), or `.writer/skills.json`?
pub fn is_relevant(root: &Path, path: &Path, targets: &[PathBuf]) -> bool {
    if targets.iter().any(|t| path.starts_with(t)) {
        return true;
    }
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    if rel == Path::new(skills_state::VAULT_FILE) {
        return true;
    }
    let agents: Vec<_> = Path::new(skills::AGENTS_DIR)
        .components()
        .map(|c| c.as_os_str())
        .collect();
    let parts: Vec<_> = rel.components().map(|c| c.as_os_str()).collect();
    parts.windows(agents.len()).any(|w| w == agents.as_slice())
}

/// What the rest of the app asks of the folders, per vault.
#[derive(Default)]
struct Shared {
    /// The links per vault, once a refresh has looked at it.
    lines: BTreeMap<PathBuf, Vec<String>>,
    /// Changes whenever any vault's lines do: what git compares to know it must write again.
    generation: u64,
    targets: BTreeMap<PathBuf, Vec<PathBuf>>,
    pending: BTreeMap<PathBuf, Pending>,
}

/// Never repeated in this process: a queue made anew when the feature starts again must not answer git
/// with a generation it wrote other lines for.
fn next_generation() -> u64 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// The gate every refresh passes, and what it remembers between them.
#[derive(Default)]
struct Gate {
    /// The bases that held a marker at the last refresh, per vault.
    known: BTreeMap<PathBuf, Vec<String>>,
}

/// The state of the folders, one per start of the feature: the sender of the refresh thread (set while
/// the feature runs), the gate and what is asked of them.
#[derive(Default)]
pub struct Queue {
    tx: Mutex<Option<Sender<PathBuf>>>,
    /// The feature is running: a refresh that passes the gate after a stop does nothing. Outside
    /// the gate, so that [`Self::close`] never waits for a refresh.
    live: AtomicBool,
    gate: Mutex<Gate>,
    shared: Mutex<Shared>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Queue {
    /// The feature started: refreshes run and `ask` reaches the thread at `tx`.
    pub fn start(&self, tx: Sender<PathBuf>) {
        self.live.store(true, Ordering::SeqCst);
        *lock(&self.tx) = Some(tx);
    }

    /// The feature ended, whichever way (the switch, a failure, the app's exit): no new refresh
    /// starts. Never waits, and the links stay.
    pub fn close(&self) {
        *lock(&self.tx) = None;
        self.live.store(false, Ordering::SeqCst);
    }

    /// The feature is switched off: no refresh runs after this returns (one running is waited
    /// for), and what Writer made in `roots` goes, whatever the setting says.
    pub fn stop(&self, roots: &[PathBuf], data_dir: &Path) {
        self.close();
        let mut gate = lock(&self.gate);
        for root in roots {
            let known = gate.known.remove(root);
            refresh_vault(root, data_dir, Want::Off, &[], true, known.as_deref());
        }
        *lock(&self.shared) = Shared::default();
    }

    /// Asks for a refresh of `root` (a no-op while the feature is off). Never blocks.
    pub fn ask(&self, root: &Path) {
        if let Some(tx) = lock(&self.tx).as_ref() {
            let _ = tx.send(root.to_path_buf());
        }
    }

    /// One refresh of `root`, through the gate; `None` when the feature is not running.
    pub fn refresh(
        &self,
        root: &Path,
        data_dir: &Path,
        confirmed: &[String],
        explicit: bool,
    ) -> Option<Pending> {
        let root = root.canonicalize().ok()?;
        let mut gate = lock(&self.gate);
        if !self.live.load(Ordering::SeqCst) {
            return None;
        }
        let known = gate.known.get(&root).cloned();
        let done = refresh_vault(
            &root,
            data_dir,
            Want::Setting,
            confirmed,
            explicit,
            known.as_deref(),
        );
        gate.known.insert(root.clone(), done.known);
        let mut shared = lock(&self.shared);
        if shared.lines.get(&root) != Some(&done.lines) {
            shared.generation = next_generation();
        }
        shared.lines.insert(root.clone(), done.lines);
        shared.targets.insert(root.clone(), done.targets);
        shared.pending.insert(root, done.pending.clone());
        Some(done.pending)
    }

    /// What the page shows for `root`: what waits for the user (the last refresh's, and what
    /// turning on would replace now) and what was refused or skipped.
    pub fn status(&self, root: &Path) -> Pending {
        let Ok(root) = root.canonicalize() else {
            return Pending::default();
        };
        let mut p = lock(&self.shared)
            .pending
            .get(&root)
            .cloned()
            .unwrap_or_default();
        for label in plan(&root) {
            if !p.replace.contains(&label) {
                p.replace.push(label);
            }
        }
        p
    }

    /// The links in `root` git is to keep out of sync (`git.ignore-lines`) and their generation;
    /// `None` until a refresh has looked at the vault, or while one is running (the gate is busy):
    /// what it answers is the result of a refresh that finished, never one half way, and it never
    /// waits.
    pub fn ignore_lines(&self, root: &Path) -> Option<(Vec<String>, u64)> {
        // a refresh in flight: not an answer yet, git asks again on its next pass (it never waits)
        let _gate = match self.gate.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        let shared = lock(&self.shared);
        let lines = shared.lines.get(root)?.clone();
        Some((lines, shared.generation))
    }

    /// Does a change at `path` in the vault `root` matter to the folders?
    pub fn relevant(&self, root: &Path, path: &Path) -> bool {
        let shared = lock(&self.shared);
        let targets = shared.targets.get(root).map(Vec::as_slice).unwrap_or(&[]);
        is_relevant(root, path, targets)
    }
}

/// The body of the refresh thread: gather the vaults asked for until it is quiet (or has waited
/// [`LONGEST`]), then `run` each once. Ends when every sender is dropped or `cancelled`.
pub fn work(rx: Receiver<PathBuf>, cancelled: impl Fn() -> bool, run: impl Fn(&Path)) {
    work_with(rx, QUIET, LONGEST, cancelled, run);
}

fn work_with(
    rx: Receiver<PathBuf>,
    quiet: Duration,
    longest: Duration,
    cancelled: impl Fn() -> bool,
    run: impl Fn(&Path),
) {
    let mut pending: BTreeSet<PathBuf> = BTreeSet::new();
    let mut since: Option<Instant> = None;
    loop {
        let due = match rx.recv_timeout(quiet) {
            Ok(root) => {
                pending.insert(root);
                let first = *since.get_or_insert_with(Instant::now);
                first.elapsed() >= longest
            }
            Err(RecvTimeoutError::Timeout) => true,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if cancelled() {
            break;
        }
        if due && !pending.is_empty() {
            since = None;
            for root in std::mem::take(&mut pending) {
                run(&root);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn vault() -> (tempfile::TempDir, PathBuf, tempfile::TempDir) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let d = tempfile::tempdir().unwrap();
        (t, root, d)
    }

    fn started() -> (Queue, Receiver<PathBuf>) {
        let q = Queue::default();
        let (tx, rx) = std::sync::mpsc::channel();
        q.start(tx);
        (q, rx)
    }

    fn skill(root: &Path, base: &str, name: &str, valid: bool) {
        let d = root.join(base).join(".agents/skills").join(name);
        fs::create_dir_all(&d).unwrap();
        let desc = if valid { "does a thing" } else { "" };
        fs::write(
            d.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\nbody\n"),
        )
        .unwrap();
    }

    fn set(data: &Path, on: bool) {
        fs::write(
            data.join("config"),
            format!("{} = {on}\n", claude_folder::SETTING_KEY),
        )
        .unwrap();
    }

    fn linked(root: &Path, base: &str) -> Vec<String> {
        let dir = root.join(base).join(".claude/skills");
        let mut v: Vec<String> = fs::read_dir(dir)
            .map(|r| {
                r.flatten()
                    .filter(|e| {
                        e.path()
                            .symlink_metadata()
                            .unwrap()
                            .file_type()
                            .is_symlink()
                    })
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn with_the_setting_on_the_folder_holds_links_to_exactly_the_skills_that_are_on_and_valid() {
        let (_t, root, d) = vault();
        let (q, _rx) = started();
        skill(&root, "", "alpha", true);
        skill(&root, "", "beta", true);
        skill(&root, "", "broken", false);
        let go = || q.refresh(&root, d.path(), &[], false).unwrap();
        // the setting is off by default: nothing is made
        go();
        assert!(!root.join(".claude").exists());
        set(d.path(), true);
        go();
        assert_eq!(linked(&root, ""), ["alpha", "beta"]);
        // a switch off follows
        skills_state::set_vault(&root, ".agents/skills/beta", false).unwrap();
        go();
        assert_eq!(linked(&root, ""), ["alpha"]);
        // so does a delete
        fs::remove_dir_all(root.join(".agents/skills/alpha")).unwrap();
        go();
        assert!(linked(&root, "").is_empty());
        // off: what Writer made goes
        skills_state::set_vault(&root, ".agents/skills/beta", true).unwrap();
        go();
        assert_eq!(linked(&root, ""), ["beta"]);
        set(d.path(), false);
        go();
        assert!(!root.join(".claude").exists());
        // the skills stay where they were
        assert!(root.join(".agents/skills/beta/SKILL.md").is_file());
    }

    #[test]
    fn a_stop_clears_whatever_the_setting_says_and_is_not_overtaken_by_a_queued_refresh() {
        let (_t, root, d) = vault();
        let (q, rx) = started();
        skill(&root, "", "alpha", true);
        set(d.path(), true);
        q.ask(&root);
        q.refresh(&root, d.path(), &[], false).unwrap();
        assert_eq!(linked(&root, ""), ["alpha"]);
        // a refresh is queued, then the feature stops, then the thread gets to it
        q.ask(&root);
        q.stop(std::slice::from_ref(&root), d.path());
        assert!(!root.join(".claude").exists());
        while let Ok(r) = rx.try_recv() {
            assert!(q.refresh(&r, d.path(), &[], false).is_none());
        }
        assert!(
            !root.join(".claude").exists(),
            "the queued refresh made links again"
        );
        // and nothing is asked of it any more
        assert!(q.ignore_lines(&root).is_none());
        q.ask(&root);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_whole_folder_link_waits_for_the_one_confirmed_label_and_is_replaced_then() {
        let (_t, root, d) = vault();
        let (q, _rx) = started();
        skill(&root, "", "alpha", true);
        skill(&root, "", "beta", true);
        skills_state::set_vault(&root, ".agents/skills/beta", false).unwrap();
        fs::create_dir_all(root.join(".claude")).unwrap();
        std::os::unix::fs::symlink("../.agents/skills", root.join(".claude/skills")).unwrap();
        assert_eq!(q.status(&root).replace, [".claude/skills"]);
        set(d.path(), true);
        let p = q.refresh(&root, d.path(), &[], false).unwrap();
        assert_eq!(p.replace, [".claude/skills"]);
        assert!(root
            .join(".claude/skills")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
        // another folder's label does not confirm this one
        let p = q
            .refresh(&root, d.path(), &["P/.claude/skills".into()], true)
            .unwrap();
        assert_eq!(p.replace, [".claude/skills"]);
        let p = q
            .refresh(&root, d.path(), &[".claude/skills".into()], true)
            .unwrap();
        assert!(p.replace.is_empty());
        assert_eq!(linked(&root, ""), ["alpha"]);
        assert!(q.status(&root).replace.is_empty());
        for n in ["alpha", "beta"] {
            assert!(root
                .join(".agents/skills")
                .join(n)
                .join("SKILL.md")
                .is_file());
        }
    }

    #[test]
    fn two_open_vaults_are_each_refreshed_and_each_keeps_its_own_pending() {
        let (_t, a, d) = vault();
        let (_t2, b, _d2) = vault();
        let (q, _rx) = started();
        skill(&a, "", "one", true);
        skill(&b, "", "two", true);
        fs::create_dir_all(b.join(".claude")).unwrap();
        std::os::unix::fs::symlink("../.agents/skills", b.join(".claude/skills")).unwrap();
        set(d.path(), true);
        for root in [&a, &b] {
            q.refresh(root, d.path(), &[], true).unwrap();
        }
        assert_eq!(linked(&a, ""), ["one"]);
        assert!(q.status(&a).replace.is_empty());
        assert_eq!(q.status(&b).replace, [".claude/skills"]);
        // each vault's lines are its own
        assert!(q
            .ignore_lines(&a)
            .unwrap()
            .0
            .iter()
            .any(|l| l == ".claude/skills/one"));
        assert!(q.ignore_lines(&b).unwrap().0.is_empty());
    }

    #[test]
    fn a_refused_folder_and_skipped_skills_are_reported() {
        let (_t, root, d) = vault();
        let (q, _rx) = started();
        skill(&root, "", "a", true);
        skill(&root, "", "b", true);
        set(d.path(), true);
        fs::create_dir_all(root.join(".claude/skills/a")).unwrap();
        let p = q.refresh(&root, d.path(), &[], false).unwrap();
        assert_eq!((p.skipped, p.refused.len()), (1, 0));
        assert_eq!(linked(&root, ""), ["b"]);
        // a `.claude` that is a link is refused, and said so
        let (_t2, r2, _d) = vault();
        skill(&r2, "", "a", true);
        fs::create_dir_all(r2.join("Elsewhere")).unwrap();
        std::os::unix::fs::symlink("Elsewhere", r2.join(".claude")).unwrap();
        let p = q.refresh(&r2, d.path(), &[], false).unwrap();
        assert_eq!(p.refused, [".claude/skills"]);
        assert!(fs::read_dir(r2.join("Elsewhere")).unwrap().next().is_none());
    }

    #[test]
    fn with_the_setting_off_nothing_is_walked_and_only_a_marked_base_is_cleared() {
        let (_t, root, d) = vault();
        let (q, _rx) = started();
        // a project: a folder with a project.md
        fs::create_dir_all(root.join("P")).unwrap();
        fs::write(
            root.join("P/project.md"),
            "---\ncopilot-project-id: p1\n---\n",
        )
        .unwrap();
        skill(&root, "P", "x", true);
        set(d.path(), true);
        q.refresh(&root, d.path(), &[], false).unwrap();
        assert_eq!(linked(&root, "P"), ["x"]);
        // off, by the watcher's way (not explicit): the project is cleared because this run
        // linked it
        set(d.path(), false);
        q.refresh(&root, d.path(), &[], false).unwrap();
        assert!(!root.join("P/.claude").exists());
        // a vault this run has not looked at yet is walked once: a marker a past run left goes
        set(d.path(), true);
        q.refresh(&root, d.path(), &[], false).unwrap();
        q.gate.lock().unwrap().known.clear();
        set(d.path(), false);
        q.refresh(&root, d.path(), &[], false).unwrap();
        assert!(
            !root.join("P/.claude").exists(),
            "the first pass walks once"
        );
        // after that a marker nobody here knows of is left by a non-explicit pass: no walk
        claude_folder::sync(&root, "P", &["x".to_string()], false).unwrap();
        q.refresh(&root, d.path(), &[], false).unwrap();
        assert_eq!(linked(&root, "P"), ["x"]);
        // the page's own request walks and clears it
        q.refresh(&root, d.path(), &[], true).unwrap();
        assert!(!root.join("P/.claude").exists());
    }

    #[test]
    fn the_links_are_not_written_to_gitignore_here() {
        // git asks for the lines and writes them itself; this side never touches the file
        let (_t, root, d) = vault();
        let (q, _rx) = started();
        fs::create_dir(root.join(".git")).unwrap();
        fs::write(root.join(".gitignore"), "mine\n").unwrap();
        skill(&root, "", "alpha", true);
        set(d.path(), true);
        q.refresh(&root, d.path(), &[], false).unwrap();
        assert_eq!(
            fs::read_to_string(root.join(".gitignore")).unwrap(),
            "mine\n"
        );
        let (lines, generation) = q.ignore_lines(&root).unwrap();
        assert_eq!(
            lines,
            [".claude/skills/alpha", ".claude/skills/.writer-managed"]
        );
        // the generation moves when the lines do, and only then
        q.refresh(&root, d.path(), &[], false).unwrap();
        assert_eq!(q.ignore_lines(&root).unwrap().1, generation);
        skill(&root, "", "beta", true);
        q.refresh(&root, d.path(), &[], false).unwrap();
        assert!(q.ignore_lines(&root).unwrap().1 > generation);
    }

    #[test]
    fn the_generation_survives_a_restart_and_a_busy_gate_is_no_answer() {
        let (_t, root, d) = vault();
        let (q, _rx) = started();
        skill(&root, "", "alpha", true);
        set(d.path(), true);
        q.refresh(&root, d.path(), &[], false).unwrap();
        let (_, before) = q.ignore_lines(&root).unwrap();
        q.stop(std::slice::from_ref(&root), d.path());
        let (tx, _rx2) = std::sync::mpsc::channel();
        q.start(tx);
        assert!(
            q.ignore_lines(&root).is_none(),
            "nothing yet after a restart"
        );
        skill(&root, "", "beta", true);
        q.refresh(&root, d.path(), &[], false).unwrap();
        let (lines, after) = q.ignore_lines(&root).unwrap();
        assert!(lines.iter().any(|l| l.ends_with("beta")));
        assert!(
            after > before,
            "another set of lines never repeats a generation"
        );
        // a refresh in flight holds the gate: no answer, and no wait
        let _busy = q.gate.lock().unwrap();
        assert!(q.ignore_lines(&root).is_none());
    }

    #[test]
    fn a_vault_no_refresh_has_looked_at_has_no_answer_yet() {
        let (_t, root, _d) = vault();
        let (q, _rx) = started();
        assert!(q.ignore_lines(&root).is_none());
    }

    #[test]
    fn a_change_matters_under_agents_skills_its_real_folder_or_the_switch_file() {
        let root = Path::new("/v");
        let none: &[PathBuf] = &[];
        assert!(is_relevant(
            root,
            Path::new("/v/.agents/skills/a/SKILL.md"),
            none
        ));
        assert!(is_relevant(root, Path::new("/v/P/.agents/skills/a"), none));
        assert!(is_relevant(root, Path::new("/v/.writer/skills.json"), none));
        assert!(!is_relevant(root, Path::new("/v/.claude/skills/a"), none));
        assert!(!is_relevant(root, Path::new("/v/notes/skills/a.md"), none));
        assert!(!is_relevant(
            root,
            Path::new("/elsewhere/.agents/skills/a"),
            none
        ));
        // `.agents/skills` linked to a folder: the watcher reports the folder
        let targets = [PathBuf::from("/v/Store/skills")];
        assert!(is_relevant(
            root,
            Path::new("/v/Store/skills/a/SKILL.md"),
            &targets
        ));
        assert!(!is_relevant(root, Path::new("/v/Store/other/a"), &targets));
    }

    #[test]
    fn a_linked_agents_folder_is_watched_where_it_really_is() {
        let (_t, root, d) = vault();
        let (q, _rx) = started();
        fs::create_dir_all(root.join("Store/skills/x")).unwrap();
        fs::write(
            root.join("Store/skills/x/SKILL.md"),
            "---\nname: x\ndescription: does a thing\n---\n",
        )
        .unwrap();
        fs::create_dir_all(root.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", root.join(".agents/skills")).unwrap();
        set(d.path(), true);
        q.refresh(&root, d.path(), &[], false).unwrap();
        assert!(q.relevant(&root, &root.join("Store/skills/x/SKILL.md")));
        assert!(!q.relevant(&root, &root.join("Store/notes.md")));
    }

    #[test]
    fn the_thread_runs_each_vault_once_when_it_is_quiet() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex as M};
        let (tx, rx) = std::sync::mpsc::channel();
        let ran: Arc<M<Vec<PathBuf>>> = Arc::default();
        let sink = Arc::clone(&ran);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            work_with(
                rx,
                Duration::from_millis(50),
                Duration::from_secs(5),
                move || flag.load(Ordering::SeqCst),
                move |r| sink.lock().unwrap().push(r.to_path_buf()),
            )
        });
        for r in ["/a", "/a", "/b", "/a"] {
            tx.send(PathBuf::from(r)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(400));
        stop.store(true, Ordering::SeqCst);
        drop(tx);
        thread.join().unwrap();
        assert_eq!(
            *ran.lock().unwrap(),
            [PathBuf::from("/a"), PathBuf::from("/b")]
        );
    }

    #[test]
    fn a_steady_stream_of_changes_is_run_at_the_longest_wait() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex as M};
        let (tx, rx) = std::sync::mpsc::channel();
        let ran: Arc<M<usize>> = Arc::default();
        let count = Arc::clone(&ran);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            // the quiet gap is never reached: changes come faster than it
            work_with(
                rx,
                Duration::from_millis(300),
                Duration::from_millis(400),
                move || flag.load(Ordering::SeqCst),
                move |_| *count.lock().unwrap() += 1,
            )
        });
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1500) {
            tx.send(PathBuf::from("/a")).unwrap();
            std::thread::sleep(Duration::from_millis(50));
        }
        let during = *ran.lock().unwrap();
        stop.store(true, Ordering::SeqCst);
        drop(tx);
        thread.join().unwrap();
        assert!(during >= 2, "ran {during} times while changes kept coming");
    }
}
