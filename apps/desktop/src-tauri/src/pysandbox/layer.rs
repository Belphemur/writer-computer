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
pub fn start(
    layer: Layer,
    sandbox: &dyn Sandbox,
    root: &Path,
    work: &Work,
    layers_base: &Path,
    mounts: &[Mount],
    writes: &[WriteGrant],
) -> Result<Started, Error> {
    match layer {
        Layer::Mounts => Ok(Err("this machine has no copy-on-write layer".into())),
        Layer::Clone => {
            let vault = work.vault();
            match stage::clone_layer(root, &vault, &named(mounts, writes)) {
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
            let shown = match stage::mounts(root, &inputs) {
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

    /// After a run that ended by itself: what the layer changed, applied everywhere `grants` covers
    /// and the rest discarded, as the report for the agent (`writeback::finish`). With `apply` false
    /// (nobody to record the changes for Undo) nothing is applied and the answer says so.
    pub fn finish(
        &self,
        root: &Path,
        work: &Work,
        grants: &[WriteGrant],
        apply: bool,
        will_write: &dyn Fn(&[String]) -> Vec<String>,
        leaks: &dyn Fn(&[u8]) -> bool,
    ) -> WriteReport {
        let (changes, source, start) =
            match self.changes(work) {
                Ok(c) => c,
                Err(Error::BadFile(why)) => {
                    return WriteReport::nothing(format!(
                        "The run's changes were not read: {why}. Nothing was written to the vault."
                    ))
                }
                Err(_) => return WriteReport::nothing(
                    "The run's changes could not be read back: nothing was written to the vault.",
                ),
            };
        if !apply {
            let n = changes.0.len();
            return if n == 0 {
                WriteReport::default()
            } else {
                WriteReport::nothing(writeback::no_record(n))
            };
        }
        writeback::finish(
            root,
            &*source,
            grants,
            changes,
            &|rel| start.get(rel).copied(),
            will_write,
            leaks,
        )
    }

    #[allow(clippy::type_complexity)]
    fn changes(
        &self,
        work: &Work,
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
                    return Err(Error::BadFile(
                        "the run replaced its copy of the vault".into(),
                    ));
                }
                std::fs::rename(&vault, &moved).map_err(Error::from)?;
                if !same(&moved) {
                    return Err(Error::BadFile(
                        "the run replaced its copy of the vault".into(),
                    ));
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
        let work = Work::create(&runs).unwrap();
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
