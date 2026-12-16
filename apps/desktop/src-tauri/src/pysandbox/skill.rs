//! A skill run's write-back of its own data (ADR 2026-12-12 addendum, decided with the
//! maintainer): what the real files were as the run began, the staged folder taken out of the run's
//! reach, and what the run changed in it, split by the writable rule. The copy-back itself is
//! `layer::SkillWriteBack` and `writeback`.

use super::stage::{self, LayerDir, StagedSkill, Work};
use std::fs;
use std::path::{Path, PathBuf};

/// What the real files of a skill's writable folders were when its run began, by vault path
/// (`view/references/t.md`): only a file that is still, byte for byte, the one staged (read with no
/// link on the way); one that changed since the skill was read has no entry, so the copy-back
/// takes any change of it as a conflict, never an overwrite.
pub fn skill_start(
    root: &Path,
    view: &str,
    staged: &[(String, Vec<u8>)],
) -> super::writeback::MetaTree {
    use std::io::Read;
    let mut out = super::writeback::MetaTree::new();
    for (rel, bytes) in staged {
        if !crate::skills_run::in_writable_data(rel) {
            continue;
        }
        let at = format!("{view}/{rel}");
        let Ok(f) = super::writeback::open_source(root, &at) else {
            continue;
        };
        let Some(meta) = f
            .metadata()
            .ok()
            .and_then(|m| super::writeback::layer_meta_of(&m))
        else {
            continue;
        };
        let mut now = Vec::new();
        if f.take(bytes.len() as u64 + 1).read_to_end(&mut now).is_ok() && now == *bytes {
            out.insert(at, meta);
        }
    }
    out
}

/// The staged skill folder taken once the run is over: checked to be the folder
/// [`stage::write_skill`] made, moved into a layer folder of its own, and checked again. `None`
/// when it is not that folder: nothing of it is read or applied. The move does not stop a process
/// the script left running from changing a file in it; what stops such a change from being applied
/// is the copy-back's own check, which reads each file's bytes again against the hash it judged
/// (`CHANGED_UNDER`).
pub fn take_skill(
    work: &Work,
    staged: &StagedSkill,
    layers_base: &Path,
) -> Option<(LayerDir, PathBuf)> {
    let root = work.staged_skill();
    if stage::identity_of(&root) != Some(staged.identity) {
        return None;
    }
    let id = format!(
        "{}-skill",
        work.dir.file_name().unwrap_or_default().to_string_lossy()
    );
    let dir = LayerDir::create(layers_base, std::ffi::OsStr::new(&id)).ok()?;
    let moved = dir.dir.join(stage::SKILL_ROOT);
    fs::rename(&root, &moved).ok()?;
    (stage::identity_of(&moved) == Some(staged.identity)).then_some((dir, moved))
}

/// What a run did to its staged skill folder, split by the rule of ADR 2026-12-12's addendum
/// (decided with the maintainer): changes of a vault or project skill's `references/` and
/// `assets/` that may be applied (vault paths), the ones refused there (vault path, why), and the
/// skill-relative paths changed anywhere else (read-only: said in one note, an empty path is the
/// folder itself).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SkillChanges {
    pub apply: Vec<(String, super::writeback::Kind)>,
    pub refused: Vec<(String, String)>,
    pub read_only: Vec<String>,
}

/// [`SkillChanges`] of the taken folder `dir` against its baseline. `view` is the skill's vault
/// path, `None` for a skill whose folder is read-only whole (a global one). What may be applied
/// keeps the skill within the store's per-file and total limits and the staging walk's file cap,
/// so a run never writes a skill the next run refuses; a deletion is always allowed.
pub fn skill_changes(dir: &Path, staged: &StagedSkill, view: Option<&str>) -> SkillChanges {
    use super::writeback::Kind;
    let mut out = SkillChanges::default();
    let (Ok((changes, links)), Ok(now)) = (
        super::writeback::tree_changes(dir, &staged.baseline),
        super::writeback::baseline_of(dir),
    ) else {
        out.read_only.push(String::new());
        return out;
    };
    let data = |rel: &str| view.is_some() && crate::skills_run::in_writable_data(rel);
    let at = |rel: &str| format!("{}/{rel}", view.unwrap_or_default());
    for (rel, why) in links {
        if data(&rel) {
            out.refused.push((at(&rel), why));
        } else {
            out.read_only.push(rel);
        }
    }
    let size = |m: &super::writeback::Meta| m.0 as usize;
    let mut total: usize = staged.baseline.files.values().map(size).sum();
    let mut count = staged.baseline.files.len();
    for (rel, kind) in changes {
        if !data(&rel) {
            out.read_only.push(rel);
            continue;
        }
        if let Some(why) = crate::skills_run::data_write_refusal(&rel) {
            out.refused.push((at(&rel), why.to_string()));
            continue;
        }
        let was = staged.baseline.files.get(&rel).map(size).unwrap_or(0);
        let is = now.files.get(&rel).map(size).unwrap_or(0);
        if kind != Kind::Deleted {
            if is > crate::skills_store::MAX_FILE_BYTES {
                out.refused.push((at(&rel), over_file_limit()));
                continue;
            }
            if is > was && total + is - was > crate::skills_store::MAX_TOTAL_BYTES {
                out.refused.push((
                    at(&rel),
                    format!(
                        "the skill would be over {} MiB",
                        crate::skills_store::MAX_TOTAL_BYTES / (1024 * 1024)
                    ),
                ));
                continue;
            }
            if kind == Kind::Created && count + 1 > crate::skills_run::MAX_HASHED_FILES {
                out.refused.push((
                    at(&rel),
                    format!(
                        "the skill would have more than {} files",
                        crate::skills_run::MAX_HASHED_FILES
                    ),
                ));
                continue;
            }
        }
        total = total + is - was;
        count = match kind {
            Kind::Created => count + 1,
            Kind::Deleted => count.saturating_sub(1),
            Kind::Modified => count,
        };
        out.apply.push((at(&rel), kind));
    }
    out.read_only.sort();
    out.read_only.dedup();
    out
}

/// The real skill folder as the run began, through a link to it (a linked `.agents/skills`):
/// its device and inode, and the folder itself held open for as long as this lives. Holding it
/// open is what makes the inode a sound identity: a deleted folder's inode cannot be given to a
/// new one while it is open (Linux reuses a freed inode at once, so device and inode alone would
/// call a folder deleted and made again "the same"). Checked again before the data changes are
/// kept and applied ([`still_there`]).
#[derive(Debug)]
pub struct SkillIdentity {
    dev: u64,
    ino: u64,
    _held: fs::File,
}

/// The identity of the folder at `at`, `None` when it is not a folder that can be opened.
pub fn real_identity(at: &Path) -> Option<SkillIdentity> {
    use std::os::unix::fs::MetadataExt;
    let held = fs::File::open(at).ok()?;
    let m = held.metadata().ok().filter(|m| m.is_dir())?;
    Some(SkillIdentity {
        dev: m.dev(),
        ino: m.ino(),
        _held: held,
    })
}

/// Is the skill whose folder was `start` as the run began still there, the same folder with its
/// `SKILL.md`? A skill deleted, moved or replaced during the run gets none of its data changes.
pub fn still_there(root: &Path, view: &str, start: Option<&SkillIdentity>) -> bool {
    use std::os::unix::fs::MetadataExt;
    let at = root.join(view);
    let Some(start) = start else {
        return false;
    };
    fs::metadata(&at).is_ok_and(|m| m.is_dir() && m.dev() == start.dev && m.ino() == start.ino)
        && at.join("SKILL.md").is_file()
}

/// The data changes of a skill run as "Keep these changes?" lists them, with each file's size
/// after the run (read from the taken folder; 0 for a deletion).
pub fn data_changes(part: &super::layer::SkillWriteBack) -> Vec<super::secrets::DataChange> {
    part.changes
        .apply
        .iter()
        .map(|(path, kind)| {
            let rel = path
                .strip_prefix(&format!("{}/", part.view))
                .unwrap_or(path);
            super::secrets::DataChange {
                path: path.clone(),
                kind: *kind,
                size: fs::symlink_metadata(part.dir.join(rel))
                    .map(|m| m.len())
                    .unwrap_or(0),
            }
        })
        .collect()
}

/// The vault path of the real folder a skill's vault path `view` is (through a linked skills
/// folder, `Store/skills/s` for `.agents/skills/s`): where its data changes are written, with no
/// link on the way. `view` itself when it is no link, or when its target is outside the vault (the
/// copy-back then refuses the write, as through any link). The scan's rule
/// (`skills_store::real_dir_in`), taken as the run begins.
pub fn real_view(root: &Path, view: &str) -> String {
    crate::skills_store::real_dir_in(root, view).unwrap_or_else(|| view.to_string())
}

/// The real folders, inside the vault, of the skills a link reaches: a skills folder
/// (`.agents/skills`, `.claude/skills`, the vault's or a project's) with a link on its way, and
/// each folder in one with a link on its way (a supported layout, fixture `linked-row.json`), by
/// the scan's own rule (`skills_store::real_dir_in`). The protected rule is lexical; these are the
/// same skills under their real path, protected the same way, so no run reads or writes another
/// skill through a link's target (ADR 2026-12-12 addendum 2026-12-15). The whole folder a skills
/// folder links to is in it, not only its skills: a run never plants a new skill there either.
/// Looked for once per run and handed to each step; vault-relative, `/`-separated, lowercased.
#[derive(Debug)]
pub struct LinkedSkills(Vec<String>);

impl LinkedSkills {
    /// Looked for at the vault's root and in each of its projects (`root` canonical). A vault
    /// whose projects cannot be listed refuses the run: hiding nothing is no answer.
    pub fn of(root: &Path) -> Result<LinkedSkills, String> {
        let root = &fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let projects = crate::agent::project::list(root, false)
            .map_err(|_| "the vault's projects could not be listed".to_string())?;
        let mut out = Vec::new();
        for base in std::iter::once(String::new()).chain(projects.into_iter().map(|p| p.info.path))
        {
            for skills in crate::managed_skills::SKILL_ROOTS {
                let at = if base.is_empty() {
                    skills.to_string()
                } else {
                    format!("{}/{skills}", base.trim_matches('/'))
                };
                out.extend(crate::skills_store::real_dir_in(root, &at));
                let Ok(entries) = fs::read_dir(root.join(&at)) else {
                    continue;
                };
                for e in entries.flatten() {
                    if let Some(name) = e.file_name().to_str() {
                        out.extend(crate::skills_store::real_dir_in(
                            root,
                            &format!("{at}/{name}"),
                        ));
                    }
                }
            }
        }
        let mut out: Vec<String> = out.into_iter().map(|r| r.to_lowercase()).collect();
        out.sort();
        out.dedup();
        Ok(LinkedSkills(out))
    }

    /// None: for one file already judged by [`super::stage::mounts_in`], copied as it is.
    pub fn none() -> LinkedSkills {
        LinkedSkills(Vec::new())
    }

    /// Is the vault path `rel` one of these folders or inside one (any case: the file system may
    /// not tell names apart by case).
    pub fn hides(&self, rel: &str) -> bool {
        let rel = rel.trim_matches('/').to_lowercase();
        self.0.iter().any(|d| {
            rel.strip_prefix(d.as_str())
                .is_some_and(|r| r.is_empty() || r.starts_with('/'))
        })
    }
}

/// Why a skill's data file is not written: over a skill file's limit (the store's).
pub fn over_file_limit() -> String {
    format!(
        "over {} KiB, a skill file's limit",
        crate::skills_store::MAX_FILE_BYTES / 1024
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A skill whose folder is deleted, replaced or loses its `SKILL.md` during the run gets none of
    /// its data changes; through a link to the real folder (a linked `.agents/skills`) it is the
    /// same folder.
    #[test]
    fn a_skill_folder_gone_or_replaced_during_the_run_is_not_still_there() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let dir = root.join(".agents/skills/s");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), "x").unwrap();
        let start = real_identity(&dir);
        assert!(still_there(&root, ".agents/skills/s", start.as_ref()));
        // its SKILL.md gone
        fs::remove_file(dir.join("SKILL.md")).unwrap();
        assert!(!still_there(&root, ".agents/skills/s", start.as_ref()));
        // replaced by another folder of the same name, at once (Linux would hand the freed inode
        // straight back): the held folder keeps its inode, so the new one has another
        fs::remove_dir_all(&dir).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), "x").unwrap();
        {
            use std::os::unix::fs::MetadataExt;
            assert_ne!(
                fs::metadata(&dir).unwrap().ino(),
                start.as_ref().unwrap().ino,
                "a held folder's inode is never reused"
            );
        }
        assert!(!still_there(&root, ".agents/skills/s", start.as_ref()));
        // never seen at the start
        assert!(!still_there(&root, ".agents/skills/s", None));
        // through a link to it, it is the same folder
        let start = real_identity(&dir);
        std::os::unix::fs::symlink(root.join(".agents/skills"), root.join("linked")).unwrap();
        assert!(still_there(&root, "linked/s", start.as_ref()));
    }
}
