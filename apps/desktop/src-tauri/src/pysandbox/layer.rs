//! The vault as a copy-on-write layer (ADR 2026-12-10, 3b): a run that names vault paths sees them
//! writable, with no file or size limit and no copy of the data. Its changes land in a private layer;
//! afterwards the changes inside the paths the user approved for writing go through copy-back
//! ([`super::writeback`]) and every other change is discarded and reported.
//!
//! macOS on APFS: each named path is cloned (`clonefile`, blocks shared until written) into the
//! run's `vault/`. Linux with bubblewrap overlay support: an overlay whose upper folder is the layer.
//! Anywhere else (Landlock, no overlay, no APFS, a single named file under bubblewrap) the caller
//! keeps the read-only mounts and stages only the written paths, as before.

use super::policy::{Layer, Overlay, Sandbox};
use super::stage::{self, LayerDir, Mount, Work, WriteGrant};
use super::writeback::{self, Baseline, LayerChanges, MetaTree, Source, WriteReport};
use super::Error;
use std::path::{Path, PathBuf};

/// The layer a run can use, given what it names: what the sandbox offers, minus what it cannot do
/// (the overlay is for folders; a named file or a folder to be created uses the mounts).
pub fn possible(offered: Layer, mounts: &[Mount], writes: &[WriteGrant]) -> Layer {
    match offered {
        Layer::Overlay if mounts.iter().any(|m| m.file) || writes.iter().any(|w| !w.dir) => {
            Layer::Mounts
        }
        other => other,
    }
}

/// A skill run's own part of the copy-back: the vault path of the skill's folder (named by the app
/// from the skill it resolved, never by the script), the staged folder taken out of the run's
/// reach, what the run changed there (`skill::skill_changes`) and what the real files were when the
/// run began (`skill::skill_start`).
pub struct SkillWriteBack {
    pub view: String,
    /// The vault path of the folder `view` really is (`skill::real_view`): the same unless the
    /// skills folder is a link, where the data changes are written at this path, with no link on
    /// the way, and `start` is keyed by it.
    pub real: String,
    pub dir: PathBuf,
    pub changes: super::skill::SkillChanges,
    pub start: MetaTree,
    /// The real skill folder's identity as the run began: the copy-back checks it again, at `view`
    /// and at `real`, right before writing any data change (`writeback::RunningSkill::still_there`).
    pub identity: Option<super::skill::SkillIdentity>,
}

impl SkillWriteBack {
    /// The skill as the copy-back's last checks see it (its vault path, its real folder, its
    /// identity): one shape for the checks before the keep card, after a yes and before each write.
    pub fn running(&self) -> writeback::RunningSkill<'_> {
        writeback::RunningSkill {
            view: &self.view,
            own: &self.real,
            identity: self.identity.as_ref(),
        }
    }

    /// The two vault folders this run may write: the skill's `references/` and `assets/`.
    fn open(&self) -> Vec<String> {
        crate::skills_run::WRITABLE_DATA
            .iter()
            .map(|d| format!("{}/{d}", self.real))
            .collect()
    }

    /// A change the run made under `view`, at the real folder's path.
    fn at_real(&self, rel: &str) -> String {
        match rel.strip_prefix(&self.view) {
            Some(r) if r.starts_with('/') => format!("{}{r}", self.real),
            _ => rel.to_string(),
        }
    }

    /// A vault path of the skill's writable folders: where its new bytes are (the taken folder,
    /// the skill-relative path).
    fn inside<'a>(&'a self, rel: &'a str) -> Option<(&'a Path, &'a str)> {
        let r = rel.strip_prefix(&self.real)?.strip_prefix('/')?;
        crate::skills_run::in_writable_data(r).then_some((self.dir.as_path(), r))
    }
}

/// A started layer: what to compare after the run.
pub enum Active {
    /// The clone, or the fallback's staged copies: the tree as it was when the run began, and what
    /// the vault held of each file it copied. `identity` is the folder's device and inode when the
    /// run began: copy-back refuses a folder that is not that one (the script could have swapped it
    /// for a link), then moves it out of the run's writable folder into `dir` before reading it.
    Tree {
        baseline: Baseline,
        start: MetaTree,
        identity: (u64, u64),
        dir: LayerDir,
    },
    Overlay {
        /// (vault folder it is shown at, its upper folder)
        uppers: Vec<(String, PathBuf)>,
        start: MetaTree,
        _dir: LayerDir,
    },
}

/// A started layer, or why there is none here (for the answer: the real cause).
pub type Started = Result<(Active, Vec<Overlay>), String>;

/// The paths a layer holds: what the run reads and what it may write.
fn named(mounts: &[Mount], writes: &[WriteGrant]) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = mounts.iter().map(|m| (m.rel.clone(), !m.file)).collect();
    for w in writes {
        if !out.iter().any(|(r, _)| *r == w.rel) {
            out.push((w.rel.clone(), w.dir));
        }
    }
    out
}

/// Makes the layer `layer` of the vault `root` for the run `work`. `Ok(Err(cause))` when the machine
/// cannot (a clone across volumes or on a file system without them, an overlay that does not mount
/// over these very folders): nothing is left behind and the caller uses the mounts. The overlays are
/// what the policy must carry (bubblewrap).
#[allow(clippy::too_many_arguments)] // the run's flat context, one line each
pub fn start(
    layer: Layer,
    sandbox: &dyn Sandbox,
    root: &Path,
    work: &Work,
    layers_base: &Path,
    mounts: &[Mount],
    writes: &[WriteGrant],
    linked: &super::skill::LinkedSkills,
) -> Result<Started, Error> {
    match layer {
        Layer::Mounts => Ok(Err("this machine has no copy-on-write layer".into())),
        Layer::Clone => {
            let vault = work.vault();
            match stage::clone_layer(root, &vault, &named(mounts, writes), linked) {
                Ok((start, baseline)) => Ok(Ok((
                    Active::tree(baseline, start, work, layers_base)?,
                    Vec::new(),
                ))),
                Err(e) => {
                    stage::empty_dir(&vault)?;
                    Ok(Err(format!("the clone failed: {e}")))
                }
            }
        }
        Layer::Overlay => {
            // the folders to show: nested ones are inside the first; `""` is the whole vault
            let mut dirs: Vec<String> = named(mounts, writes).into_iter().map(|(r, _)| r).collect();
            dirs.sort();
            dirs.dedup();
            let all = dirs.clone();
            dirs.retain(|d| {
                !all.iter().any(|o| {
                    o != d
                        && (o.is_empty()
                            || d.strip_prefix(o.as_str())
                                .is_some_and(|r| r.starts_with('/')))
                })
            });
            // a folder the vault does not have yet cannot be a lower layer
            if dirs.iter().any(|d| !root.join(d).is_dir()) {
                return Ok(Err("a folder to show is not in the vault".into()));
            }
            let inputs: Vec<String> = dirs
                .iter()
                .map(|d| if d.is_empty() { "/".into() } else { d.clone() })
                .collect();
            let shown = match stage::mounts_in(root, &inputs, linked) {
                Ok(shown) => shown,
                // a vault that cannot be looked through for what it hides cannot be shown: the run
                // is read-only, with the cause, like a layer that could not be made
                Err(e) => return Ok(Err(writeback::unscanned(&e.to_string()))),
            };
            let id = work.dir.file_name().unwrap_or_default();
            let layer_dir = LayerDir::create(layers_base, id)?;
            let (mut overlays, mut uppers) = (Vec::new(), Vec::new());
            let mut start = MetaTree::new();
            for (n, m) in shown.iter().enumerate() {
                let (upper, wd) = layer_dir.pair(n)?;
                let dest = work.vault().join(&m.rel);
                std::fs::create_dir_all(&dest).map_err(Error::from)?;
                let overlay = Overlay {
                    lower: m.real.clone(),
                    upper: upper.clone(),
                    work: wd,
                    dest,
                    hidden: m.hidden.clone(),
                    shown: Vec::new(),
                };
                // the mount is tried over these very folders: a file system that cannot be a lower
                // or upper layer is found here, not in the run
                if !sandbox.overlay_usable(&overlay) {
                    stage::empty_dir(&work.vault())?;
                    return Ok(Err("an overlay would not mount over this vault".into()));
                }
                writeback::walk(&m.real, &mut |rel, path, meta| {
                    let full = if m.rel.is_empty() {
                        rel
                    } else {
                        format!("{}/{rel}", m.rel)
                    };
                    if meta.is_file() {
                        if writeback::shown(&full) {
                            if let Ok(t) = writeback::meta_of(path) {
                                start.insert(full, t);
                            }
                        }
                        false
                    } else {
                        meta.is_dir() && writeback::shown(&full)
                    }
                })?;
                uppers.push((m.rel.clone(), upper));
                overlays.push(overlay);
            }
            Ok(Ok((
                Active::Overlay {
                    uppers,
                    start,
                    _dir: layer_dir,
                },
                overlays,
            )))
        }
    }
}

/// What a run with a staged root (`Request::staged_root`, ADR 2026-12-16) left in it: read back
/// by the one tree comparison ([`writeback::tree_changes`] over the folder taken out of the run's
/// reach) and the one no-link open ([`writeback::open_source`]). Nothing here is judged as a skill
/// file: the caller's plan does that.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RootChanges {
    /// Files made or changed, with their bytes as read.
    pub changed: Vec<(String, Vec<u8>)>,
    /// Files of the staged tree that are gone.
    pub deleted: Vec<String>,
    /// What cannot be taken, with why: a link, a special file, a hard link, a file replaced by
    /// something else.
    pub refused: Vec<(String, String)>,
    /// Over the caps the run was given ([`super::StagedRoot::caps`]): why nothing of the run is
    /// taken.
    pub over: Option<String>,
}

/// A run's folder that is no longer the one it was given (a link or another folder in its place).
const REPLACED_COPY: &str = "the run replaced its copy of the vault";

/// A run's folder holding more entries than its read-back may look at.
const TOO_MANY_ENTRIES: &str = "too many entries";

/// A pipe, a socket or a device in a staged root: in no baseline, so looked for on its own.
const SPECIAL: &str = "a special file";
/// A file with another name elsewhere: what it holds is not only the run's.
const HARD_LINK: &str = "a hard link";

impl Active {
    /// A tree layer (the clone, or the fallback's staged copies and links) over the run's `vault/`:
    /// its identity is taken now, before the script can touch it.
    pub fn tree(
        baseline: Baseline,
        start: MetaTree,
        work: &Work,
        layers_base: &Path,
    ) -> Result<Active, Error> {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(work.vault()).map_err(Error::from)?;
        let id = work.dir.file_name().unwrap_or_default();
        Ok(Active::Tree {
            baseline,
            start,
            identity: (m.dev(), m.ino()),
            dir: LayerDir::create(layers_base, id)?,
        })
    }

    /// Shows a skill run's staged folder ([`Work::staged_skill`]) at the skill's vault path `rel`,
    /// read-only, the one exception to what the vault view hides (ADR 2026-12-12 addendum
    /// 2026-12-15, point 2): in an overlay, a read-only bind over the empty folder that hides it
    /// (bubblewrap); in a tree layer, a link to the staged folder, which copy-back takes as part of
    /// the tree as it began ([`stage::link_skill_view`]). Never the real skill folder. `false`
    /// when it cannot be shown for this run (a folder on the way is a link of the fallback).
    pub fn show_skill(
        &mut self,
        overlays: &mut [Overlay],
        work: &Work,
        rel: &str,
        data_writable: bool,
    ) -> Result<bool, Error> {
        if !stage::plain_staged(rel) {
            return Ok(false);
        }
        match self {
            Active::Overlay { .. } => {
                let at = work.vault().join(rel);
                // the deepest overlay the path is in: its mounts come after the ones above it
                let Some(o) = overlays
                    .iter_mut()
                    .filter(|o| at.starts_with(&o.dest))
                    .max_by_key(|o| o.dest.as_os_str().len())
                else {
                    return Ok(false);
                };
                // only inside a hidden folder the overlay covers with an empty tmpfs: a bind can
                // make its mount point there, and nothing else the tmpfs hides shows. A hidden
                // entry that is a file or a link (`/dev/null` over it) cannot hold one
                let in_hidden_folder = o
                    .hidden
                    .iter()
                    .any(|h| h.dir && o.hidden_at(h).is_some_and(|h_at| at.starts_with(h_at)));
                if !in_hidden_folder {
                    return Ok(false);
                }
                // read-only whole, then the two folders the run may change read and write (they are
                // the staged folder's own, so a write through either path is one change)
                o.shown.push((work.staged_skill(), at.clone(), false));
                let writable: &[&str] = if data_writable {
                    crate::skills_run::WRITABLE_DATA
                } else {
                    &[]
                };
                for d in writable {
                    let from = work.staged_skill().join(d);
                    if from.is_dir() {
                        o.shown.push((from, at.join(d), true));
                    }
                }
                Ok(true)
            }
            Active::Tree { baseline, .. } => {
                let shown = stage::link_skill_view(work, rel)?;
                if shown {
                    baseline.links.insert(rel.to_string());
                }
                Ok(shown)
            }
        }
    }

    /// After a run that ended by itself: what the layer changed, applied everywhere `grants` covers
    /// and the rest discarded, as the report for the agent (`writeback::finish`). With `apply` false
    /// (nobody to record the changes for Undo) nothing is applied and the answer says so.
    ///
    /// `skill`: a skill run with a vault path. What the layer changed at that path is never the
    /// skill's (its folder there is the staged one: a script that replaced it wrote nothing of the
    /// skill) and is returned, skill-relative, for the read-only note; the changes of the skill's
    /// `references/` and `assets/` join the same copy-back, from the taken staged folder, with
    /// exactly those two folders open in the protected `.agents/skills` (ADR 2026-12-12 addendum,
    /// decided with the maintainer).
    #[allow(clippy::too_many_arguments)] // the copy-back's flat context, one line each
    pub fn finish(
        &self,
        root: &Path,
        work: &Work,
        grants: &[WriteGrant],
        apply: bool,
        will_write: &dyn Fn(&[String]) -> Vec<String>,
        leaks: &dyn Fn(&[u8]) -> bool,
        skill: Option<&SkillWriteBack>,
        linked: &super::skill::LinkedSkills,
    ) -> (WriteReport, Vec<String>) {
        let ((mut changes, mut refused), source, start) = match self.changes(work, None) {
            Ok(c) => c,
            Err(Error::BadFile(why)) => {
                return (
                    WriteReport::nothing(format!(
                        "The run's changes were not read: {why}. Nothing was written to the vault."
                    )),
                    Vec::new(),
                )
            }
            Err(_) => return (
                WriteReport::nothing(
                    "The run's changes could not be read back: nothing was written to the vault.",
                ),
                Vec::new(),
            ),
        };
        let mut at_view = Vec::new();
        if let Some(sk) = skill {
            // the skill's folder in the layer, under either of its vault paths, is never the skill's
            let mut under = |rel: &str| {
                let at = [&sk.view, &sk.real].into_iter().find_map(|v| {
                    (rel == v.as_str())
                        .then_some("")
                        .or_else(|| rel.strip_prefix(v.as_str())?.strip_prefix('/'))
                });
                if let Some(r) = at {
                    at_view.push(r.to_string());
                }
                at.is_none()
            };
            changes.retain(|(rel, _)| under(rel));
            refused.retain(|(rel, _)| under(rel));
            changes.extend(sk.changes.apply.iter().map(|(r, k)| (sk.at_real(r), *k)));
            refused.extend(
                sk.changes
                    .refused
                    .iter()
                    .map(|(r, w)| (sk.at_real(r), w.clone())),
            );
        }
        if !apply {
            let n = changes.len();
            return (
                if n == 0 {
                    WriteReport::default()
                } else {
                    WriteReport::nothing(writeback::no_record(n))
                },
                at_view,
            );
        }
        let open: Vec<String> = skill.map(|s| s.open()).unwrap_or_default();
        let mut all_grants = grants.to_vec();
        all_grants.extend(open.iter().map(|o| WriteGrant::new(o.clone(), true)));
        let source = |rel: &str| match skill.and_then(|s| s.inside(rel)) {
            Some((dir, r)) => (dir.to_path_buf(), r.to_string()),
            None => source(rel),
        };
        let start = |rel: &str| match skill {
            Some(s) if s.inside(rel).is_some() => s.start.get(rel).copied(),
            _ => start.get(rel).copied(),
        };
        let report = writeback::finish_open(
            root,
            &source,
            &all_grants,
            (changes, refused),
            &start,
            will_write,
            leaks,
            &open,
            linked,
            skill.map(SkillWriteBack::running),
        );
        (report, at_view)
    }

    /// [`RootChanges`] of a tree layer whose folder is the run's staged root: the folder checked,
    /// moved out of the run's reach and compared with how it began, then each made or changed
    /// file measured and read through no link by the copy-back's own steps, within `caps`
    /// ([`writeback::measured`]).
    pub fn root_changes(&self, work: &Work, caps: &writeback::Caps) -> Result<RootChanges, Error> {
        use std::os::unix::fs::MetadataExt;
        // what the walks may look at before anything is compared: the staged tree (its files, links
        // and folders) and room for the most the caps let the run add, each file at the deepest
        // path they allow
        let entries = match self {
            Active::Tree { baseline, .. } => baseline
                .entries()
                .saturating_add(caps.files.saturating_mul(caps.path_entries)),
            _ => 0,
        };
        // the same check, said of what this run was given
        let found = match self.changes(work, Some(entries)) {
            Err(Error::BadFile(why)) if why == REPLACED_COPY => {
                Err(Error::BadFile("the run replaced its copy of the skill".into()))
            }
            Err(Error::BadFile(why)) if why == TOO_MANY_ENTRIES => {
                return Ok(RootChanges {
                    over: Some(format!(
                        "the run left more than {entries} entries (files and folders) in {}: nothing was read",
                        caps.place
                    )),
                    ..RootChanges::default()
                })
            }
            other => other,
        };
        let ((changes, refused), source, _) = found?;
        let mut out = RootChanges {
            refused,
            ..RootChanges::default()
        };
        let (dir, _) = source("");
        writeback::walk(&dir, &mut |rel, _, m| {
            let t = m.file_type();
            if !(t.is_dir() || t.is_file() || t.is_symlink()) {
                out.refused.push((rel, SPECIAL.into()));
            } else if t.is_file() && m.nlink() > 1 {
                // the folder is out of the run's reach by now: no link is made after this look
                out.refused.push((rel, HARD_LINK.into()));
            }
            t.is_dir()
        })?;
        let mut made = Vec::new();
        for (rel, kind) in changes {
            if kind == writeback::Kind::Deleted {
                out.deleted.push(rel);
            } else {
                made.push(rel);
            }
        }
        match writeback::measured(&made, &source, caps) {
            Err(over) => {
                out.over = Some(over.why);
                out.refused.extend(over.refused);
            }
            Ok((read, refused)) => {
                out.changed = read;
                out.refused.extend(refused);
            }
        }
        out.refused.sort();
        out.refused.dedup();
        out.deleted.sort();
        Ok(out)
    }

    #[allow(clippy::type_complexity)]
    /// `entries`: a tree layer's folder is first walked within that many entries
    /// ([`writeback::walk_within`]), refused past them (`TOO_MANY_ENTRIES`) before any comparison.
    fn changes(
        &self,
        work: &Work,
        entries: Option<usize>,
    ) -> Result<(LayerChanges, Box<dyn Fn(&str) -> Source + '_>, &MetaTree), Error> {
        match self {
            Active::Tree {
                baseline,
                start,
                identity,
                dir,
            } => {
                use std::os::unix::fs::MetadataExt;
                let same = |p: &Path| {
                    std::fs::symlink_metadata(p).is_ok_and(|m| {
                        m.is_dir() && !m.file_type().is_symlink() && (m.dev(), m.ino()) == *identity
                    })
                };
                // the folder the script was given must still be that folder, not a link or another
                // folder in its place; it is then moved where nothing the script left running can
                // reach it, and checked again there
                let vault = work.vault();
                let moved = dir.dir.join("clone");
                if !same(&vault) {
                    return Err(Error::BadFile(REPLACED_COPY.into()));
                }
                std::fs::rename(&vault, &moved).map_err(Error::from)?;
                if !same(&moved) {
                    return Err(Error::BadFile(REPLACED_COPY.into()));
                }
                if let Some(n) = entries {
                    if !writeback::walk_within(&moved, n, &mut |_, _, _| true)? {
                        return Err(Error::BadFile(TOO_MANY_ENTRIES.into()));
                    }
                }
                let changes = writeback::tree_changes(&moved, baseline)?;
                Ok((
                    changes,
                    Box::new(move |rel| (moved.clone(), rel.to_string())),
                    start,
                ))
            }
            Active::Overlay { uppers, start, .. } => {
                let (mut changes, mut links) = (Vec::new(), Vec::new());
                for (at, upper) in uppers {
                    let (c, l) = writeback::overlay_changes(upper, at, start)?;
                    changes.extend(c);
                    links.extend(l);
                }
                changes.sort();
                changes.dedup();
                // the file of a path is in the upper folder of the deepest overlay that shows it
                let source = move |rel: &str| {
                    let best = uppers
                        .iter()
                        .filter(|(at, _)| {
                            at.is_empty()
                                || rel
                                    .strip_prefix(at.as_str())
                                    .is_some_and(|r| r.starts_with('/'))
                        })
                        .max_by_key(|(at, _)| at.len());
                    match best {
                        Some((at, upper)) => (
                            upper.clone(),
                            rel.strip_prefix(at.as_str())
                                .unwrap_or(rel)
                                .trim_start_matches('/')
                                .to_string(),
                        ),
                        None => (PathBuf::from("/nonexistent"), rel.to_string()),
                    }
                };
                Ok(((changes, links), Box::new(source), start))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount(rel: &str, file: bool) -> Mount {
        Mount {
            rel: rel.into(),
            real: PathBuf::from("/v").join(rel),
            file,
            hidden: Vec::new(),
        }
    }

    #[test]
    fn an_overlay_is_for_folders_and_clones_and_mounts_are_as_offered() {
        let dir = [mount("Notes", false)];
        let file = [mount("a.md", true)];
        let w = |dir: bool| [WriteGrant::new("Reports", dir)];
        assert_eq!(possible(Layer::Overlay, &dir, &w(true)), Layer::Overlay);
        assert_eq!(possible(Layer::Overlay, &file, &w(true)), Layer::Mounts);
        assert_eq!(possible(Layer::Overlay, &dir, &w(false)), Layer::Mounts);
        assert_eq!(possible(Layer::Clone, &file, &w(false)), Layer::Clone);
        assert_eq!(possible(Layer::Mounts, &dir, &w(true)), Layer::Mounts);
    }

    struct Usable(bool);
    impl Sandbox for Usable {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn check(&self) -> Result<(), String> {
            Ok(())
        }
        fn wrap(
            &self,
            _: &super::super::policy::Policy,
            _: &Path,
            _: &[std::ffi::OsString],
        ) -> Result<super::super::policy::Wrapped, String> {
            Err("not used".into())
        }
        fn overlay_usable(&self, _: &Overlay) -> bool {
            self.0
        }
    }

    fn start_over(
        sandbox: &dyn Sandbox,
        inputs: &[&str],
    ) -> (tempfile::TempDir, Option<(Active, Vec<Overlay>)>, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let vault = root.join("vault-root");
        std::fs::create_dir_all(vault.join("Notes")).unwrap();
        std::fs::write(vault.join("Notes/a.md"), "a").unwrap();
        std::fs::create_dir_all(vault.join(".git")).unwrap();
        let runs = root.join("runs");
        let work = Work::create(&runs, false).unwrap();
        let inputs: Vec<String> = inputs.iter().map(|s| s.to_string()).collect();
        let mounts = stage::mounts(&vault, &inputs).unwrap();
        let got = start(
            Layer::Overlay,
            sandbox,
            &vault,
            &work,
            &root.join("layers"),
            &mounts,
            &[],
            &super::super::skill::LinkedSkills::of(&vault).unwrap(),
        )
        .unwrap()
        .ok();
        let dest = work.vault();
        std::mem::forget(work);
        (d, got, dest)
    }

    #[test]
    fn the_whole_vault_is_one_overlay_at_the_runs_vault_folder_with_the_hidden_entries_covered() {
        let (_d, got, dest) = start_over(&Usable(true), &["/"]);
        let (active, overlays) = got.expect("a layer for the whole vault");
        assert_eq!(overlays.len(), 1);
        assert_eq!(overlays[0].dest, dest);
        assert!(overlays[0].hidden.iter().any(|h| h.path.ends_with(".git")));
        let Active::Overlay { uppers, start, .. } = active else {
            panic!("an overlay");
        };
        assert_eq!(uppers[0].0, "");
        // the start holds what the script was shown, never what is hidden
        assert!(start.contains_key("Notes/a.md"));
    }

    /// ADR 2026-12-12 addendum 2026-12-15: under an overlay the skill's staged folder is bound at
    /// its vault path inside the empty folder over `.agents`; where `.agents` is a link (covered
    /// by `/dev/null`, no mount point possible) it is not, and the run keeps the skill-relative
    /// path only.
    #[cfg(unix)]
    #[test]
    fn an_overlay_shows_the_skill_only_inside_a_hidden_folder() {
        let project_whole = |work: &Work| {
            (
                work.staged_skill(),
                work.vault().join("Projects/p/.agents/skills/s"),
                false,
            )
        };
        // the default policy ("show agent folders" on): a run's view still hides a project's
        // skills like the vault's, at any depth
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        assert!(crate::code_files::Policy::default().show_agent_folders);
        for linked in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().canonicalize().unwrap();
            let vault = root.join("vault-root");
            std::fs::create_dir_all(vault.join("Notes")).unwrap();
            let skills = if linked {
                let real = root.join("elsewhere");
                std::fs::create_dir_all(real.join("skills/s")).unwrap();
                std::os::unix::fs::symlink(&real, vault.join(".agents")).unwrap();
                real.join("skills/s")
            } else {
                vault.join(".agents/skills/s")
            };
            std::fs::create_dir_all(&skills).unwrap();
            // a project skill: its `.agents` is hidden on its own, deeper in the vault
            std::fs::create_dir_all(vault.join("Projects/p/.agents/skills/s")).unwrap();
            let work = Work::create(&root.join("runs"), false).unwrap();
            let mounts = stage::mounts(&vault, &["/".to_string()]).unwrap();
            let (mut active, mut overlays) = start(
                Layer::Overlay,
                &Usable(true),
                &vault,
                &work,
                &root.join("layers"),
                &mounts,
                &[],
                &super::super::skill::LinkedSkills::of(&vault).unwrap(),
            )
            .unwrap()
            .unwrap();
            let shown = active
                .show_skill(&mut overlays, &work, ".agents/skills/s", true)
                .unwrap();
            assert_eq!(shown, !linked, "linked={linked}");
            assert!(active
                .show_skill(&mut overlays, &work, "Projects/p/.agents/skills/s", true)
                .unwrap());
            // no staged folder was written here: only the read-only whole is bound
            let project = (
                work.staged_skill(),
                work.vault().join("Projects/p/.agents/skills/s"),
                false,
            );
            let expect: Vec<(PathBuf, PathBuf, bool)> = if linked {
                vec![project]
            } else {
                vec![
                    (
                        work.staged_skill(),
                        work.vault().join(".agents/skills/s"),
                        false,
                    ),
                    project,
                ]
            };
            assert_eq!(overlays[0].shown, expect);
            assert!(!active
                .show_skill(&mut overlays, &work, "../x", true)
                .unwrap());
            // a staged folder with `references/`: that folder is bound writable after the whole
            std::fs::create_dir_all(work.staged_skill().join("references")).unwrap();
            let before = overlays[0].shown.len();
            assert!(active
                .show_skill(&mut overlays, &work, "Projects/p/.agents/skills/s", true)
                .unwrap());
            assert_eq!(
                overlays[0].shown[before..],
                [
                    project_whole(&work),
                    (
                        work.staged_skill().join("references"),
                        work.vault().join("Projects/p/.agents/skills/s/references"),
                        true
                    ),
                ]
            );
            // with skill data write-back off (the overlay's switch today) only the whole is bound,
            // read-only
            let before = overlays[0].shown.len();
            assert!(active
                .show_skill(&mut overlays, &work, "Projects/p/.agents/skills/s", false)
                .unwrap());
            assert_eq!(overlays[0].shown[before..], [project_whole(&work)]);
        }
        assert!(!Layer::Overlay.writes_skill_data() || crate::pysandbox::OVERLAY_SKILL_DATA_WRITES);
        assert!(Layer::Clone.writes_skill_data() && Layer::Mounts.writes_skill_data());
    }

    #[test]
    fn nested_paths_share_the_first_overlay_and_a_mount_that_will_not_mount_is_the_fallback() {
        let (_d, got, _) = start_over(&Usable(true), &["Notes", "Notes/a.md"]);
        let (_, overlays) = got.expect("the file is inside the folder's overlay");
        assert_eq!(overlays.len(), 1);
        let (_d, got, dest) = start_over(&Usable(false), &["Notes"]);
        assert!(got.is_none());
        assert!(
            std::fs::read_dir(dest).unwrap().next().is_none(),
            "nothing left behind"
        );
    }
}
