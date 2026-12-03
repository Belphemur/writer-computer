//! What `skill_run` runs and how that is checked (ADR 2026-12-02 Addendum, spec
//! `SPECs/agent-skills-spec.md` "Running a skill's script"). Tauri-free and pure over a skill's
//! folder, so the later shell gate (ADR 2026-12-02 "Gate every agent shell call") asks the same
//! questions: [`python_only`] (the finding both refuse a script with), [`within`] (does a path
//! lie inside a skill folder, and which script is it) and [`skill_hash`] (what an "Always allow"
//! is bound to).
//!
//! Confinement: the script is a plain path under the skill's `scripts/`, no component starts with
//! a dot, and the file it names must resolve inside the skill's own folder, so a link out of it
//! is refused, never followed.

use crate::skills_spec::{Finding, Severity};
use std::fs;
use std::path::{Path, PathBuf};

/// What the agent reads when a script is not Python.
pub const NOT_PYTHON: &str = "Writer runs Python skill scripts only; this one cannot run";
/// The largest script `skill_run` reads, and the most files and bytes the hash looks at.
pub const MAX_SCRIPT_BYTES: u64 = 256 * 1024;
const MAX_HASHED_FILES: usize = 200;
const MAX_HASHED_BYTES: u64 = 4 * 1024 * 1024;
/// The metadata key a skill declares that its scripts need the network with.
pub const NETWORK_KEY: &str = "writer-network";

/// A script that is not Python gets this finding, from `skill_run` and from the shell gate.
pub fn python_only(script_rel: &str) -> Result<(), Finding> {
    if script_rel.to_ascii_lowercase().ends_with(".py") {
        Ok(())
    } else {
        Err(Finding {
            severity: Severity::Error,
            code: "script-not-python",
            field: Some("script"),
            message: NOT_PYTHON.to_string(),
        })
    }
}

/// The skill declares that its scripts use the network (`metadata.writer-network: online`).
pub fn declares_online(metadata: &std::collections::BTreeMap<String, String>) -> bool {
    metadata.get(NETWORK_KEY).map(|v| v.trim()) == Some("online")
}

/// A script resolved inside a skill folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    /// The path as the skill names it: `scripts/run.py`.
    pub rel: String,
    pub text: String,
}

fn plain(rel: &str) -> bool {
    rel.starts_with("scripts/")
        && !rel.contains(['\\', '\0'])
        && rel.len() <= 200
        && rel.split('/').all(|c| !c.is_empty() && !c.starts_with('.'))
}

/// The script `rel` of the skill at `skill_dir` (canonical): a plain path under `scripts/`, a
/// Python file, resolving inside the folder, small enough to read.
pub fn resolve_script(skill_dir: &Path, rel: &str) -> Result<Script, String> {
    let rel = rel.trim();
    if !plain(rel) {
        return Err(format!(
            "{rel}: a skill's script is a plain path under its scripts/ folder, like scripts/run.py"
        ));
    }
    python_only(rel).map_err(|f| f.message)?;
    // a link anywhere on the way (the file or a folder) is refused, never followed: what the hash
    // reads is what runs
    if let Some(link) = crate::fs_entry::symlink_in_path(skill_dir, Path::new(rel)) {
        return Err(format!(
            "{} is a link: a skill's script is a plain file inside its own folder",
            link.display()
        ));
    }
    let abs = skill_dir
        .join(rel)
        .canonicalize()
        .map_err(|_| format!("{rel} does not exist in this skill"))?;
    if !abs.starts_with(skill_dir) || !abs.is_file() {
        return Err(format!("{rel} is not a file inside this skill's folder"));
    }
    let len = fs::metadata(&abs).map_err(|e| e.to_string())?.len();
    if len > MAX_SCRIPT_BYTES {
        return Err(format!("{rel} is over {} KB", MAX_SCRIPT_BYTES / 1024));
    }
    let text = fs::read_to_string(&abs).map_err(|_| format!("{rel} is not UTF-8 text"))?;
    Ok(Script {
        rel: rel.to_string(),
        text,
    })
}

/// Every file under `dir`, in name order. `None` when a link is in the way (it could point out of
/// the skill, so nothing is hashed over it) or the walk reaches [`MAX_HASHED_FILES`]: a partial
/// list is never a hash.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Option<()> {
    let Ok(rd) = fs::read_dir(dir) else {
        // no such folder is an empty list; one that cannot be read is not
        return if dir.exists() { None } else { Some(()) };
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let t = e.file_type().ok()?;
        if t.is_symlink() {
            return None;
        }
        if t.is_dir() {
            walk(&e.path(), out)?;
        } else if t.is_file() {
            out.push(e.path());
        }
        if out.len() > MAX_HASHED_FILES {
            return None;
        }
    }
    Some(())
}

/// What an "Always allow" is bound to, and so what covers what runs: `SKILL.md`, every file of
/// `scripts/`, the exact bytes of the script being run, and the digest of every file the run
/// stages (`staged`, `pysandbox::stage::inputs_digest`), by name and content. Editing any of them
/// asks again. `None` when the folder cannot be read whole (a link, more than
/// [`MAX_HASHED_FILES`] files, more than [`MAX_HASHED_BYTES`] bytes): such a skill gets no
/// "Always allow", never a hash of part of it.
pub fn skill_hash(skill_dir: &Path, script: &Script, staged: &str) -> Option<String> {
    let mut files = vec![skill_dir.join("SKILL.md")];
    walk(&skill_dir.join("scripts"), &mut files)?;
    let mut buf: Vec<u8> = Vec::new();
    let mut total = 0u64;
    for f in &files {
        let rel = f
            .strip_prefix(skill_dir)
            .ok()?
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = fs::read(f).ok()?;
        total += bytes.len() as u64;
        if total > MAX_HASHED_BYTES {
            return None;
        }
        buf.extend_from_slice(format!("{rel}\0{}\0", bytes.len()).as_bytes());
        buf.extend_from_slice(&bytes);
        buf.push(0);
    }
    buf.extend_from_slice(format!("run\0{}\0{}\0", script.rel, script.text.len()).as_bytes());
    buf.extend_from_slice(script.text.as_bytes());
    buf.extend_from_slice(format!("\0staged\0{staged}").as_bytes());
    Some(crate::plugin_store::sha256_hex(&buf))
}

/// Does `path` lie inside one of `skill_dirs` (the skill folders Writer lists), and which script
/// of which skill is it: the folder and the path under it. The seam of the shell gate: "a shell
/// call that runs a file in a skill folder is refused, with the redirect to `skill_run`". Pure
/// over paths: the caller resolves a relative path against the command's directory first.
pub fn within<'a>(skill_dirs: &'a [PathBuf], path: &Path) -> Option<(&'a Path, String)> {
    skill_dirs.iter().find_map(|d| {
        let rel = path.strip_prefix(d).ok()?;
        let text = rel.to_str()?.replace('\\', "/");
        (!text.is_empty()).then_some((d.as_path(), text))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(t: &Path) -> PathBuf {
        let d = t.join("a-skill");
        fs::create_dir_all(d.join("scripts")).unwrap();
        fs::write(
            d.join("SKILL.md"),
            "---\nname: a-skill\ndescription: x\n---\n",
        )
        .unwrap();
        fs::write(d.join("scripts/run.py"), "print(1)\n").unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn only_python_runs_and_the_finding_says_so() {
        assert!(python_only("scripts/run.py").is_ok());
        assert!(python_only("scripts/RUN.PY").is_ok());
        for bad in [
            "scripts/run.sh",
            "scripts/run",
            "scripts/run.py.txt",
            "x.js",
        ] {
            let f = python_only(bad).unwrap_err();
            assert_eq!(f.message, NOT_PYTHON, "{bad}");
        }
    }

    #[test]
    fn a_script_is_a_plain_python_file_inside_the_skill() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        let s = resolve_script(&d, "scripts/run.py").unwrap();
        assert_eq!(s.text, "print(1)\n");
        for bad in [
            "run.py",
            "scripts/../SKILL.md",
            "scripts//run.py",
            "scripts/.hidden.py",
            "/etc/passwd",
            "scripts/none.py",
            "scripts\\run.py",
            "references/run.py",
        ] {
            assert!(resolve_script(&d, bad).is_err(), "{bad}");
        }
        assert_eq!(
            resolve_script(&d, "scripts/run.sh").unwrap_err(),
            NOT_PYTHON,
            "the finding text for a script that is not Python"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_skill_is_not_a_script() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        let out = tempfile::tempdir().unwrap();
        fs::write(out.path().join("evil.py"), "print('out')").unwrap();
        std::os::unix::fs::symlink(out.path().join("evil.py"), d.join("scripts/link.py")).unwrap();
        std::os::unix::fs::symlink(out.path(), d.join("scripts/dir")).unwrap();
        assert!(resolve_script(&d, "scripts/link.py").is_err());
        assert!(resolve_script(&d, "scripts/dir/evil.py").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_skill_is_refused_too_because_the_hash_would_not_read_what_runs() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        fs::create_dir_all(d.join("assets")).unwrap();
        fs::write(d.join("assets/run.py"), "print('assets')").unwrap();
        std::os::unix::fs::symlink("../assets/run.py", d.join("scripts/linked.py")).unwrap();
        std::os::unix::fs::symlink("../assets", d.join("scripts/folder")).unwrap();
        let e = resolve_script(&d, "scripts/linked.py").unwrap_err();
        assert!(e.contains("is a link"), "{e}");
        assert!(resolve_script(&d, "scripts/folder/run.py").is_err());
        // and a link in scripts/ means no hash at all, so no "Always allow"
        let s = resolve_script(&d, "scripts/run.py").unwrap();
        assert_eq!(skill_hash(&d, &s, ""), None);
    }

    #[test]
    fn the_hash_follows_the_skill_md_the_scripts_the_run_file_and_what_is_staged() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        let run = |d: &Path| resolve_script(d, "scripts/run.py").unwrap();
        let h = skill_hash(&d, &run(&d), "s1").unwrap();
        assert_eq!(h, skill_hash(&d, &run(&d), "s1").unwrap());
        // a staged file changed
        assert_ne!(h, skill_hash(&d, &run(&d), "s2").unwrap());
        // the run file edited after approval
        fs::write(d.join("scripts/run.py"), "print(2)\n").unwrap();
        let h2 = skill_hash(&d, &run(&d), "s1").unwrap();
        assert_ne!(h, h2);
        fs::write(d.join("scripts/helper.py"), "x = 1\n").unwrap();
        assert_ne!(h2, skill_hash(&d, &run(&d), "s1").unwrap());
        let h3 = skill_hash(&d, &run(&d), "s1").unwrap();
        fs::write(
            d.join("SKILL.md"),
            "---\nname: a-skill\ndescription: y\n---\n",
        )
        .unwrap();
        assert_ne!(h3, skill_hash(&d, &run(&d), "s1").unwrap());
        // a file outside scripts/ and SKILL.md is not part of it
        let h4 = skill_hash(&d, &run(&d), "s1").unwrap();
        fs::create_dir_all(d.join("references")).unwrap();
        fs::write(d.join("references/n.md"), "n").unwrap();
        assert_eq!(h4, skill_hash(&d, &run(&d), "s1").unwrap());
    }

    #[test]
    fn a_skill_too_big_to_hash_whole_has_no_hash() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        for i in 0..=MAX_HASHED_FILES {
            fs::write(d.join(format!("scripts/s{i}.py")), "x").unwrap();
        }
        let s = resolve_script(&d, "scripts/run.py").unwrap();
        assert_eq!(skill_hash(&d, &s, ""), None, "never a partial hash");
    }

    #[test]
    fn a_path_in_a_skill_folder_is_found_for_the_shell_gate() {
        let dirs = vec![
            PathBuf::from("/v/.agents/skills/x"),
            PathBuf::from("/h/.claude/skills/y"),
        ];
        let (dir, rel) = within(&dirs, Path::new("/v/.agents/skills/x/scripts/run.py")).unwrap();
        assert_eq!(dir, Path::new("/v/.agents/skills/x"));
        assert_eq!(rel, "scripts/run.py");
        assert!(within(&dirs, Path::new("/v/.agents/skills/xy/scripts/run.py")).is_none());
        assert!(within(&dirs, Path::new("/v/notes/a.py")).is_none());
        assert!(within(&dirs, Path::new("/h/.claude/skills/y")).is_none());
    }

    #[test]
    fn a_skill_says_it_needs_the_network_in_its_metadata() {
        let mut m = std::collections::BTreeMap::new();
        assert!(!declares_online(&m));
        m.insert(NETWORK_KEY.to_string(), "online".to_string());
        assert!(declares_online(&m));
        m.insert(NETWORK_KEY.to_string(), "offline".to_string());
        assert!(!declares_online(&m));
    }
}
