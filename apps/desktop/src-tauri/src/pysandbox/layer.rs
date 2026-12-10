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
use super::writeback::{self, Baseline, LayerChanges, MetaTree, WriteReport};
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
    /// the vault held of each file it copied.
    Tree { baseline: Baseline, start: MetaTree },
    Overlay {
        /// (vault folder it is shown at, its upper folder)
        uppers: Vec<(String, PathBuf)>,
        start: MetaTree,
        _dir: LayerDir,
    },
}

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

/// Makes the layer `layer` of the vault `root` for the run `work`. `Ok(None)` when the machine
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
) -> Result<Option<(Active, Vec<Overlay>)>, Error> {
    match layer {
        Layer::Mounts => Ok(None),
        Layer::Clone => {
            let vault = work.vault();
            match stage::clone_layer(root, &vault, &named(mounts, writes)) {
                Ok(start) => {
                    let baseline = writeback::baseline_of(&vault)?;
                    Ok(Some((Active::Tree { baseline, start }, Vec::new())))
                }
                Err(_) => {
                    stage::empty_dir(&vault)?;
                    Ok(None)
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
                return Ok(None);
            }
            let inputs: Vec<String> = dirs
                .iter()
                .map(|d| if d.is_empty() { "/".into() } else { d.clone() })
                .collect();
            let shown = stage::mounts(root, &inputs)?;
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
                    return Ok(None);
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
            Ok(Some((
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
    /// After a run that ended by itself: what the layer changed, applied inside `grants` and the
    /// rest discarded, as the report for the agent (`writeback::finish`).
    pub fn finish(
        &self,
        root: &Path,
        work: &Work,
        grants: &[WriteGrant],
        will_write: &dyn Fn(&[String]),
    ) -> WriteReport {
        let Ok((changes, source, start)) = self.changes(work) else {
            return WriteReport::nothing(
                "The run's changes could not be read back: nothing was written to the vault.",
            );
        };
        writeback::finish(
            root,
            &*source,
            grants,
            changes,
            &|rel| start.get(rel).copied(),
            will_write,
        )
    }

    #[allow(clippy::type_complexity)]
    fn changes(
        &self,
        work: &Work,
    ) -> Result<(LayerChanges, Box<dyn Fn(&str) -> PathBuf + '_>, &MetaTree), Error> {
        match self {
            Active::Tree { baseline, start } => {
                let vault = work.vault();
                let changes = writeback::tree_changes(&vault, baseline)?;
                Ok((changes, Box::new(move |rel| vault.join(rel)), start))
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
                        Some((at, upper)) => upper.join(
                            rel.strip_prefix(at.as_str())
                                .unwrap_or(rel)
                                .trim_start_matches('/'),
                        ),
                        None => PathBuf::from(rel),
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
        let w = |dir: bool| {
            [WriteGrant {
                rel: "Reports".into(),
                dir,
            }]
        };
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
        .unwrap();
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
