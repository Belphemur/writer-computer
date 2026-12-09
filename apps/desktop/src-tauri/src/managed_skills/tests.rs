//! Synthetic temp-dir vaults only.

use super::*;
use crate::cli::registry;
use std::collections::BTreeMap;
use std::fs;
use tempfile::TempDir;

fn vault() -> (TempDir, PathBuf) {
    let t = TempDir::new().unwrap();
    let root = t.path().canonicalize().unwrap();
    (t, root)
}

fn touch(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn skill(name: &str) -> &'static BundledSkill {
    all_skills().find(|s| s.name == name).unwrap()
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap()
}

/// Every file under `dir` as rel path -> bytes.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                let rel = p
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn actions(r: &SyncReport) -> Vec<Action> {
    r.outcomes.iter().map(|o| o.action).collect()
}

fn assert_all_installed(root: &Path) {
    for base in SKILL_ROOTS {
        for s in all_skills() {
            for f in s.files {
                assert_eq!(
                    read(root, &format!("{base}/{}/{}", s.name, f.rel)),
                    render(s, f),
                    "{base}/{}/{}",
                    s.name,
                    f.rel
                );
            }
        }
    }
}

// ---------------------------------------------------------------- policy

#[test]
fn fresh_install_writes_both_roots() {
    let (_t, root) = vault();
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(r.applied);
    assert_eq!(r.outcomes.len(), SKILL_ROOTS.len() * all_skills().count());
    assert!(actions(&r).iter().all(|a| *a == Action::Installed), "{r:?}");
    assert_all_installed(&root);
    let md = read(&root, ".agents/skills/writer-cli/SKILL.md");
    let m = parse_marker(&md).unwrap();
    assert_eq!(m.version, Some(BUNDLE_VERSION));
    assert_eq!(
        m.hash.as_deref(),
        Some(skill_hash(skill("writer-cli")).as_str())
    );
    assert_eq!(m.files, vec!["references/commands.md"]);
    assert!(md.contains("Managed by Writer"));
    // No temp files left behind.
    for (rel, _) in snapshot(&root) {
        assert!(!rel.ends_with(".tmp"), "{rel}");
    }
}

#[test]
fn claude_skills_installed_follows_the_install() {
    let (_t, root) = vault();
    assert!(!claude_skills_installed(&root));
    sync(&root, Mode::Apply).unwrap();
    assert!(claude_skills_installed(&root));
    fs::remove_dir_all(root.join(".claude/skills/writer-bases")).unwrap();
    assert!(!claude_skills_installed(&root));
}

#[test]
fn second_run_is_idempotent() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    let before = snapshot(&root);
    let mtimes: Vec<_> = before
        .keys()
        .map(|k| fs::metadata(root.join(k)).unwrap().modified().unwrap())
        .collect();
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(actions(&r).iter().all(|a| *a == Action::UpToDate), "{r:?}");
    assert!(!r.changed());
    assert!(!r.notable());
    assert_eq!(snapshot(&root), before);
    let after: Vec<_> = before
        .keys()
        .map(|k| fs::metadata(root.join(k)).unwrap().modified().unwrap())
        .collect();
    assert_eq!(mtimes, after, "an up-to-date file must not be rewritten");
}

#[test]
fn older_marker_is_upgraded_and_stale_files_removed() {
    let (_t, root) = vault();
    let dir = root.join(".agents/skills/writer-search");
    fs::create_dir_all(dir.join("references")).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        "---\nname: writer-search\ndescription: old\nwriter-managed: true\nwriter-skills-version: 0\nwriter-content-hash: abc\nwriter-files: \"references/gone.md\"\n---\nold body\n",
    )
    .unwrap();
    fs::write(dir.join("references/gone.md"), "old reference").unwrap();
    fs::write(dir.join("references/mine.md"), "user note").unwrap();
    let r = sync(&root, Mode::Apply).unwrap();
    let o = r
        .outcomes
        .iter()
        .find(|o| o.dir == ".agents/skills/writer-search")
        .unwrap();
    assert_eq!(o.action, Action::Updated);
    assert_all_installed(&root);
    assert!(!dir.join("references/gone.md").exists());
    assert_eq!(
        fs::read_to_string(dir.join("references/mine.md")).unwrap(),
        "user note"
    );
}

#[test]
fn edited_or_missing_managed_files_are_restored() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    let md = root.join(".claude/skills/writer-bases/SKILL.md");
    fs::write(
        &md,
        format!("{}\nmy edit\n", fs::read_to_string(&md).unwrap()),
    )
    .unwrap();
    fs::write(
        root.join(".claude/skills/writer-bases/references/recipes.md"),
        "x",
    )
    .unwrap();
    fs::remove_file(root.join(".agents/skills/writer-cli/references/commands.md")).unwrap();
    let r = sync(&root, Mode::Apply).unwrap();
    let restored: Vec<_> = r
        .outcomes
        .iter()
        .filter(|o| o.action == Action::Restored)
        .map(|o| o.dir.as_str())
        .collect();
    assert_eq!(
        restored,
        vec![".agents/skills/writer-cli", ".claude/skills/writer-bases"]
    );
    assert_all_installed(&root);
}

#[test]
fn deleted_skill_md_with_leftover_references_is_reinstalled() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    let dir = root.join(".agents/skills/writer-cli");
    fs::remove_file(dir.join("SKILL.md")).unwrap();
    fs::write(dir.join(".writer-skill-1-1.tmp"), "half").unwrap();
    let r = sync(&root, Mode::Apply).unwrap();
    assert_eq!(r.outcomes[0].action, Action::Installed, "{r:?}");
    assert_all_installed(&root);
}

#[test]
fn unmarked_skill_of_the_same_name_is_never_touched() {
    let (_t, root) = vault();
    let dir = root.join(".claude/skills/writer-cli");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        "---\nname: writer-cli\ndescription: mine\n---\nmine\n",
    )
    .unwrap();
    fs::write(dir.join("extra.txt"), "keep").unwrap();
    let before = snapshot(&dir);
    let r = sync(&root, Mode::Apply).unwrap();
    assert_eq!(snapshot(&dir), before);
    let o = r
        .outcomes
        .iter()
        .find(|o| o.dir == ".claude/skills/writer-cli")
        .unwrap();
    assert_eq!(o.action, Action::SkippedUserOwned);
    assert!(r.problems().count() == 1 && r.notable());
    // The other root and skills are unaffected.
    assert!(root.join(".agents/skills/writer-cli/SKILL.md").exists());
    assert!(root.join(".claude/skills/writer-search/SKILL.md").exists());
}

#[test]
fn unmarked_folder_without_skill_md_is_user_owned() {
    let (_t, root) = vault();
    let dir = root.join(".agents/skills/writer-search");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("notes.txt"), "mine").unwrap();
    let r = sync(&root, Mode::Apply).unwrap();
    let o = r
        .outcomes
        .iter()
        .find(|o| o.dir == ".agents/skills/writer-search")
        .unwrap();
    assert_eq!(o.action, Action::SkippedUserOwned);
    assert!(!dir.join("SKILL.md").exists());
}

#[test]
fn removing_the_marker_adopts_the_skill() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    let md = root.join(".agents/skills/writer-cli/SKILL.md");
    let text = fs::read_to_string(&md).unwrap();
    let adopted: String = text
        .lines()
        .filter(|l| !l.starts_with("writer-managed:"))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(&md, &adopted).unwrap();
    sync(&root, Mode::Apply).unwrap();
    assert_eq!(fs::read_to_string(&md).unwrap(), adopted);
}

#[test]
fn newer_installed_version_is_left_alone() {
    let (_t, root) = vault();
    let dir = root.join(".agents/skills/writer-cli");
    fs::create_dir_all(&dir).unwrap();
    let future = format!(
        "---\nname: writer-cli\ndescription: from the future\nwriter-managed: true\nwriter-skills-version: {}\n---\nnew\n",
        BUNDLE_VERSION + 1
    );
    fs::write(dir.join("SKILL.md"), &future).unwrap();
    let r = sync(&root, Mode::Apply).unwrap();
    assert_eq!(r.outcomes[0].action, Action::SkippedNewer);
    assert_eq!(fs::read_to_string(dir.join("SKILL.md")).unwrap(), future);
    assert!(!dir.join("references").exists());
}

#[test]
fn obsolete_managed_skills_are_removed_but_not_user_files() {
    let (_t, root) = vault();
    let base = root.join(".agents/skills");
    // Managed and obsolete, with a user file next to it.
    let old = base.join("writer-retired");
    fs::create_dir_all(old.join("references")).unwrap();
    fs::write(
        old.join("SKILL.md"),
        "---\nname: writer-retired\nwriter-managed: true\nwriter-skills-version: 1\nwriter-files: \"references/a.md\"\n---\nx\n",
    )
    .unwrap();
    fs::write(old.join("references/a.md"), "a").unwrap();
    fs::write(old.join("mine.txt"), "mine").unwrap();
    // Managed and obsolete, nothing else in it: the folder goes too.
    let clean = base.join("writer-retired-2");
    fs::create_dir_all(&clean).unwrap();
    fs::write(
        clean.join("SKILL.md"),
        "---\nname: x\nwriter-managed: true\n---\nx\n",
    )
    .unwrap();
    // A user's skill and a newer Writer's skill stay.
    let mine = base.join("my-skill");
    fs::create_dir_all(&mine).unwrap();
    fs::write(mine.join("SKILL.md"), "---\nname: my-skill\n---\n").unwrap();
    let newer = base.join("writer-future");
    fs::create_dir_all(&newer).unwrap();
    fs::write(
        newer.join("SKILL.md"),
        format!(
            "---\nname: f\nwriter-managed: true\nwriter-skills-version: {}\n---\n",
            BUNDLE_VERSION + 5
        ),
    )
    .unwrap();

    let r = sync(&root, Mode::Apply).unwrap();
    let removed: Vec<_> = r
        .outcomes
        .iter()
        .filter(|o| o.action == Action::Removed)
        .map(|o| o.dir.as_str())
        .collect();
    assert_eq!(
        removed,
        vec![
            ".agents/skills/writer-retired",
            ".agents/skills/writer-retired-2"
        ]
    );
    assert!(!old.join("SKILL.md").exists());
    assert!(!old.join("references").exists());
    assert_eq!(fs::read_to_string(old.join("mine.txt")).unwrap(), "mine");
    assert!(!clean.exists());
    assert!(mine.join("SKILL.md").exists());
    assert!(newer.join("SKILL.md").exists());
}

#[test]
fn check_mode_reports_without_writing() {
    let (_t, root) = vault();
    let r = sync(&root, Mode::Check).unwrap();
    assert!(!r.applied);
    assert!(actions(&r).iter().all(|a| *a == Action::Installed));
    assert!(snapshot(&root).is_empty());
    assert!(!root.join(".agents").exists());
}

#[test]
fn missing_root_is_an_error() {
    let (_t, root) = vault();
    assert!(sync(&root.join("nope"), Mode::Apply).is_err());
}

// ------------------------------------------------------------- confinement

#[cfg(unix)]
#[test]
fn symlink_out_of_the_vault_is_refused() {
    let (_t, root) = vault();
    let (_o, outside) = vault();
    std::os::unix::fs::symlink(&outside, root.join(".claude")).unwrap();
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(snapshot(&outside).is_empty(), "wrote through the symlink");
    for o in r.outcomes.iter().filter(|o| o.dir.starts_with(".claude/")) {
        assert_eq!(o.action, Action::Error, "{o:?}");
        assert!(o.detail.contains("outside the vault"), "{o:?}");
    }
    assert!(root.join(".agents/skills/writer-cli/SKILL.md").exists());
}

#[cfg(unix)]
#[test]
fn symlinked_skill_folder_out_of_the_vault_is_refused() {
    let (_t, root) = vault();
    let (_o, outside) = vault();
    fs::create_dir_all(root.join(".agents/skills")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join(".agents/skills/writer-cli")).unwrap();
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(snapshot(&outside).is_empty());
    assert_eq!(r.outcomes[0].action, Action::Error);
    assert_eq!(r.outcomes[1].action, Action::Installed);
}

#[cfg(unix)]
fn link(target: &str, at: &Path) {
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, at).unwrap();
}

#[cfg(unix)]
#[test]
fn linked_skills_folder_inside_the_vault_gets_installs_and_updates() {
    let (_t, root) = vault();
    // the user's linked skills folder: both roots -> `LLM-Agents/skills`
    touch(&root, "LLM-Agents/skills/mine/SKILL.md", "# mine\n");
    link("../LLM-Agents/skills", &root.join(".agents/skills"));
    link("../LLM-Agents/skills", &root.join(".claude/skills"));
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(r.problems().next().is_none(), "{r:?}");
    assert_eq!(read(&root, "LLM-Agents/skills/mine/SKILL.md"), "# mine\n");
    assert!(root.join("LLM-Agents/skills/writer-cli/SKILL.md").exists());
    assert!(claude_skills_installed(&root));
    // the second root is the same folder: a no-op
    for o in r.outcomes.iter().filter(|o| o.dir.starts_with(".claude/")) {
        assert_eq!(o.action, Action::UpToDate, "{o:?}");
    }
    for base in [".agents", ".claude"] {
        let m = fs::symlink_metadata(root.join(base).join("skills")).unwrap();
        assert!(m.file_type().is_symlink(), "{base}/skills was replaced");
    }
    // an older install under the link is updated
    let old = read(&root, "LLM-Agents/skills/writer-cli/SKILL.md").replace(
        &format!("{KEY_VERSION}: {BUNDLE_VERSION}"),
        &format!("{KEY_VERSION}: 1"),
    );
    touch(&root, "LLM-Agents/skills/writer-cli/SKILL.md", &old);
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(
        r.outcomes
            .iter()
            .any(|o| o.dir == ".agents/skills/writer-cli" && o.action == Action::Updated),
        "{r:?}"
    );
}

#[cfg(unix)]
#[test]
fn nothing_is_removed_through_a_linked_skills_folder() {
    let (_t, root) = vault();
    link("../LLM-Agents/skills", &root.join(".agents/skills"));
    fs::create_dir_all(root.join("LLM-Agents/skills")).unwrap();
    touch(
        &root,
        "LLM-Agents/skills/writer-gone/SKILL.md",
        &format!("---\nname: writer-gone\n{KEY_MANAGED}: true\n{KEY_VERSION}: 1\n---\n# old\n"),
    );
    // a dropped file of a bundled skill
    sync(&root, Mode::Apply).unwrap();
    let md = read(&root, "LLM-Agents/skills/writer-cli/SKILL.md");
    let with_extra = md.replacen(
        &format!("{KEY_VERSION}: {BUNDLE_VERSION}"),
        &format!("{KEY_VERSION}: 1\n{KEY_FILES}: \"old.md\""),
        1,
    );
    touch(&root, "LLM-Agents/skills/writer-cli/SKILL.md", &with_extra);
    touch(&root, "LLM-Agents/skills/writer-cli/old.md", "old");
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(root.join("LLM-Agents/skills/writer-gone/SKILL.md").exists());
    assert!(root.join("LLM-Agents/skills/writer-cli/old.md").exists());
    assert!(
        r.outcomes.iter().all(|o| o.action != Action::Removed),
        "{r:?}"
    );
}

#[cfg(unix)]
#[test]
fn skills_folder_link_out_of_the_vault_is_refused() {
    let (_t, root) = vault();
    let (_o, outside) = vault();
    link(outside.to_str().unwrap(), &root.join(".agents/skills"));
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(snapshot(&outside).is_empty(), "wrote through the link");
    for o in r.outcomes.iter().filter(|o| o.dir.starts_with(".agents/")) {
        assert_eq!(o.action, Action::Error, "{o:?}");
        assert!(o.detail.contains("outside the vault"), "{o:?}");
    }
}

#[cfg(unix)]
#[test]
fn claude_skills_link_to_agents_skills_coincides() {
    let (_t, root) = vault();
    fs::create_dir_all(root.join(".agents/skills")).unwrap();
    link("../.agents/skills", &root.join(".claude/skills"));
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(r.problems().next().is_none(), "{r:?}");
    for o in &r.outcomes {
        let want = if o.dir.starts_with(".claude/") {
            Action::UpToDate
        } else {
            Action::Installed
        };
        assert_eq!(o.action, want, "{o:?}");
    }
    assert!(claude_skills_installed(&root));
}

#[cfg(unix)]
#[test]
fn whole_claude_folder_link_to_agents_coincides() {
    let (_t, root) = vault();
    fs::create_dir_all(root.join(".agents/skills")).unwrap();
    link(".agents", &root.join(".claude"));
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(r.problems().next().is_none(), "{r:?}");
    assert!(root.join(".claude/skills/writer-cli/SKILL.md").exists());
}

#[cfg(unix)]
#[test]
fn dangling_and_cyclic_skills_links_are_skipped_and_reported() {
    let (_t, root) = vault();
    // dangling: the target does not exist and is not created
    link("../nowhere/skills", &root.join(".agents/skills"));
    // cycle: the link points at its own folder
    link("../.claude", &root.join(".claude/skills"));
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(!root.join("nowhere").exists(), "created a dangling target");
    assert!(!r.changed(), "{r:?}");
    assert!(
        r.outcomes
            .iter()
            .all(|o| o.action == Action::SkippedSymlink),
        "{r:?}"
    );
    assert!(r.problems().next().is_some());
    assert!(!claude_skills_installed(&root));
}

#[cfg(unix)]
#[test]
fn a_link_inside_a_followed_folder_that_dangles_is_skipped() {
    let (_t, root) = vault();
    touch(&root, "LLM-Agents/skills/mine/SKILL.md", "# mine\n");
    link("../LLM-Agents/skills", &root.join(".agents/skills"));
    std::os::unix::fs::symlink("../../nowhere", root.join("LLM-Agents/skills/writer-cli")).unwrap();
    let r = sync(&root, Mode::Apply).unwrap();
    let cli = r
        .outcomes
        .iter()
        .find(|o| o.dir == ".agents/skills/writer-cli")
        .unwrap();
    assert_eq!(cli.action, Action::SkippedSymlink, "{cli:?}");
    assert!(!root.join("nowhere").exists());
    assert!(root
        .join("LLM-Agents/skills/writer-bases/SKILL.md")
        .exists());
}

#[cfg(unix)]
#[test]
fn a_mutual_link_loop_is_skipped_and_reported() {
    let (_t, root) = vault();
    link("../.claude/skills", &root.join(".agents/skills"));
    link("../.agents/skills", &root.join(".claude/skills"));
    let r = sync(&root, Mode::Apply).unwrap();
    assert!(!r.changed(), "{r:?}");
    assert!(
        r.outcomes
            .iter()
            .all(|o| o.action == Action::SkippedSymlink && o.detail.contains("looping")),
        "{r:?}"
    );
}

#[cfg(unix)]
#[test]
fn an_unmarked_skill_of_the_same_name_in_a_linked_target_is_never_touched() {
    let (_t, root) = vault();
    touch(&root, "LLM-Agents/skills/writer-cli/SKILL.md", "mine\n");
    link("../LLM-Agents/skills", &root.join(".agents/skills"));
    let r = sync(&root, Mode::Apply).unwrap();
    assert_eq!(
        read(&root, "LLM-Agents/skills/writer-cli/SKILL.md"),
        "mine\n"
    );
    assert!(r
        .outcomes
        .iter()
        .any(|o| o.dir == ".agents/skills/writer-cli" && o.action == Action::SkippedUserOwned));
}

#[cfg(unix)]
#[test]
fn check_mode_through_a_link_writes_nothing() {
    let (_t, root) = vault();
    fs::create_dir_all(root.join("LLM-Agents/skills")).unwrap();
    link("../LLM-Agents/skills", &root.join(".agents/skills"));
    let r = sync(&root, Mode::Check).unwrap();
    assert!(!r.applied);
    assert!(r
        .outcomes
        .iter()
        .any(|o| o.dir == ".agents/skills/writer-cli" && o.action == Action::Installed));
    assert!(snapshot(&root.join("LLM-Agents")).is_empty());
}

#[cfg(unix)]
#[test]
fn a_dropped_file_below_a_linked_folder_inside_a_skill_is_kept() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    let md = read(&root, ".agents/skills/writer-cli/SKILL.md");
    let old = md.replacen(
        &format!("{KEY_VERSION}: {BUNDLE_VERSION}"),
        &format!("{KEY_VERSION}: 1\n{KEY_FILES}: \"refs/old.md\""),
        1,
    );
    touch(&root, ".agents/skills/writer-cli/SKILL.md", &old);
    touch(&root, "elsewhere/old.md", "keep");
    link(
        "../../../elsewhere",
        &root.join(".agents/skills/writer-cli/refs"),
    );
    sync(&root, Mode::Apply).unwrap();
    assert_eq!(read(&root, "elsewhere/old.md"), "keep");
}

#[cfg(unix)]
#[test]
fn a_per_skill_link_counts_as_installed_and_lists_its_real_path() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    // `.claude/skills/<name>` become links to the `.agents` copies
    for s in all_skills() {
        let at = root.join(".claude/skills").join(s.name);
        fs::remove_dir_all(&at).unwrap();
        link(&format!("../../.agents/skills/{}", s.name), &at);
    }
    assert!(claude_skills_installed(&root));
    let listed = managed_dirs_with_real(&root);
    assert!(listed.contains(&".claude/skills/writer-cli".to_string()));
    assert!(listed.contains(&".agents/skills/writer-cli".to_string()));
    let mut dedup = listed.clone();
    dedup.dedup();
    assert_eq!(listed, dedup);

    // a linked skills folder: the real folder is listed too
    let (_t2, root2) = vault();
    fs::create_dir_all(root2.join("LLM-Agents/skills")).unwrap();
    link("../LLM-Agents/skills", &root2.join(".agents/skills"));
    sync(&root2, Mode::Apply).unwrap();
    assert!(managed_dirs_with_real(&root2).contains(&"LLM-Agents/skills/writer-cli".to_string()));
}

#[cfg(unix)]
#[test]
fn a_bundled_file_that_is_a_link_to_a_note_is_never_written_through() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    touch(&root, "Notes/x.md", "my note\n");
    let at = root.join(".agents/skills/writer-cli/references/commands.md");
    fs::remove_file(&at).unwrap();
    std::os::unix::fs::symlink("../../../../Notes/x.md", &at).unwrap();
    touch(&root, "Notes/x.md", "edited note\n");
    let before = read(&root, ".agents/skills/writer-cli/SKILL.md");
    let r = sync(&root, Mode::Apply).unwrap();
    assert_eq!(read(&root, "Notes/x.md"), "edited note\n");
    assert!(fs::symlink_metadata(&at).unwrap().file_type().is_symlink());
    let o = r
        .outcomes
        .iter()
        .find(|o| o.dir == ".agents/skills/writer-cli")
        .unwrap();
    assert_eq!(o.action, Action::Error, "{o:?}");
    assert!(o.detail.contains("commands.md"), "{o:?}");
    assert_eq!(read(&root, ".agents/skills/writer-cli/SKILL.md"), before);
}

#[cfg(unix)]
#[test]
fn linking_claude_skills_to_agents_skills_does_not_need_the_sidebar_policy() {
    let (_t, root) = vault();
    fs::create_dir_all(root.join(".agents/skills")).unwrap();
    link("../.agents/skills", &root.join(".claude/skills"));
    crate::code_files::with_policy_for_test(crate::code_files::Policy::notes_only(), || {
        let r = sync(&root, Mode::Apply).unwrap();
        assert!(r.problems().next().is_none(), "{r:?}");
        for o in r.outcomes.iter().filter(|o| o.dir.starts_with(".claude/")) {
            assert_eq!(o.action, Action::UpToDate, "{o:?}");
        }
        assert!(claude_skills_installed(&root));
    });
}

#[test]
fn obsidian_and_git_are_never_touched() {
    let (_t, root) = vault();
    fs::create_dir_all(root.join(".obsidian/plugins")).unwrap();
    fs::write(root.join(".obsidian/app.json"), "{}").unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(root.join(".gitignore"), "node_modules\n").unwrap();
    fs::write(root.join("Note.md"), "# Note\n").unwrap();
    let before_obsidian = snapshot(&root.join(".obsidian"));
    let before_git = snapshot(&root.join(".git"));
    sync(&root, Mode::Apply).unwrap();
    sync(&root, Mode::Apply).unwrap();
    assert_eq!(snapshot(&root.join(".obsidian")), before_obsidian);
    assert_eq!(snapshot(&root.join(".git")), before_git);
    assert_eq!(read(&root, ".gitignore"), "node_modules\n");
    assert_eq!(read(&root, "Note.md"), "# Note\n");
    // Only the two skill roots were added at the top level.
    let mut top: Vec<String> = entry_names(&root).unwrap();
    top.sort();
    assert_eq!(
        top,
        vec![
            ".agents",
            ".claude",
            ".git",
            ".gitignore",
            ".obsidian",
            "Note.md"
        ]
    );
}

// ------------------------------------------------------------- concurrency

#[test]
fn concurrent_syncs_converge() {
    let (_t, root) = vault();
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let root = root.clone();
            std::thread::spawn(move || sync(&root, Mode::Apply).unwrap())
        })
        .collect();
    for h in handles {
        let r = h.join().unwrap();
        assert!(r.problems().next().is_none(), "{r:?}");
    }
    assert_all_installed(&root);
    assert!(sync(&root, Mode::Apply)
        .unwrap()
        .outcomes
        .iter()
        .all(|o| o.action == Action::UpToDate));
}

/// Several processes cannot share `SYNC_LOCK`; without it the atomic writes
/// must still leave only complete, correct files.
#[test]
fn unlocked_concurrent_writers_leave_complete_files() {
    let (_t, root) = vault();
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let root = root.clone();
            std::thread::spawn(move || {
                let v = Vault {
                    root,
                    mode: Mode::Apply,
                };
                for _ in 0..20 {
                    for base in SKILL_ROOTS {
                        for s in all_skills() {
                            let o = sync_skill(&v, base, s);
                            assert_ne!(o.action, Action::Error, "{o:?}");
                            assert_ne!(o.action, Action::SkippedUserOwned, "{o:?}");
                        }
                    }
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_all_installed(&root);
    for (rel, _) in snapshot(&root) {
        assert!(!rel.ends_with(".tmp"), "{rel}");
    }
}

// ----------------------------------------------------------- bundle checks

#[test]
fn render_and_marker_roundtrip() {
    for s in all_skills() {
        let f = &s.files[0];
        assert_eq!(f.rel, "SKILL.md");
        let text = render(s, f);
        let m = parse_marker(&text).expect("marker");
        assert_eq!(m.version, Some(BUNDLE_VERSION));
        assert_eq!(m.hash, Some(skill_hash(s)));
        assert_eq!(m.files.len(), s.files.len() - 1);
    }
    assert!(parse_marker("no frontmatter").is_none());
    assert!(parse_marker("---\nname: x\n---\n").is_none());
    assert!(
        parse_marker("---\nwriter-managed: true\n").is_none(),
        "unclosed frontmatter"
    );
    assert!(parse_marker("---\nwriter-managed: false\n---\n").is_none());
}

#[test]
fn bundled_skills_have_valid_frontmatter() {
    for s in all_skills() {
        let src = s.files[0].content;
        let rest = src.strip_prefix("---\n").expect("frontmatter");
        let end = rest.find("\n---\n").expect("closing fence");
        let front = &rest[..end];
        let get = |k: &str| {
            front
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{k}: ")))
                .unwrap_or_else(|| panic!("{} lacks {k}", s.name))
        };
        assert_eq!(get("name"), s.name);
        let d = get("description");
        assert!(
            d.len() > 80 && d.len() <= 1024,
            "{}: description length {}",
            s.name,
            d.len()
        );
        assert!(
            !front.contains(KEY_MANAGED),
            "markers are added at install time"
        );
        assert!(!src.contains('\r'));
    }
}

fn collect(dir: &Path, base: &Path, out: &mut BTreeSet<String>) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            collect(&p, base, out);
        } else {
            out.insert(
                p.strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
}

#[test]
fn bundle_matches_skills_directory() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills");
    let mut on_disk = BTreeSet::new();
    collect(&dir, &dir, &mut on_disk);
    let bundled: BTreeSet<String> = SKILLS
        .iter()
        .flat_map(|s| s.files.iter().map(move |f| format!("{}/{}", s.name, f.rel)))
        .collect();
    assert_eq!(
        on_disk, bundled,
        "src-tauri/skills and managed_skills/bundle.rs disagree (a feature's skills sit in its own folder)"
    );
    for s in all_skills() {
        assert_eq!(s.files[0].rel, "SKILL.md");
    }
}

/// The query role is declared by the skill's owner (core: `writer-search`; the `bases` feature:
/// `writer-bases`) and the line names only what the bundle holds.
#[test]
fn query_skills_follow_the_declaring_skills_and_what_the_bundle_holds() {
    assert_eq!(query_skills(None), ["writer-search", "writer-bases"]);
    let core: Vec<String> = SKILLS.iter().map(|s| s.name.to_string()).collect();
    assert_eq!(query_skills(Some(&core)), ["writer-search"]);
    assert!(query_skills(Some(&[])).is_empty());
    assert!(all_skills()
        .filter(|s| s.query)
        .all(|s| s.files[0].content.contains("writer")));
}

/// The session bundle (ADR 2026-12-01) is made from the same table: every skill of the bundled
/// sources is in it, file by file and byte for byte (so without the vault install's marker).
#[test]
fn the_session_bundle_holds_every_bundled_skill_as_written_in_the_sources() {
    let data = tempfile::tempdir().unwrap();
    let all: Vec<&BundledSkill> = all_skills().collect();
    let (bundle, _) = ensure_bundle(data.path(), &all, Sweep::Startup).unwrap();
    for s in &all {
        for f in s.files {
            let text =
                std::fs::read_to_string(bundle.skills_dir().join(s.name).join(f.rel)).unwrap();
            assert_eq!(text, f.content, "{}/{}", s.name, f.rel);
        }
    }
    let stamp = read_bundle_stamp(data.path()).unwrap();
    assert_eq!(stamp.skills.len(), all.len());
    assert_eq!(stamp.version, BUNDLE_VERSION);
}

/// The view OpenCode gets while Writer's MCP server is wired: every skill of the one bundle as
/// links, except the two whose owners declare them the shell route (ADR 2026-12-01, 2026-12-08).
#[test]
fn the_mcp_skills_view_leaves_out_the_cli_route_skills_and_links_the_rest() {
    let data = tempfile::tempdir().unwrap();
    let all: Vec<&BundledSkill> = all_skills().collect();
    let (bundle, _) = ensure_bundle(data.path(), &all, Sweep::Startup).unwrap();
    let view = mcp_skills_view(&bundle).unwrap().unwrap();
    let kept: Vec<&str> = view.skills().iter().map(String::as_str).collect();
    assert!(!kept.contains(&"writer-cli"));
    assert!(!kept.contains(&"writer-search"));
    assert!(kept.contains(&"writer-python"));
    assert!(kept.contains(&"writer-bases"));
    assert_eq!(kept.len(), all.len() - 2);
    assert_eq!(view.path().parent(), bundle.path().parent());
    for name in &kept {
        let link = view.path().join("skills").join(name);
        let target = fs::canonicalize(&link).unwrap();
        assert_eq!(
            target,
            fs::canonicalize(bundle.skills_dir().join(name)).unwrap()
        );
    }
}

/// A bundle with only the two CLI skills (every skill-contributing feature off) gets an empty
/// view, not the full bundle: the empty selection is a valid answer.
#[test]
fn the_mcp_skills_view_of_only_cli_skills_is_empty_and_real() {
    let data = tempfile::tempdir().unwrap();
    let core: Vec<&BundledSkill> = SKILLS.iter().collect();
    let (bundle, _) = ensure_bundle(data.path(), &core, Sweep::Startup).unwrap();
    let view = mcp_skills_view(&bundle).unwrap().unwrap();
    assert!(view.skills().is_empty());
    assert!(view.path().join("skills").is_dir());
}

/// A bundled skill whose front matter does not parse (an unquoted `: ` in the description is
/// invalid YAML) would list as the bare fallback "Skill" in the slash menu and Skills chip.
#[test]
fn every_bundled_skill_front_matter_parses_with_a_description() {
    for skill in bundle::all() {
        let text = skill.files[0].content;
        let (name, description) = crate::agent::skills::parse_frontmatter(text);
        assert_eq!(name.as_deref(), Some(skill.name), "{}: name", skill.name);
        let description = description.unwrap_or_default();
        assert!(
            !description.is_empty() && description != "Skill",
            "{}: SKILL.md front matter has no parsable description (quote it if it holds ': ')",
            skill.name
        );
    }
}

#[test]
fn bundle_fingerprint_is_current() {
    assert_eq!(
        bundle_fingerprint(),
        bundle::BUNDLE_FINGERPRINT,
        "bundled skill text changed: bump BUNDLE_VERSION in managed_skills/bundle.rs and set BUNDLE_FINGERPRINT to the left value"
    );
}

// ------------------------------------------- docs cannot drift from the CLI

/// Text inside code: fenced lines (cut at ` # `) and inline `code spans`.
fn code_segments(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            out.push(line.split(" # ").next().unwrap().trim().to_string());
        } else {
            for (i, part) in line.split('`').enumerate() {
                if i % 2 == 1 {
                    out.push(part.to_string());
                }
            }
        }
    }
    out
}

fn param_name(tok: &str) -> Option<&str> {
    let tok = tok.trim_start_matches('[');
    let (n, _) = tok.split_once('=')?;
    (!n.is_empty()
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c == '-' || c == '_'))
    .then_some(n)
}

#[test]
fn documented_commands_and_parameters_exist_in_the_registry() {
    let mut checked = 0;
    for s in all_skills() {
        for f in s.files {
            for seg in code_segments(f.content) {
                let toks: Vec<&str> = seg.split_whitespace().collect();
                let Some(at) = toks.iter().position(|t| *t == "writer") else {
                    continue;
                };
                let mut i = at + 1;
                while i < toks.len() && (toks[i].starts_with("vault=") || toks[i].starts_with('['))
                {
                    i += 1;
                }
                let Some(cmd) = toks.get(i) else { continue };
                if cmd.starts_with('<') {
                    continue; // the grammar line, `writer <command> ...`
                }
                let spec = registry::find(cmd).unwrap_or_else(|| {
                    panic!(
                        "{}/{} documents `writer {cmd}`, which is not in cli/registry.rs",
                        s.name, f.rel
                    )
                });
                checked += 1;
                for t in &toks[i + 1..] {
                    if let Some(n) = param_name(t) {
                        assert!(
                            spec.params.iter().any(|p| p.name == n),
                            "{}/{}: `{cmd}` has no parameter {n}= (in `{seg}`)",
                            s.name,
                            f.rel
                        );
                    }
                }
            }
        }
    }
    assert!(
        checked > 25,
        "the scan found only {checked} command examples"
    );
}

#[test]
fn command_reference_lists_every_registry_command_exactly() {
    let doc = skill("writer-cli")
        .files
        .iter()
        .find(|f| f.rel == "references/commands.md")
        .unwrap()
        .content;
    let mut listed: BTreeSet<String> = BTreeSet::new();
    for line in doc.lines().filter(|l| l.starts_with("- `")) {
        let name = line[3..].split('`').next().unwrap().to_string();
        listed.insert(name.clone());
        let spec = registry::find(&name)
            .unwrap_or_else(|| panic!("commands.md lists `{name}`, which is not in the registry"));
        let (params_part, flags_part) = match line.split_once("Flags:") {
            Some((a, b)) => (a, b),
            None => (line, ""),
        };
        let params_part = params_part.split("Params:").nth(1).unwrap_or("");
        for p in spec.params {
            let token = format!("`{}=`", p.name);
            let pos = params_part
                .find(&token)
                .unwrap_or_else(|| panic!("commands.md: `{name}` does not list {token}"));
            let after = &params_part[pos + token.len()..];
            assert_eq!(
                after.starts_with(" (required"),
                p.required,
                "commands.md: `{name}` {token} required mismatch"
            );
        }
        for (f, _) in spec.flags {
            assert!(
                flags_part.contains(&format!("`{}`", crate::cli::args::flag_display(f))),
                "commands.md: `{name}` does not list flag `{f}`"
            );
        }
        // And nothing documented that the command does not take.
        for tok in params_part.split('`').skip(1).step_by(2) {
            if let Some(n) = tok.strip_suffix('=') {
                assert!(
                    spec.params.iter().any(|p| p.name == n),
                    "commands.md: `{name}` documents {n}= which it does not take"
                );
            }
        }
        for tok in flags_part.split('`').skip(1).step_by(2) {
            assert!(
                spec.flags
                    .iter()
                    .any(|(f, _)| crate::cli::args::flag_display(f) == tok),
                "commands.md: `{name}` documents flag `{tok}` which it does not take"
            );
        }
    }
    let all: BTreeSet<String> = registry::shell_commands()
        .map(|c| c.name.to_string())
        .collect();
    assert_eq!(
        listed, all,
        "commands.md and cli/registry.rs list different commands"
    );
}

#[test]
fn base_yaml_examples_parse() {
    let mut n = 0;
    for f in skill("writer-bases").files {
        let mut block: Option<String> = None;
        for line in f.content.lines() {
            if line.trim_start().starts_with("```") {
                match block.take() {
                    Some(yaml) => {
                        crate::bases::document::Document::parse(&yaml)
                            .unwrap_or_else(|e| panic!("{}: {e}\n{yaml}", f.rel));
                        n += 1;
                    }
                    None if line.trim() == "```yaml" => block = Some(String::new()),
                    None => {}
                }
            } else if let Some(b) = block.as_mut() {
                b.push_str(line);
                b.push('\n');
            }
        }
    }
    assert!(n >= 5, "found {n} yaml examples");
}

#[test]
fn managed_dirs_lists_only_marked_skill_folders() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    let marked = root.join(".agents/skills/writer-cli");
    let user = root.join(".agents/skills/mine");
    std::fs::create_dir_all(&marked).unwrap();
    std::fs::create_dir_all(&user).unwrap();
    std::fs::write(
        marked.join("SKILL.md"),
        "---\nname: writer-cli\nwriter-managed: true\nwriter-skills-version: 1\n---\nx\n",
    )
    .unwrap();
    std::fs::write(user.join("SKILL.md"), "---\nname: mine\n---\nx\n").unwrap();
    assert_eq!(
        super::managed_dirs(root),
        vec![".agents/skills/writer-cli".to_string()]
    );
}

// ------------------------------------------------- vault cleanup and migration

/// A `SKILL.md` as Writer installs it: the marker lists the files besides `SKILL.md`.
fn marked(name: &str, version: u32, files: &[&str]) -> String {
    let list = if files.is_empty() {
        String::new()
    } else {
        format!("{KEY_FILES}: \"{}\"\n", files.join(","))
    };
    format!("---\nname: {name}\n{KEY_MANAGED}: true\n{KEY_VERSION}: {version}\n{list}---\nbody\n")
}

fn skill_dirs(root: &Path, base: &str) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(root.join(base))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The injected Trash: records what it was given and moves the file away like the real one
/// (or refuses, to see a file stay). The real Trash is never touched by a test.
struct FakeTrash {
    taken: std::sync::Mutex<Vec<PathBuf>>,
    refuse: bool,
}

impl FakeTrash {
    fn new() -> FakeTrash {
        FakeTrash {
            taken: Default::default(),
            refuse: false,
        }
    }
    fn refusing() -> FakeTrash {
        FakeTrash {
            refuse: true,
            ..FakeTrash::new()
        }
    }
    fn trash(&self, path: &Path) -> Result<(), String> {
        if self.refuse {
            return Err("no trash here".into());
        }
        self.taken.lock().unwrap().push(path.to_path_buf());
        fs::remove_file(path).map_err(|e| e.to_string())
    }
    fn taken(&self) -> Vec<PathBuf> {
        self.taken.lock().unwrap().clone()
    }
}

fn cleanup(root: &Path, t: &FakeTrash) -> Cleanup {
    remove_vault_copies(root, &|p| t.trash(p)).unwrap()
}

/// `config` of the app data folder, as the setting is saved there.
fn set_install(data: &Path, on: Option<bool>) {
    let text = on
        .map(|v| format!("{SETTING_KEY} = {v}\n"))
        .unwrap_or_else(|| "other.setting = 1\n".into());
    fs::write(data.join("config"), text).unwrap();
}

fn job(data: &Path, root: &Path, job: Job, t: &FakeTrash) -> Outcome {
    run_job_with(data, root, &[], job, &|p| t.trash(p)).unwrap()
}

fn migrated(o: Outcome) -> Migration {
    match o {
        Outcome::Migrated(m) => m,
        other => panic!("expected a migration, got {other:?}"),
    }
}

#[test]
fn cleanup_removes_marked_copies_of_every_version_in_both_roots() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    // an older and a newer Writer's copy, with a listed file in a sub-folder
    touch(
        &root,
        ".agents/skills/old/SKILL.md",
        &marked("old", 1, &["references/a.md"]),
    );
    touch(&root, ".agents/skills/old/references/a.md", "a");
    touch(
        &root,
        ".claude/skills/future/SKILL.md",
        &marked("future", BUNDLE_VERSION + 5, &[]),
    );
    let n = all_skills().count();
    let trash = FakeTrash::new();
    let c = cleanup(&root, &trash);
    assert_eq!(
        c,
        Cleanup {
            removed: 2 * n + 2,
            kept: 0,
            failed: 0
        }
    );
    assert!(skill_dirs(&root, ".agents/skills").is_empty());
    assert!(skill_dirs(&root, ".claude/skills").is_empty());
    // what this version installs was deleted; the copies it does not ship went to the Trash
    assert_eq!(trash.taken().len(), 3, "{:?}", trash.taken());
    // a second run finds nothing
    assert_eq!(cleanup(&root, &trash), Cleanup::default());
}

#[test]
fn an_edited_file_goes_to_the_trash_and_an_unchanged_one_is_deleted() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    let name = all_skills().next().unwrap().name;
    let edited = root.join(format!(".agents/skills/{name}/SKILL.md"));
    fs::write(
        &edited,
        format!("{}\nmy note\n", fs::read_to_string(&edited).unwrap()),
    )
    .unwrap();
    let trash = FakeTrash::new();
    let c = cleanup(&root, &trash);
    assert_eq!(c.failed, 0);
    assert_eq!(
        trash.taken(),
        vec![edited.canonicalize().unwrap_or(edited.clone())]
    );
    assert!(skill_dirs(&root, ".agents/skills").is_empty());
}

#[test]
fn a_trash_that_refuses_keeps_the_file_and_counts_it_kept_not_failed() {
    let (_t, root) = vault();
    let d = TempDir::new().unwrap();
    sync(&root, Mode::Apply).unwrap();
    let name = all_skills().next().unwrap().name;
    let edited = root.join(format!(".agents/skills/{name}/SKILL.md"));
    let text = format!("{}\nmy note\n", fs::read_to_string(&edited).unwrap());
    fs::write(&edited, &text).unwrap();
    let t = FakeTrash::refusing();
    let c = cleanup(&root, &t);
    assert_eq!((c.kept, c.failed), (1, 0), "{c:?}");
    assert_eq!(fs::read_to_string(&edited).unwrap(), text, "kept, not lost");
    // it does not hold the migration back: no retry forever
    let m = migrated(job(d.path(), &root, Job::Open, &t));
    assert!(matches!(m, Migration::Done(c) if c.failed == 0), "{m:?}");
    assert!(migration_recorded(d.path(), &root).is_some());
}

#[cfg(unix)]
#[test]
fn cleanup_never_goes_through_a_link_and_keeps_what_only_a_link_reaches() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    // `.claude/skills` is a link to `.agents/skills`, and one skill is linked by name
    fs::remove_dir_all(root.join(".claude/skills")).unwrap();
    std::os::unix::fs::symlink("../.agents/skills", root.join(".claude/skills")).unwrap();
    touch(
        &root,
        "Shared/writer-extra/SKILL.md",
        &marked("writer-extra", 3, &[]),
    );
    std::os::unix::fs::symlink(
        "../../Shared/writer-extra",
        root.join(".agents/skills/writer-extra"),
    )
    .unwrap();
    let n = all_skills().count();
    let c = cleanup(&root, &FakeTrash::new());
    // the bundled copies are `.agents/skills` folders reached by their own path, once each; the
    // marked folder behind the per-skill link is only reachable through a link: kept
    assert_eq!(
        c,
        Cleanup {
            removed: n,
            kept: 1,
            failed: 0
        },
        "{c:?}"
    );
    assert!(root.join("Shared/writer-extra/SKILL.md").is_file());
    assert!(
        fs::symlink_metadata(root.join(".agents/skills/writer-extra"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    // the linked skills folder itself is the user's: it stays
    assert!(fs::symlink_metadata(root.join(".claude/skills"))
        .unwrap()
        .file_type()
        .is_symlink());
}

/// The data-loss guard of ADR 2026-12-02 (3) point 2: with the skills folder itself a link, a
/// marked Writer copy inside the folder it points to is not Writer's to remove, and the user's
/// own skills beside it are never touched.
#[cfg(unix)]
#[test]
fn a_linked_skills_folder_with_a_marked_copy_inside_is_left_whole() {
    let (_t, root) = vault();
    fs::create_dir_all(root.join(".claude")).unwrap();
    let name = all_skills().next().unwrap().name;
    touch(
        &root,
        "LLM-Agents/skills/mine/SKILL.md",
        "---\nname: mine\n---\nmine\n",
    );
    touch(
        &root,
        &format!("LLM-Agents/skills/{name}/SKILL.md"),
        &marked(name, BUNDLE_VERSION, &[]),
    );
    link("../LLM-Agents/skills", &root.join(".agents/skills"));
    link("../LLM-Agents/skills", &root.join(".claude/skills"));
    let before = snapshot(&root.join("LLM-Agents"));
    let trash = FakeTrash::new();
    let c = cleanup(&root, &trash);
    assert_eq!((c.removed, c.failed), (0, 0), "{c:?}");
    assert_eq!(
        snapshot(&root.join("LLM-Agents")),
        before,
        "touched through a link"
    );
    assert!(trash.taken().is_empty());
    for base in [".agents", ".claude"] {
        assert!(fs::symlink_metadata(root.join(base).join("skills"))
            .unwrap()
            .file_type()
            .is_symlink());
    }
}

/// `.claude/skills` linked to a real `.agents/skills`: Writer's marked copy is removed by its own
/// `.agents` path; the user's skills and both folders stay.
#[cfg(unix)]
#[test]
fn a_claude_link_to_agents_skills_removes_the_marked_copy_by_its_own_path_only() {
    let (_t, root) = vault();
    let name = all_skills().next().unwrap().name;
    touch(
        &root,
        ".agents/skills/mine/SKILL.md",
        "---\nname: mine\n---\nmine\n",
    );
    touch(
        &root,
        &format!(".agents/skills/{name}/SKILL.md"),
        &marked(name, BUNDLE_VERSION, &[]),
    );
    link("../.agents/skills", &root.join(".claude/skills"));
    let trash = FakeTrash::new();
    let c = cleanup(&root, &trash);
    assert_eq!((c.removed, c.kept, c.failed), (1, 0, 0), "{c:?}");
    assert_eq!(
        read(&root, ".agents/skills/mine/SKILL.md"),
        "---\nname: mine\n---\nmine\n"
    );
    assert!(!root.join(format!(".agents/skills/{name}")).exists());
    assert!(fs::symlink_metadata(root.join(".claude/skills"))
        .unwrap()
        .file_type()
        .is_symlink());
}

#[cfg(unix)]
#[test]
fn a_link_to_a_folder_that_keeps_an_unlisted_file_stays_with_it() {
    let (_t, root) = vault();
    sync(&root, Mode::Apply).unwrap();
    let name = all_skills().next().unwrap().name;
    let real = format!(".agents/skills/{name}");
    let link = format!(".claude/skills/{name}");
    fs::remove_dir_all(root.join(&link)).unwrap();
    std::os::unix::fs::symlink(format!("../../{real}"), root.join(&link)).unwrap();
    touch(&root, &format!("{real}/notes.txt"), "mine");
    let n = all_skills().count();
    let c = cleanup(&root, &FakeTrash::new());
    assert_eq!(
        c,
        Cleanup {
            removed: 2 * n - 2,
            kept: 1,
            failed: 0
        }
    );
    assert_eq!(read(&root, &format!("{real}/notes.txt")), "mine");
    assert!(
        fs::symlink_metadata(root.join(&link))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the link stays while its folder does"
    );
    assert_eq!(read(&root, &format!("{link}/notes.txt")), "mine");
}

#[cfg(unix)]
#[test]
fn cleanup_keeps_what_is_not_provably_writers() {
    let (_t, root) = vault();
    let (_o, outside) = vault();
    sync(&root, Mode::Apply).unwrap();
    let skill_name = all_skills().next().unwrap().name;
    // unmarked folder, adopted skill (marker removed), unlisted file in a marked folder
    touch(
        &root,
        ".agents/skills/mine/SKILL.md",
        "---\nname: mine\n---\n",
    );
    fs::remove_dir_all(root.join(format!(".claude/skills/{skill_name}"))).unwrap();
    touch(
        &root,
        &format!(".claude/skills/{skill_name}/SKILL.md"),
        "---\nname: adopted\n---\nmine now\n",
    );
    touch(
        &root,
        &format!(".agents/skills/{skill_name}/notes.txt"),
        "user file",
    );
    // a link out of the vault to a folder with a marker
    touch(&outside, "away/SKILL.md", &marked("away", 2, &[]));
    std::os::unix::fs::symlink(outside.join("away"), root.join(".claude/skills/away")).unwrap();
    let n = all_skills().count();
    let c = cleanup(&root, &FakeTrash::new());
    assert_eq!((c.removed, c.kept), (2 * n - 2, 1), "{c:?}");
    assert_eq!(
        read(&root, &format!(".claude/skills/{skill_name}/SKILL.md")),
        "---\nname: adopted\n---\nmine now\n"
    );
    assert_eq!(
        read(&root, &format!(".agents/skills/{skill_name}/notes.txt")),
        "user file"
    );
    assert!(!root
        .join(format!(".agents/skills/{skill_name}/SKILL.md"))
        .exists());
    assert!(root.join(".agents/skills/mine/SKILL.md").exists());
    assert!(
        outside.join("away/SKILL.md").exists(),
        "never out of the vault"
    );
    assert!(fs::symlink_metadata(root.join(".claude/skills/away")).is_ok());
}

#[cfg(unix)]
#[test]
fn cleanup_never_removes_through_a_link_inside_a_skill() {
    let (_t, root) = vault();
    touch(&root, "Notes/real.md", "my note");
    touch(
        &root,
        ".agents/skills/writer-x/SKILL.md",
        &marked("writer-x", 2, &["ref.md"]),
    );
    std::os::unix::fs::symlink(
        "../../../Notes/real.md",
        root.join(".agents/skills/writer-x/ref.md"),
    )
    .unwrap();
    let c = cleanup(&root, &FakeTrash::new());
    assert_eq!((c.removed, c.kept, c.failed), (0, 1, 0));
    assert_eq!(read(&root, "Notes/real.md"), "my note");
}

#[cfg(unix)]
#[test]
fn every_listed_path_is_checked_before_the_first_file_goes() {
    let (_t, root) = vault();
    let (_o, outside) = vault();
    let d = TempDir::new().unwrap();
    touch(&outside, "secret.md", "not Writer's");
    touch(
        &root,
        ".agents/skills/writer-x/SKILL.md",
        &marked("writer-x", 2, &["plain.md", "out.md"]),
    );
    touch(&root, ".agents/skills/writer-x/plain.md", "listed, plain");
    std::os::unix::fs::symlink(
        outside.join("secret.md"),
        root.join(".agents/skills/writer-x/out.md"),
    )
    .unwrap();
    let t = FakeTrash::new();
    let c = cleanup(&root, &t);
    assert_eq!((c.removed, c.kept, c.failed), (0, 1, 0), "{c:?}");
    assert_eq!(
        read(&root, ".agents/skills/writer-x/plain.md"),
        "listed, plain",
        "a plain file listed before the link is kept too"
    );
    assert!(root.join(".agents/skills/writer-x/SKILL.md").exists());
    assert_eq!(read(&outside, "secret.md"), "not Writer's");
    assert!(t.taken().is_empty());
    // a kept folder is not a failure: the migration records
    let m = migrated(job(d.path(), &root, Job::Open, &t));
    assert!(
        matches!(m, Migration::Done(c) if c.kept == 1 && c.failed == 0),
        "{m:?}"
    );
    assert!(migration_recorded(d.path(), &root).is_some());
}

#[test]
fn marker_entries_that_leave_the_folder_touch_nothing_outside_it() {
    for entry in ["../../x", "a/../../x", "/etc/x", "./x"] {
        let (_t, root) = vault();
        touch(
            &root,
            ".agents/skills/writer-t/SKILL.md",
            &marked("writer-t", 2, &[entry]),
        );
        let decoys = [
            ".agents/x",
            ".agents/skills/x",
            ".agents/skills/writer-t/x",
            ".agents/skills/writer-t/a/x",
            "etc/x",
        ];
        for d in decoys {
            touch(&root, d, "keep");
        }
        let t = FakeTrash::new();
        let c = cleanup(&root, &t);
        assert_eq!((c.removed, c.kept, c.failed), (0, 1, 0), "{entry}: {c:?}");
        for d in decoys {
            assert_eq!(read(&root, d), "keep", "{entry}: {d}");
        }
        assert!(
            root.join(".agents/skills/writer-t/SKILL.md").exists(),
            "{entry}: the folder is left whole"
        );
        assert!(t.taken().is_empty(), "{entry}");
    }
}

#[test]
fn install_on_reads_the_file_and_falls_back_to_the_schema_default() {
    let d = TempDir::new().unwrap();
    assert!(!install_on(d.path()), "no file");
    set_install(d.path(), None);
    assert!(!install_on(d.path()), "key absent: the schema default, off");
    set_install(d.path(), Some(true));
    assert!(install_on(d.path()));
    set_install(d.path(), Some(false));
    assert!(!install_on(d.path()));
}

#[test]
fn a_job_acts_on_the_file_as_it_is_when_it_runs_not_on_what_its_caller_knew() {
    let (_t, root) = vault();
    let d = TempDir::new().unwrap();
    let t = FakeTrash::new();
    sync(&root, Mode::Apply).unwrap();
    let before = snapshot(&root);
    // the caller's settings said off when it spawned; the file says on when the job runs
    set_install(d.path(), Some(true));
    for j in [Job::Setting, Job::Open] {
        assert!(matches!(job(d.path(), &root, j, &t), Outcome::Synced(_)));
        assert_eq!(snapshot(&root), before, "nothing removed ({j:?})");
    }
    assert!(
        migration_recorded(d.path(), &root).is_none(),
        "nothing recorded"
    );
    assert!(t.taken().is_empty());
    // and the other way: off now, so the cleanup runs
    set_install(d.path(), Some(false));
    assert!(matches!(job(d.path(), &root, Job::Setting, &t), Outcome::Cleaned(c) if c.removed > 0));
    assert!(skill_dirs(&root, ".agents/skills").is_empty());
    // on again: the copies are installed again
    set_install(d.path(), Some(true));
    job(d.path(), &root, Job::Setting, &t);
    assert_all_installed(&root);
}

#[test]
fn migration_runs_once_and_is_recorded_outside_the_vault() {
    let (_t, root) = vault();
    let d = TempDir::new().unwrap();
    let t = FakeTrash::new();
    sync(&root, Mode::Apply).unwrap();
    let n = all_skills().count();
    let Migration::Done(c) = migrated(job(d.path(), &root, Job::Open, &t)) else {
        panic!("expected a migration");
    };
    assert_eq!(c.removed, 2 * n);
    assert_eq!(
        migration_recorded(d.path(), &root),
        Some(MigrationEntry { removed: 2 * n })
    );
    assert!(d.path().join("agent-skills/migrated.json").exists());
    assert!(
        !root.join("agent-skills").exists() && !root.join(".writer").exists(),
        "the record is not in the vault"
    );
    // copies that come back (an old Writer) are not a new migration
    sync(&root, Mode::Apply).unwrap();
    assert_eq!(
        migrated(job(d.path(), &root, Job::Open, &t)),
        Migration::AlreadyDone
    );
    assert!(root.join(".agents/skills/writer-cli/SKILL.md").exists());
    // another vault is migrated on its own
    let (_t2, other) = vault();
    assert!(matches!(
        migrated(job(d.path(), &other, Job::Open, &t)),
        Migration::Done(_)
    ));
    assert_eq!(
        migration_recorded(d.path(), &root),
        Some(MigrationEntry { removed: 2 * n }),
        "the first record is kept"
    );
}

#[test]
fn two_migrations_at_once_run_one_and_the_record_keeps_its_count() {
    let (_t, root) = vault();
    let d = TempDir::new().unwrap();
    sync(&root, Mode::Apply).unwrap();
    let n = all_skills().count();
    let results: Vec<Migration> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..2)
            .map(|_| {
                s.spawn(|| {
                    let t = FakeTrash::new();
                    migrated(job(d.path(), &root, Job::Open, &t))
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(
        results
            .iter()
            .filter(|m| matches!(m, Migration::Done(_)))
            .count(),
        1,
        "{results:?}"
    );
    assert!(results.contains(&Migration::AlreadyDone));
    assert_eq!(
        migration_recorded(d.path(), &root),
        Some(MigrationEntry { removed: 2 * n })
    );
}

#[cfg(unix)]
#[test]
fn migration_is_not_recorded_after_a_failure_and_retries() {
    use std::os::unix::fs::PermissionsExt;
    let (_t, root) = vault();
    let d = TempDir::new().unwrap();
    let t = FakeTrash::new();
    sync(&root, Mode::Apply).unwrap();
    let locked = root.join(".agents/skills/writer-cli");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let outcome = migrated(job(d.path(), &root, Job::Open, &t));
    // restore first so the temp dir can be cleaned even if an assert fails
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(outcome, Migration::Failed(c) if c.failed == 1),
        "{outcome:?}"
    );
    assert!(
        migration_recorded(d.path(), &root).is_none(),
        "a failure is not recorded"
    );
    assert!(matches!(
        migrated(job(d.path(), &root, Job::Open, &t)),
        Migration::Done(_)
    ));
    assert!(migration_recorded(d.path(), &root).is_some());
    assert!(skill_dirs(&root, ".agents/skills").is_empty());
}

#[test]
fn a_damaged_record_migrates_again_instead_of_failing() {
    let (_t, root) = vault();
    let d = TempDir::new().unwrap();
    touch(d.path(), "agent-skills/migrated.json", "{ not json");
    assert!(matches!(
        migrated(job(d.path(), &root, Job::Open, &FakeTrash::new())),
        Migration::Done(_)
    ));
    assert!(migration_recorded(d.path(), &root).is_some());
}

#[test]
fn the_vault_install_is_off_by_default_and_lives_in_settings_agent() {
    let defaults = crate::config::default_settings();
    assert_eq!(
        defaults.get(SETTING_KEY).and_then(|v| v.as_bool()),
        Some(false)
    );
    let def = crate::config::settings_schema()
        .into_iter()
        .find(|d| d.key == SETTING_KEY)
        .expect("in the schema");
    assert_eq!(def.category, "Agent");
}
