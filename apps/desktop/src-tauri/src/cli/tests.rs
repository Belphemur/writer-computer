//! CLI integration tests: every command is driven through the argument parser
//! (`execute`) against a synthetic vault built in a temp dir, with the index
//! database in a second temp dir. No real vault is ever used.

use super::*;
use std::cell::RefCell;
use std::fs;
use std::rc::Rc;
use tempfile::TempDir;

mod property_set;

struct FakeClipboard(Rc<RefCell<Option<String>>>, bool);

impl Clipboard for FakeClipboard {
    fn copy(&self, text: &str) -> Result<(), String> {
        if self.1 {
            return Err("--copy needs a clipboard tool, but pbcopy was not found in PATH".into());
        }
        *self.0.borrow_mut() = Some(text.to_string());
        Ok(())
    }
}

/// The CLI tests never start the app: `open --launch` has its own tests in `ipc/tests.rs`.
struct NoLauncher;

impl crate::writer_cli::Launcher for NoLauncher {
    fn launch(&self, _: Option<&std::path::Path>) -> Result<(), crate::writer_cli::LaunchError> {
        panic!("a CLI test must not start the app");
    }
}

struct T {
    vault: TempDir,
    data: TempDir,
    clip: Rc<RefCell<Option<String>>>,
}

const BASE: &str = "filters:\n  and:\n    - file.inFolder(\"Projects\")\nproperties:\n  priority:\n    displayName: Prio\nviews:\n  - type: table\n    name: All\n    order:\n      - file.name\n      - status\n      - priority\n      - due\n    sort:\n      - property: priority\n        direction: DESC\n  - type: table\n    name: Active\n    filters:\n      and:\n        - status == \"active\"\n    order:\n      - file.name\n      - tags\n";

impl T {
    fn new() -> T {
        let t = T {
            vault: TempDir::new().unwrap(),
            data: TempDir::new().unwrap(),
            clip: Rc::new(RefCell::new(None)),
        };
        t.write("Home.md", "---\ntags: [index]\n---\n# Home\nSee [[Projects/Alpha]], [[Beta]], [[missing note]].\n- [ ] top task\n");
        t.write("Projects/Alpha.md", "---\nstatus: active\npriority: 2\ndue: 2024-03-01\naliases: [Al]\ntags: [project]\n---\n# Alpha\n## Plan\nplan text\n\n## Notes\nnotes text\nLinks to [[Beta]]. #work\n- [x] done task\n- [/] partial\n");
        t.write(
            "Projects/Beta.md",
            "---\nstatus: done\npriority: 1\n---\n# Beta\nbeta body with the word Needle\n",
        );
        t.write("Archive/Old.md", "old [[Beta]]\n");
        t.write("tasks.base", BASE);
        t.write(".obsidian/app.json", "{}");
        // these tests compare bytes: the vault does not keep the two keys unless a test turns them on
        crate::vault_ops::keep_off_for_test(t.vault.path());
        // the fixture's own `Archive/` folder is ordinary here: the archive is elsewhere unless a
        // test asks for the default (`default_archive`)
        t.set_config("files.archive-folder", "Nowhere");
        t
    }

    /// The default archive folder (`Archive`): the setting unset.
    fn default_archive(&self) {
        let path = self.data.path().join("config");
        let old = fs::read_to_string(&path).unwrap_or_default();
        fs::write(
            path,
            crate::config::remove_key_from_config("files.archive-folder", &old),
        )
        .unwrap();
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.vault.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.vault.path().join(rel)).unwrap()
    }

    fn exists(&self, rel: &str) -> bool {
        self.vault.path().join(rel).exists()
    }

    /// The one environment of these tests (the MCP tests in `tests/property_set.rs` share it).
    fn env(&self, broken_clip: bool) -> Env {
        Env {
            clipboard: Box::new(FakeClipboard(Rc::clone(&self.clip), broken_clip)),
            launcher: Box::new(NoLauncher),
            ..Env::for_tests(Some(self.data.path().to_path_buf()))
        }
    }

    fn run_in(&self, cwd: &std::path::Path, line: &[&str], broken_clip: bool) -> Outcome {
        let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
        execute(&argv, cwd, &self.env(broken_clip))
    }

    fn run(&self, line: &[&str]) -> Outcome {
        self.run_in(self.vault.path(), line, false)
    }

    fn ok(&self, line: &[&str]) -> String {
        let o = self.run(line);
        assert_eq!(o.code, EXIT_OK, "{line:?}: {}", o.stderr);
        o.stdout
    }

    /// Rows of a command's `format=json` list.
    fn count(&self, line: &[&str]) -> usize {
        let mut args = line.to_vec();
        args.push("format=json");
        serde_json::from_str::<Vec<serde_json::Value>>(&self.ok(&args))
            .unwrap()
            .len()
    }

    /// Distinct notes linking to `target` (`file=...`/`path=...`), from `graph:backlinks`.
    fn linking_notes(&self, target: &str) -> usize {
        let v: Vec<serde_json::Value> = serde_json::from_str(&self.ok(&[
            "graph:backlinks",
            target,
            "format=json",
            "limit=1000",
        ]))
        .unwrap();
        v.iter()
            .map(|b| b["source"].as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }

    fn code(&self, line: &[&str]) -> (u8, String) {
        let o = self.run(line);
        (o.code, o.stderr)
    }
}

#[test]
fn usage_errors_exit_2_and_app_control_is_declined() {
    let t = T::new();
    for line in [
        &["files", "bogus=1"][..],
        &["files", "nope"],
        &["files", "--zzz"],
        &["frobnicate"],
        &["vault=x"],
        &["read"],
        &["search"],
        &["search", "query=a", "format=xml"],
        &["property:set", "name=a", "file=Home"],
        &["files", "folder=a", "folder=b"],
    ] {
        let (code, err) = t.code(line);
        assert_eq!(code, EXIT_USAGE, "{line:?}: {err}");
        assert!(err.starts_with("writer: "), "{err}");
    }
    let o = t.run(&["daily"]);
    assert_eq!(
        (o.code, o.stderr.as_str()),
        (2, "Not available in the Writer CLI: daily\n")
    );
    let o = t.run(&["plugin:install", "id=x"]);
    assert_eq!(
        (o.code, o.stderr.as_str()),
        (2, "Not available in the Writer CLI: plugin:install\n")
    );
    let o = t.run(&["vault:open"]);
    assert_eq!(o.code, 2);
    let o = t.run(&["read", "active"]);
    assert_eq!(o.code, 2);
    assert!(o.stderr.contains("Not available in the Writer CLI"));
    assert!(t.ok(&["help", "read"]).contains("Usage: writer"));
    assert_eq!(t.run(&["help", "daily"]).code, 2);
}

#[test]
fn help_and_version() {
    let t = T::new();
    let h = t.ok(&["help"]);
    for c in ["base:query", "property:set", "graph:backlinks", "wordcount"] {
        assert!(h.contains(c), "{c}");
    }
    let h = t.ok(&["help", "base:query"]);
    assert!(h.contains("json | csv | tsv | md | paths"));
    assert!(h.contains("(default json)"));
    assert_eq!(t.ok(&["help", "files"]), t.ok(&["files", "--help"]));
    assert_eq!(
        t.ok(&["version"]),
        format!("writer {}\n", crate::version::build_version())
    );
    // no vault needed
    let nowhere = TempDir::new().unwrap();
    let o = t.run_in(&nowhere.path().join("missing"), &["version"], false);
    assert_eq!(o.code, 0);
}

#[test]
fn vault_and_vaults() {
    let t = T::new();
    let v = t.ok(&["vault"]);
    assert!(v.starts_with("name\t"));
    assert!(
        v.contains("files\t5\n") && v.contains("folders\t2\n"),
        "{v}"
    );
    assert_eq!(t.ok(&["vault", "info=files"]), "5\n");
    assert!(t
        .ok(&["vault", "info=path"])
        .trim_end()
        .ends_with(t.vault.path().file_name().unwrap().to_str().unwrap()));
    assert_eq!(t.run(&["vault", "info=nope"]).code, 2);
    // vaults reads recent_workspaces.json
    assert_eq!(t.ok(&["vaults"]), "");
    let root = t.vault.path().canonicalize().unwrap();
    fs::write(
        t.data.path().join("recent_workspaces.json"),
        serde_json::to_string(&[root.to_string_lossy(), "/gone".into()]).unwrap(),
    )
    .unwrap();
    let name = root.file_name().unwrap().to_str().unwrap().to_string();
    assert_eq!(t.ok(&["vaults"]), format!("{name}\n"));
    assert_eq!(t.ok(&["vaults", "total"]), "1\n");
    let verbose = t.ok(&["vaults", "verbose"]);
    assert!(
        verbose.starts_with(&format!("{name}\t"))
            && verbose.trim_end().ends_with(root.to_str().unwrap())
    );
}

#[test]
fn vault_targeting_by_argument_name_and_cwd() {
    let t = T::new();
    let other = TempDir::new().unwrap();
    let root = t.vault.path().canonicalize().unwrap();
    let vault_arg = format!("vault={}", root.display());
    let o = t.run_in(other.path(), &[&vault_arg, "files", "total"], false);
    assert_eq!((o.code, o.stdout.as_str()), (0, "5\n"));
    // by recent name
    fs::write(
        t.data.path().join("recent_workspaces.json"),
        serde_json::to_string(&[root.to_string_lossy()]).unwrap(),
    )
    .unwrap();
    let name = root.file_name().unwrap().to_str().unwrap();
    let o = t.run_in(
        other.path(),
        &[&format!("vault={name}"), "files", "total"],
        false,
    );
    assert_eq!(o.stdout, "5\n");
    // by id
    let id = vault::vault_id(t.data.path(), &root);
    let o = t.run_in(
        other.path(),
        &[&format!("vault={id}"), "files", "total"],
        false,
    );
    assert_eq!(o.stdout, "5\n");
    // unknown vault
    let o = t.run_in(other.path(), &["vault=nope", "files"], false);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("unknown vault"));
    // cwd inside the vault resolves the vault through `.obsidian`
    let o = t.run_in(&root.join("Projects"), &["files", "total"], false);
    assert_eq!(o.stdout, "5\n");
}

#[test]
fn files_folders_file_folder() {
    let t = T::new();
    assert_eq!(
        t.ok(&["files"]),
        "Archive/Old.md\nHome.md\nProjects/Alpha.md\nProjects/Beta.md\ntasks.base\n"
    );
    assert_eq!(
        t.ok(&["files", "folder=Projects"]),
        "Projects/Alpha.md\nProjects/Beta.md\n"
    );
    assert_eq!(t.ok(&["files", "ext=base"]), "tasks.base\n");
    assert_eq!(t.ok(&["files", "total"]), "5\n");
    assert_eq!(t.ok(&["folders"]), "Archive\nProjects\n");
    assert_eq!(t.ok(&["folders", "total"]), "2\n");
    let f = t.ok(&["file", "file=Alpha"]);
    assert!(
        f.starts_with("path\tProjects/Alpha.md\nname\tAlpha\nextension\tmd\nsize\t"),
        "{f}"
    );
    assert!(f.contains("\ncreated\t") && f.contains("\nmodified\t"));
    assert_eq!(
        t.ok(&["file", "path=Home.md"]).lines().next(),
        Some("path\tHome.md")
    );
    assert_eq!(t.code(&["file", "file=Nope"]).0, 1);
    assert_eq!(t.code(&["file", "path=Nope.md"]).0, 1);
    assert_eq!(t.code(&["file"]).0, 2);
    assert_eq!(t.code(&["file", "file=Home", "path=Home.md"]).0, 2);
    assert_eq!(t.ok(&["folder", "path=Projects", "info=files"]), "2\n");
    assert_eq!(t.ok(&["folder", "path=Projects", "info=folders"]), "0\n");
    assert!(t
        .ok(&["folder", "path=Projects"])
        .starts_with("path\tProjects\nfiles\t2\nfolders\t0\nsize\t"));
    assert_eq!(t.code(&["folder", "path=Missing"]).0, 1);
    assert_eq!(t.code(&["folder", "path=../x"]).0, 1);
}

#[test]
fn read_and_confinement() {
    let t = T::new();
    assert_eq!(t.ok(&["read", "path=Archive/Old.md"]), "old [[Beta]]\n");
    assert_eq!(t.ok(&["read", "file=Old"]), "old [[Beta]]\n");
    for bad in [
        "path=../outside.md",
        "path=.obsidian/app.json",
        "path=/etc/hosts",
    ] {
        assert_eq!(t.code(&["read", bad]).0, 1, "{bad}");
    }
}

#[test]
fn create_variants() {
    let t = T::new();
    assert_eq!(
        t.ok(&["create", "name=Fresh", "content=Hello\\nWorld"]),
        "Created Fresh.md\n"
    );
    assert_eq!(t.read("Fresh.md"), "Hello\nWorld");
    assert_eq!(t.code(&["create", "name=Fresh"]).0, 1);
    assert_eq!(
        t.ok(&["create", "name=Fresh", "content=New", "overwrite"]),
        "Overwrote Fresh.md\n"
    );
    assert_eq!(t.read("Fresh.md"), "New");
    assert_eq!(
        t.ok(&["create", "path=Deep/er/Note.md", "content=x"]),
        "Created Deep/er/Note.md\n"
    );
    assert_eq!(t.ok(&["create"]), "Created Untitled.md\n");
    assert_eq!(t.ok(&["create"]), "Created Untitled 1.md\n");
    // template: text of another note, content appended
    assert_eq!(
        t.ok(&["create", "name=FromTpl", "template=Old", "content=more"]),
        "Created FromTpl.md\n"
    );
    assert_eq!(t.read("FromTpl.md"), "old [[Beta]]\nmore");
    assert_eq!(t.code(&["create", "name=X", "template=NoSuch"]).0, 1);
    // open/newtab: noted on stderr, command continues
    let o = t.run(&["create", "name=Opened", "open", "newtab"]);
    assert_eq!(o.code, 0);
    assert!(o.stderr.contains("open/newtab ignored"));
    assert!(t.exists("Opened.md"));
    // never into .obsidian or outside
    assert_eq!(t.code(&["create", "path=.obsidian/x.md"]).0, 1);
    assert_eq!(t.code(&["create", "path=../x.md"]).0, 1);
    assert!(!t.exists(".obsidian/x.md"));
    assert_eq!(t.code(&["create", "name=a", "path=b"]).0, 2);
}

/// Runs `line` while another program saves "theirs" at `rel`, right before the command's write.
fn run_while_saving(t: &T, rel: &str, line: &[&str]) -> Outcome {
    let path = t.vault.path().canonicalize().unwrap().join(rel);
    let o = crate::cli::testkit::while_another_program_saves(path, "theirs", || t.run(line));
    assert_eq!(t.read(rel), "theirs", "{line:?}");
    o
}

#[test]
fn create_never_replaces_a_note_that_appears_while_it_runs() {
    let t = T::new();
    let o = run_while_saving(&t, "N.md", &["create", "name=N", "content=ours"]);
    assert_eq!(o.code, EXIT_FAIL, "{}", o.stdout);
    let said = "N.md already exists (use the overwrite flag)";
    assert!(o.stderr.contains(said), "{}", o.stderr);
    // a name the command picks itself: the next free one
    let o = run_while_saving(&t, "Untitled.md", &["create", "content=ours"]);
    assert_eq!(o.stdout, "Created Untitled 1.md\n", "{}", o.stderr);
    assert_eq!(t.read("Untitled 1.md"), "ours");
}

#[test]
fn create_with_overwrite_still_replaces_a_note_that_appears_while_it_runs() {
    let t = T::new();
    let path = t.vault.path().canonicalize().unwrap().join("N.md");
    let line = ["create", "name=N", "content=ours", "overwrite"];
    let out = crate::cli::testkit::while_another_program_saves(path, "theirs", || t.ok(&line));
    assert_eq!(out, "Created N.md\n");
    assert_eq!(t.read("N.md"), "ours");
}

#[test]
fn base_create_never_replaces_a_note_that_appears_while_it_runs() {
    let t = T::new();
    t.write(
        "Inbox.base",
        "filters: file.inFolder(\"Projects\")\nviews:\n  - type: table\n    name: T\n",
    );
    let line = ["base:create", "file=Inbox", "name=N", "content=ours"];
    let o = run_while_saving(&t, "Projects/N.md", &line);
    assert_eq!(o.code, EXIT_FAIL, "{}", o.stdout);
    let said = "Projects/N.md already exists";
    assert!(o.stderr.contains(said), "{}", o.stderr);
    let line = ["base:create", "file=Inbox", "content=ours"];
    let o = run_while_saving(&t, "Projects/Untitled.md", &line);
    assert_eq!(o.stdout, "Created Projects/Untitled 1.md\n", "{}", o.stderr);
    assert_eq!(t.read("Projects/Untitled 1.md"), "ours");
}

#[test]
fn append_and_prepend() {
    let t = T::new();
    t.ok(&["append", "path=Archive/Old.md", "content=second"]);
    assert_eq!(t.read("Archive/Old.md"), "old [[Beta]]\nsecond\n");
    t.ok(&["append", "path=Archive/Old.md", "content=!", "inline"]);
    assert_eq!(t.read("Archive/Old.md"), "old [[Beta]]\nsecond\n!");
    t.ok(&["append", "path=Archive/Old.md", "content=next"]);
    assert_eq!(t.read("Archive/Old.md"), "old [[Beta]]\nsecond\n!\nnext\n");
    // prepend lands after the frontmatter
    t.ok(&["prepend", "file=Beta", "content=top line"]);
    assert_eq!(
        t.read("Projects/Beta.md"),
        "---\nstatus: done\npriority: 1\n---\ntop line\n# Beta\nbeta body with the word Needle\n"
    );
    // headings
    t.ok(&[
        "append",
        "file=Alpha",
        "content=added to plan",
        "heading=Plan",
    ]);
    let a = t.read("Projects/Alpha.md");
    assert!(a.contains("plan text\nadded to plan\n\n## Notes"), "{a}");
    t.ok(&[
        "prepend",
        "file=Alpha",
        "content=first in notes",
        "heading=## Notes",
    ]);
    assert!(t
        .read("Projects/Alpha.md")
        .contains("## Notes\nfirst in notes\nnotes text"));
    assert_eq!(
        t.code(&["append", "file=Alpha", "content=x", "heading=Missing"])
            .0,
        1
    );
    assert_eq!(t.code(&["append", "file=Alpha"]).0, 2);
}

#[test]
fn rename_and_move_update_links_everywhere() {
    let t = T::new();
    let out = t.ok(&["move", "file=Beta", "name=Gamma"]);
    assert_eq!(
        out,
        "Renamed Projects/Beta.md -> Projects/Gamma.md (updated 3 links in 3 files)\n"
    );
    assert!(t.exists("Projects/Gamma.md") && !t.exists("Projects/Beta.md"));
    assert!(t
        .read("Home.md")
        .contains("See [[Projects/Alpha]], [[Gamma]], [[missing note]]."));
    assert!(t.read("Projects/Alpha.md").contains("Links to [[Gamma]]."));
    assert_eq!(t.read("Archive/Old.md"), "old [[Gamma]]\n");
    // the index agrees after a fresh refresh
    assert_eq!(t.linking_notes("file=Gamma"), 3);
    // move into another folder: bare links keep resolving, path links change
    t.write("Home.md", "[[Gamma]] and [[Projects/Gamma]]\n");
    let out = t.ok(&["move", "file=Gamma", "to=Archive"]);
    assert!(
        out.starts_with("Moved Projects/Gamma.md -> Archive/Gamma.md"),
        "{out}"
    );
    assert!(t.exists("Archive/Gamma.md"));
    assert_eq!(t.read("Home.md"), "[[Gamma]] and [[Archive/Gamma]]\n");
    // full destination path with a new name
    t.ok(&["move", "path=Archive/Gamma.md", "to=Deep/Delta.md"]);
    assert!(t.exists("Deep/Delta.md"));
    assert_eq!(t.read("Home.md"), "[[Delta]] and [[Deep/Delta]]\n");
    // explicit failures
    assert_eq!(t.code(&["move", "file=Alpha", "to=Archive/Old.md"]).0, 1);
    assert_eq!(t.code(&["move", "file=Alpha", "name=a/b"]).0, 2);
    assert_eq!(t.code(&["move", "file=Alpha", "name=Alpha"]).0, 1);
    assert_eq!(t.code(&["move", "file=Alpha", "to=.obsidian"]).0, 1);
    assert!(!t.exists(".obsidian/Alpha.md"));
}

#[test]
fn move_of_a_chat_note_relinks_only_a_child_owned_by_this_device() {
    let t = T::new();
    // this process's device id (what `writer move` reads from the app data dir)
    fs::write(t.data.path().join("device-id"), "dev-a\nhost\n").unwrap();
    let old_stem = "2026-01-01-0900-old-parent-11111111";
    let new_stem = "2026-01-01-0900-new-parent-11111111";
    let parent = format!(".writer/chats/{old_stem}.md");
    t.write(
        &parent,
        "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-title: Parent\n---\n\nParent body.\n",
    );
    let foreign_path = ".writer/chats/2026-01-02-0900-foreign-child-22222222.md";
    let foreign = format!(
        "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-title: Foreign\nwriter-chat-parent: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\nbranched-from: \"[[{old_stem}]]\"\n---\n\nForeign child.\n"
    );
    t.write(foreign_path, &foreign);
    let own_path = ".writer/chats/2026-01-03-0900-own-child-33333333.md";
    let own = format!(
        "---\nwriter-chat-id: 33333333-3333-4333-8333-333333333333\nwriter-chat-title: Own\nwriter-chat-parent: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\nbranched-from: \"[[{old_stem}]]\"\n---\n\nOwn child.\n"
    );
    t.write(own_path, &own);
    t.ok(&[
        "move",
        &format!("path={parent}"),
        &format!("to=.writer/chats/{new_stem}.md"),
    ]);
    assert!(t.exists(&format!(".writer/chats/{new_stem}.md")));
    assert_eq!(
        t.read(foreign_path),
        foreign,
        "the foreign-owned child is untouched"
    );
    assert!(
        t.read(own_path)
            .contains(&format!("branched-from: \"[[{new_stem}]]\"")),
        "this device's own child is relinked: {}",
        t.read(own_path)
    );
}

#[test]
fn move_refuses_a_foreign_owned_chat_note_and_changes_nothing() {
    let t = T::new();
    fs::write(t.data.path().join("device-id"), "dev-a\nhost\n").unwrap();
    let from = ".writer/chats/2026-01-01-foreign-11111111.md";
    let to = ".writer/chats/2026-01-02-moved-11111111.md";
    let foreign = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\nBody.\n";
    t.write(from, foreign);
    let o = t.run(&["move", &format!("path={from}"), &format!("to={to}")]);
    assert_ne!(o.code, EXIT_OK, "{}", o.stdout);
    assert!(
        o.stderr
            .contains(crate::agent::chat_store::ownership_refused_message()),
        "{}",
        o.stderr
    );
    assert_eq!(t.read(from), foreign);
    assert!(!t.exists(to));
}

#[cfg(unix)]
#[test]
fn move_refuses_a_chat_shaped_symlink_and_changes_nothing() {
    let t = T::new();
    t.write(
        "RealChats/note.md",
        "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\n---\n\nBody.\n",
    );
    fs::create_dir_all(t.vault.path().join("Project")).unwrap();
    std::os::unix::fs::symlink(
        t.vault.path().join("RealChats"),
        t.vault.path().join("Project/.chats"),
    )
    .unwrap();
    let o = t.run(&[
        "move",
        "path=Project/.chats/note.md",
        "to=.writer/chats/out.md",
    ]);
    assert_ne!(o.code, EXIT_OK, "{}", o.stdout);
    assert!(o.stderr.to_lowercase().contains("link"), "{}", o.stderr);
    assert!(t.exists("RealChats/note.md") && !t.exists(".writer/chats/out.md"));
}

#[test]
fn delete_permanent_and_missing() {
    let t = T::new();
    assert_eq!(
        t.ok(&["delete", "file=Old", "permanent"]),
        "Deleted Archive/Old.md\n"
    );
    assert!(!t.exists("Archive/Old.md"));
    assert_eq!(t.code(&["delete", "path=Archive/Old.md", "permanent"]).0, 1);
    assert_eq!(
        t.code(&["delete", "path=.obsidian/app.json", "permanent"])
            .0,
        1
    );
    assert!(t.exists(".obsidian/app.json"));
}

#[test]
fn delete_permanent_on_a_host_goes_to_the_vaults_own_trash() {
    let _host = crate::features::HostGuard::host();
    let t = T::new();
    // a vault with no `.writer` folder refuses and keeps the note
    fs::remove_dir_all(t.vault.path().join(".writer")).unwrap();
    let (code, err) = t.code(&["delete", "file=Old", "permanent"]);
    assert_ne!(code, EXIT_OK, "{err}");
    assert!(t.exists("Archive/Old.md"));
    let (code, err) = t.code(&["delete", "file=Old"]);
    assert_ne!(code, EXIT_OK, "{err}");
    assert!(t.exists("Archive/Old.md"));

    fs::create_dir_all(t.vault.path().join(".writer")).unwrap();
    assert_eq!(
        t.ok(&["delete", "file=Old", "permanent"]),
        "Trashed Archive/Old.md\n"
    );
    assert!(!t.exists("Archive/Old.md"));
    t.write("Archive/New.md", "new");
    assert_eq!(
        t.ok(&["delete", "path=Archive/New.md"]),
        "Trashed Archive/New.md\n"
    );
    assert!(!t.exists("Archive/New.md"));
    let mut kept: Vec<String> = fs::read_dir(t.vault.path().join(".writer/trash"))
        .unwrap()
        .flat_map(|run| fs::read_dir(run.unwrap().path()).unwrap())
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    kept.sort();
    assert_eq!(kept, ["New.md", "Old.md"]);
}

/// Who writes Claude's settings allows itself tools: on a server no tool of Writer's writes them,
/// whatever it calls its destination. On the desktop they are files like any other.
#[test]
fn on_a_server_no_tool_writes_claudes_settings() {
    let moves: [&[&str]; 4] = [
        &[
            "move",
            "path=notes/s.json",
            "to=.claude/settings.local.json",
        ],
        &["move", "path=notes/s.json", "to=P/.claude/settings.json"],
        &["move", "path=notes/settings.json", "to=.claude"],
        &[
            "move",
            "path=notes/s.json",
            "to=.claude",
            "name=settings.local.json",
        ],
    ];
    let inserts: [&[&str]; 3] = [
        &["append", "path=Q/.claude/settings.json", "content=x"],
        &["prepend", "path=Q/.claude/settings.json", "content=x"],
        &[
            "move",
            "path=Q/.claude/settings.json",
            "to=notes/taken.json",
        ],
    ];
    for on_server in [true, false] {
        let _host = on_server.then(crate::features::HostGuard::host);
        for line in moves.iter().chain(&inserts) {
            let t = T::new();
            for (rel, text) in [
                ("notes/s.json", "{}"),
                ("notes/settings.json", "{}"),
                ("Q/.claude/settings.json", "{\"permissions\":{}}"),
            ] {
                t.write(rel, text);
            }
            let (code, err) = t.code(line);
            assert_eq!(code == EXIT_OK, !on_server, "{line:?}: {err}");
            if on_server {
                assert!(err.contains("agent's own permissions"), "{line:?}: {err}");
                assert_eq!(t.read("notes/s.json"), "{}");
                assert_eq!(t.read("notes/settings.json"), "{}");
                assert_eq!(t.read("Q/.claude/settings.json"), "{\"permissions\":{}}");
                assert!(!t.exists(".claude/settings.local.json"), "{line:?}");
                assert!(!t.exists(".claude/settings.json"), "{line:?}");
                assert!(!t.exists("P/.claude/settings.json"), "{line:?}");
            }
        }
    }
}

#[test]
fn search_formats_regex_case_and_limit() {
    let t = T::new();
    assert_eq!(t.ok(&["search", "query=needle"]), "Projects/Beta.md\n");
    assert_eq!(t.ok(&["search", "query=needle", "case"]), "No matches\n");
    assert_eq!(
        t.ok(&["search", "query=Needle", "case"]),
        "Projects/Beta.md\n"
    );
    assert_eq!(
        t.ok(&["search", "query=/pl(an|ain)/"]),
        "Projects/Alpha.md\n"
    );
    assert_eq!(t.ok(&["search", "query=beta", "total"]), "4\n");
    assert_eq!(
        t.ok(&["search", "query=beta", "limit=1"]),
        "Projects/Beta.md\n" // ranked: the file name matches
    );
    assert_eq!(
        t.ok(&["search", "query=alpha", "path=Archive"]),
        "No matches (path=Archive)\n"
    );
    assert_eq!(
        t.ok(&["search", "query=needle", "format=json"]),
        "[\n  \"Projects/Beta.md\"\n]\n"
    );
    assert_eq!(t.code(&["search", "query=/(/"]).0, 1);
    assert_eq!(
        t.ok(&["search:context", "query=needle"]),
        "Projects/Beta.md:6: beta body with the word Needle\n"
    );
    let j: serde_json::Value =
        serde_json::from_str(&t.ok(&["search:context", "query=task", "format=json"])).unwrap();
    assert_eq!(j[0]["path"], "Home.md");
    assert_eq!(j[0]["line"], 6);
    assert_eq!(j[0]["text"], "- [ ] top task");
    assert_eq!(
        t.ok(&["search:context", "query=task", "limit=1"])
            .lines()
            .count(),
        1
    );
}

fn json_of(t: &T, line: &[&str]) -> serde_json::Value {
    serde_json::from_str(&t.ok(line)).unwrap()
}

#[test]
fn search_score_adds_relevance_and_match_and_nothing_without_the_flag() {
    let t = T::new();
    let before = t.ok(&["search", "query=beta"]);
    // text: `score match path`, no header
    let text = t.ok(&["search", "query=beta", "score"]);
    let mut lines = text.lines();
    assert_eq!(lines.next().unwrap(), "1.00 text Projects/Beta.md");
    for l in lines {
        let c: Vec<&str> = l.splitn(3, ' ').collect();
        let s: f64 = c[0].parse().unwrap();
        assert!((0.0..=1.0).contains(&s) && c[1] == "text", "{l}");
    }
    // json: objects, the best one is 1.0
    let j = json_of(&t, &["search", "query=beta", "score", "format=json"]);
    assert_eq!(j[0]["path"], "Projects/Beta.md");
    assert_eq!(j[0]["score"], 1.0);
    assert_eq!(j[0]["match"], "text");
    assert_eq!(j.as_array().unwrap().len(), before.lines().count());
    // the same paths in the same order, with or without the flag
    let paths: Vec<&str> = j
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, before.lines().collect::<Vec<_>>());
    // total is the count, whatever score says
    assert_eq!(t.ok(&["search", "query=beta", "total", "score"]), "4\n");
    // without the flag nothing changed
    assert_eq!(
        t.ok(&["search", "query=needle", "format=json"]),
        "[\n  \"Projects/Beta.md\"\n]\n"
    );
}

#[test]
fn search_score_text_keeps_a_path_with_a_space_whole_and_no_hits_print_nothing() {
    let t = T::new();
    t.write("My Note.md", "quokka\n");
    assert_eq!(
        t.ok(&["search", "query=quokka", "score"]),
        "1.00 text My Note.md\n"
    );
    assert_eq!(
        t.ok(&["search", "query=nothingmatches", "score"]),
        "No matches\n"
    );
    // JSON stays a valid empty result
    assert_eq!(
        t.ok(&["search", "query=nothingmatches", "format=json"]),
        "[]\n"
    );
    // a no-hit message names the scope and the filters, so silence is never a failure
    assert_eq!(
        t.ok(&[
            "search",
            "query=tag:nope OR nothingmatches",
            "path=Projects"
        ]),
        "No matches (path=Projects, tag:nope)\n"
    );
    // a negated filter keeps its minus in the message
    assert_eq!(
        t.ok(&["search", "query=nothingmatches -tag:nope"]),
        "No matches (-tag:nope)\n"
    );
    // a zero-hit regex scan says so too, not nothing
    assert!(t
        .ok(&["search:context", "query=/^## (Zzz|Qqq)/"])
        .starts_with("No matches"));
    // a filter with only negated words is a filter query: listed, never scored as text
    let scored = t.ok(&["search", "query=tag:work -nothingmatches", "score"]);
    assert!(!scored.contains("text"), "{scored}");
}

#[test]
fn search_score_marks_filter_and_regex_queries_as_unranked() {
    let t = T::new();
    let j = json_of(
        &t,
        &["search", "query=path:Projects", "score", "format=json"],
    );
    assert_eq!(j.as_array().unwrap().len(), 2);
    for h in j.as_array().unwrap() {
        assert_eq!(h["match"], "filter");
        assert!(h["score"].is_null());
    }
    let text = t.ok(&["search", "query=path:Projects", "score"]);
    assert!(text.lines().all(|l| l.starts_with("- filter ")), "{text}");
    assert_eq!(text.lines().count(), 2);
    assert_eq!(
        t.ok(&["search", "query=/pl(an|ain)/", "score"]),
        "- regex Projects/Alpha.md\n"
    );
    let j = json_of(
        &t,
        &["search", "query=/pl(an|ain)/", "score", "format=json"],
    );
    assert_eq!(j[0]["path"], "Projects/Alpha.md");
    assert_eq!(j[0]["match"], "regex");
    assert!(j[0]["score"].is_null());
}

#[test]
fn search_context_score_carries_the_files_relevance() {
    let t = T::new();
    assert_eq!(
        t.ok(&["search:context", "query=needle", "score"]),
        "1.00 text Projects/Beta.md:6: beta body with the word Needle\n"
    );
    assert_eq!(
        t.ok(&["search:context", "query=/needle/", "score"]),
        "- regex Projects/Beta.md:6: beta body with the word Needle\n"
    );
    let j = json_of(
        &t,
        &["search:context", "query=task", "score", "format=json"],
    );
    assert_eq!(j[0]["line"], 6);
    assert_eq!(j[0]["match"], "text");
    assert_eq!(j[0]["score"], 1.0);
    // a filters-only query has no lines, so nothing to score
    assert_eq!(
        t.ok(&["search:context", "query=path:Projects", "score"]),
        "No lines: the query has no words to find (filters and where= only select files); add a word, or use search to list the files\n"
    );
    // unchanged without the flag
    let j = json_of(&t, &["search:context", "query=task", "format=json"]);
    assert!(j[0].get("score").is_none() && j[0].get("match").is_none());
}

#[test]
fn search_score_denominator_is_the_best_hit_of_the_whole_query_not_of_a_page() {
    let t = T::new();
    // More notes than one index page (SEARCH_PAGE); the best have five terms, the rest one.
    for i in 0..230 {
        let n = i % 5 + 1;
        t.write(
            &format!("Zoo/Note{i:03}.md"),
            &format!("{}{}\n", "zebra ".repeat(n), "filler ".repeat(20 - n)),
        );
    }
    let all = json_of(
        &t,
        &["search", "query=zebra", "score", "format=json", "path=Zoo"],
    );
    let all = all.as_array().unwrap();
    assert_eq!(all.len(), 230);
    assert_eq!(all[0]["score"], 1.0);
    assert!(
        all[210]["score"].as_f64().unwrap() < 1.0,
        "page two was normalised on its own"
    );
    let few = json_of(
        &t,
        &[
            "search",
            "query=zebra",
            "score",
            "format=json",
            "path=Zoo",
            "limit=5",
        ],
    );
    assert_eq!(few.as_array().unwrap()[..], all[..5]);
}

#[test]
fn search_uses_the_full_text_index_with_its_query_language() {
    let t = T::new();
    // Ranked, whole words (no substring), prefix with `*`, phrases, exclusion, OR.
    assert_eq!(t.ok(&["search", "query=needl"]), "No matches\n");
    assert_eq!(t.ok(&["search", "query=needl*"]), "Projects/Beta.md\n");
    assert_eq!(
        t.ok(&["search", "query=\"\"beta body\"\""]),
        "Projects/Beta.md\n"
    );
    assert_eq!(t.ok(&["search", "query=\"\"body beta\"\""]), "No matches\n");
    assert_eq!(
        t.ok(&[
            "search",
            "query=beta -needle",
            "format=json",
            "path=Projects"
        ]),
        "[\n  \"Projects/Alpha.md\"\n]\n"
    );
    assert_eq!(t.ok(&["search", "query=needle OR partial", "total"]), "2\n");
    assert_eq!(t.ok(&["search", "query=tag:project plan", "total"]), "1\n");
    // Odd input is data, never an index error.
    assert_eq!(t.ok(&["search", "query=NEAR(", "total"]), "0\n");
    assert_eq!(t.ok(&["search", "query=!!!", "total"]), "0\n");
    // Frontmatter values are searchable.
    assert_eq!(t.ok(&["search", "query=active"]), "Projects/Alpha.md\n");
    // search:context goldens: text, json, case, limit, path.
    assert_eq!(
        t.ok(&["search:context", "query=beta", "path=Projects"]),
        "Projects/Beta.md:5: # Beta\nProjects/Beta.md:6: beta body with the word Needle\nProjects/Alpha.md:14: Links to [[Beta]]. #work\n"
    );
    assert_eq!(
        t.ok(&["search:context", "query=needle", "format=json"]),
        "[\n  {\n    \"path\": \"Projects/Beta.md\",\n    \"line\": 6,\n    \"text\": \"beta body with the word Needle\"\n  }\n]\n"
    );
    assert_eq!(
        t.ok(&["search:context", "query=needle", "case"]),
        "No matches\n"
    );
    // A query of filters alone has no lines to show: nothing, without paging through the vault.
    assert!(t
        .ok(&["search:context", "query=tag:x"])
        .starts_with("No lines:"));
    assert!(!crate::index::has_text_terms("tag:x").unwrap());
    assert!(!crate::index::has_text_terms("-kind:pdf").unwrap());
    assert!(crate::index::has_text_terms("tag:x word").unwrap());
    assert_eq!(
        t.ok(&["search:context", "query=Needle", "case"]),
        "Projects/Beta.md:6: beta body with the word Needle\n"
    );
    assert_eq!(
        t.ok(&["search:context", "query=beta", "limit=2"])
            .lines()
            .count(),
        2
    );
    // Regex mode is still the explicit /.../ form.
    assert_eq!(
        t.ok(&["search:context", "query=/^# B/"]),
        "Projects/Beta.md:5: # Beta\n"
    );
}

#[test]
fn search_filters_by_kind_and_ext_and_places_pdf_and_drawing_lines() {
    let t = T::new();
    t.write("tools/run.py", "def beta_helper():\n    return 'needle'\n");
    t.write(
        "Drawings/Arch.excalidraw",
        r#"{"type":"excalidraw","version":2,"elements":[{"id":"a","type":"text","text":"beta lighthouse"}],"appState":{},"files":{}}"#,
    );
    let pdf =
        crate::features::pdf::fixture_pdf(&["first sheet", "needle in the second sheet"], None);
    fs::create_dir_all(t.vault.path().join("Papers")).unwrap();
    fs::write(t.vault.path().join("Papers/Report.pdf"), pdf).unwrap();
    // a PDF is found by a word only it holds, and the kind and extension narrow a query
    assert_eq!(
        t.ok(&["search", "query=second sheet"]),
        "Papers/Report.pdf\n"
    );
    assert_eq!(
        t.ok(&["search", "query=needle kind:pdf"]),
        "Papers/Report.pdf\n"
    );
    assert_eq!(
        t.ok(&["search", "query=needle kind:code"]),
        "tools/run.py\n"
    );
    assert_eq!(t.ok(&["search", "query=needle ext:py"]), "tools/run.py\n");
    assert_eq!(
        t.ok(&["search", "query=needle -kind:code -kind:pdf"]),
        "Projects/Beta.md\n"
    );
    assert_eq!(
        t.ok(&["search", "query=lighthouse kind:drawing"]),
        "Drawings/Arch.excalidraw\n"
    );
    // an unknown kind is an error that names the known ones
    let (code, err) = t.code(&["search", "query=needle kind:spreadsheet"]);
    assert_ne!(code, EXIT_OK);
    assert!(
        err.contains("spreadsheet") && err.contains("pdf") && err.contains("note"),
        "{err}"
    );
    // lines: a file line, a PDF page, a drawing's text (no place to go to)
    assert_eq!(
        t.ok(&["search:context", "query=needle kind:code"]),
        "tools/run.py:2:     return 'needle'\n"
    );
    assert_eq!(
        t.ok(&["search:context", "query=needle kind:pdf"]),
        "Papers/Report.pdf:p2: needle in the second sheet\n"
    );
    assert_eq!(
        t.ok(&["search:context", "query=lighthouse kind:drawing"]),
        "Drawings/Arch.excalidraw: beta lighthouse\n"
    );
    let json = t.ok(&["search:context", "query=needle kind:pdf", "format=json"]);
    assert!(
        json.contains("\"page\": 2") && !json.contains("\"line\""),
        "{json}"
    );
}

#[test]
fn properties_commands() {
    let t = T::new();
    assert_eq!(
        t.ok(&["properties"]),
        "- aliases\n- due\n- priority\n- status\n- tags\n"
    );
    assert_eq!(
        t.ok(&["properties", "counts", "sort=count"]),
        "priority: 2\nstatus: 2\ntags: 2\naliases: 1\ndue: 1\n"
    );
    assert_eq!(
        t.ok(&["properties", "format=tsv", "counts", "name=status"]),
        "status\t2\n"
    );
    assert_eq!(t.ok(&["properties", "total"]), "5\n");
    let j: serde_json::Value =
        serde_json::from_str(&t.ok(&["properties", "format=json", "counts"])).unwrap();
    assert_eq!(j[3], serde_json::json!({"name": "status", "count": 2}));
    // one file
    assert_eq!(
        t.ok(&["properties", "file=Alpha"]),
        "status: active\npriority: 2\ndue: 2024-03-01\naliases:\n  - Al\ntags:\n  - project\n"
    );
    assert_eq!(
        t.ok(&["properties", "file=Beta", "format=json"]),
        "{\n  \"status\": \"done\",\n  \"priority\": 1\n}\n"
    );
    assert_eq!(
        t.ok(&["properties", "file=Beta", "format=tsv"]),
        "status\tdone\npriority\t1\n"
    );
    assert_eq!(t.code(&["properties", "file=Beta", "counts"]).0, 2);
}

#[test]
fn properties_types_flag_shows_relationships() {
    let t = T::new();
    t.write(
        "People/Ann.md",
        "---\nmanager: \"[[Home]]\"\nteam:\n  - \"[[Home]]\"\n  - \"[[Beta|B]]\"\n---\n",
    );
    t.write(
        "People/Bob.md",
        "---\nmanager: \"[[Ann]]\"\nteam: []\n---\n",
    );
    let out = t.ok(&["properties", "types", "format=tsv"]);
    assert!(out.contains("manager\trelationships\n"), "{out}");
    assert!(out.contains("team\trelationships\n"), "{out}");
    assert!(
        out.contains("status\ttext\n") && out.contains("priority\tnumber\n"),
        "{out}"
    );
    assert!(out.contains("tags\ttags\n"), "{out}");
    let j: serde_json::Value =
        serde_json::from_str(&t.ok(&["properties", "types", "counts", "name=team", "format=json"]))
            .unwrap();
    assert_eq!(
        j[0],
        serde_json::json!({"name": "team", "count": 2, "type": "relationships"})
    );
    // without the flag nothing changes
    assert!(!t.ok(&["properties"]).contains("relationships"));
}

#[test]
fn property_set_read_remove_round_trips() {
    let t = T::new();
    let original = t.read("Projects/Beta.md");
    assert_eq!(
        t.ok(&["property:set", "file=Beta", "name=status", "value=review"]),
        "Set status in Projects/Beta.md (text)\n"
    );
    assert_eq!(
        t.read("Projects/Beta.md"),
        original.replace("status: done", "status: review")
    );
    assert_eq!(
        t.ok(&["property:read", "file=Beta", "name=status"]),
        "review\n"
    );
    // type= and keeping the existing type
    t.ok(&["property:set", "file=Beta", "name=priority", "value=5"]);
    assert!(t.read("Projects/Beta.md").contains("priority: 5\n"));
    assert_eq!(
        t.code(&["property:set", "file=Beta", "name=priority", "value=high"])
            .0,
        1
    );
    assert!(t.read("Projects/Beta.md").contains("priority: 5\n"));
    t.ok(&[
        "property:set",
        "file=Beta",
        "name=due",
        "value=2024-05-06",
        "type=date",
    ]);
    t.ok(&[
        "property:set",
        "file=Beta",
        "name=done",
        "value=true",
        "type=checkbox",
    ]);
    t.ok(&[
        "property:set",
        "file=Beta",
        "name=tags",
        "value=a, b",
        "type=list",
    ]);
    t.ok(&["property:set", "file=Beta", "name=note", "value=has: colon"]);
    let after = t.read("Projects/Beta.md");
    assert!(
        after.contains(
            "due: 2024-05-06\ndone: true\ntags:\n  - a\n  - b\nnote: \"has: colon\"\n---\n"
        ),
        "{after}"
    );
    assert_eq!(t.ok(&["property:read", "file=Beta", "name=tags"]), "a\nb\n");
    // list value keeps list type without type=
    t.ok(&["property:set", "file=Beta", "name=tags", "value=x,y,z"]);
    assert_eq!(
        t.ok(&["property:read", "file=Beta", "name=tags"]),
        "x\ny\nz\n"
    );
    for n in ["status", "priority", "due", "done", "tags", "note"] {
        t.ok(&["property:remove", "file=Beta", &format!("name={n}")]);
    }
    assert_eq!(
        t.read("Projects/Beta.md"),
        original.replace("status: done\npriority: 1\n", "")
    );
    assert_eq!(t.code(&["property:read", "file=Beta", "name=status"]).0, 1);
    assert_eq!(
        t.code(&["property:remove", "file=Beta", "name=status"]).0,
        1
    );
    // creates the frontmatter block when missing
    t.ok(&[
        "property:set",
        "path=Archive/Old.md",
        "name=reviewed",
        "value=yes",
    ]);
    assert_eq!(
        t.read("Archive/Old.md"),
        "---\nreviewed: \"yes\"\n---\nold [[Beta]]\n"
    );
    // non-markdown targets and unparsable frontmatter are refused, file untouched
    assert_eq!(
        t.code(&["property:set", "path=tasks.base", "name=a", "value=b"])
            .0,
        1
    );
    t.write("Broken.md", "---\nkey: [oops\n---\nbody\n");
    let (code, err) = t.code(&["property:set", "path=Broken.md", "name=a", "value=b"]);
    assert_eq!(code, 1);
    assert!(err.contains("cannot be parsed"), "{err}");
    assert_eq!(t.read("Broken.md"), "---\nkey: [oops\n---\nbody\n");
}

const SKILL: &str = "---\n# a skill\nname: demo\nmetadata:\n  author: ada # who\n  version: 1\n  flags:\n    beta: true\nlicense: MIT\n---\nbody\n";

#[test]
fn property_set_read_remove_reach_nested_keys_by_dotted_path() {
    let t = T::new();
    t.write("Skills/demo.md", SKILL);
    let set = |name: &str, value: &str| {
        t.ok(&[
            "property:set",
            "path=Skills/demo.md",
            &format!("name={name}"),
            &format!("value={value}"),
        ])
    };
    // one key changes, the type of the existing value is kept (a number stays a number)
    set("metadata.version", "2");
    assert_eq!(
        t.read("Skills/demo.md"),
        SKILL.replace("version: 1", "version: 2")
    );
    assert_eq!(
        t.ok(&[
            "property:read",
            "path=Skills/demo.md",
            "name=metadata.version"
        ]),
        "2\n"
    );
    assert_eq!(
        t.code(&[
            "property:set",
            "path=Skills/demo.md",
            "name=metadata.version",
            "value=two"
        ])
        .0,
        1,
        "a text value for a number is refused like at the top level"
    );
    // a level-2 key, a comment kept, a new key added at the end of its map
    set("metadata.flags.beta", "false");
    set("metadata.author", "grace");
    set("metadata.homepage", "x");
    let want = SKILL
        .replace("version: 1", "version: 2")
        .replace("beta: true", "beta: false")
        .replace("author: ada # who", "author: grace # who")
        .replace("license: MIT", "homepage: x\nlicense: MIT")
        .replace("homepage", "  homepage");
    assert_eq!(t.read("Skills/demo.md"), want);
    assert_eq!(
        t.ok(&[
            "property:read",
            "path=Skills/demo.md",
            "name=metadata.flags.beta"
        ]),
        "false\n"
    );
    // the whole map still reads as one value
    assert!(t
        .ok(&["property:read", "path=Skills/demo.md", "name=metadata"])
        .contains("\"homepage\":\"x\""));
    // remove: one key, then the rest of the file is as it was
    t.ok(&[
        "property:remove",
        "path=Skills/demo.md",
        "name=metadata.homepage",
    ]);
    t.ok(&[
        "property:remove",
        "path=Skills/demo.md",
        "name=metadata.flags.beta",
    ]);
    assert!(t.read("Skills/demo.md").contains("  flags: {}\n"));
    // a missing nested key and a too deep one are refused, the file untouched
    let before = t.read("Skills/demo.md");
    assert_eq!(
        t.code(&[
            "property:remove",
            "path=Skills/demo.md",
            "name=metadata.nope"
        ])
        .0,
        1
    );
    assert_eq!(
        t.code(&["property:read", "path=Skills/demo.md", "name=metadata.nope"])
            .0,
        1
    );
    assert_eq!(t.read("Skills/demo.md"), before);
}

#[test]
fn an_exact_dotted_property_name_wins_over_a_nested_key() {
    let t = T::new();
    let note = "---\nmetadata:\n  version: 1\nmetadata.version: top\n---\nbody\n";
    t.write("Skills/dots.md", note);
    assert_eq!(
        t.ok(&[
            "property:read",
            "path=Skills/dots.md",
            "name=metadata.version"
        ]),
        "top\n"
    );
    t.ok(&[
        "property:set",
        "path=Skills/dots.md",
        "name=metadata.version",
        "value=new",
    ]);
    assert_eq!(
        t.read("Skills/dots.md"),
        note.replace("version: top", "version: new")
    );
    t.ok(&[
        "property:remove",
        "path=Skills/dots.md",
        "name=metadata.version",
    ]);
    assert_eq!(
        t.read("Skills/dots.md"),
        "---\nmetadata:\n  version: 1\n---\nbody\n"
    );
    // a dotted name whose first part is not a map is an ordinary new property
    t.ok(&["property:set", "path=Skills/dots.md", "name=a.b", "value=1"]);
    // (a bare JSON number with no known type is a number, `property:set`'s value rule)
    assert!(t.read("Skills/dots.md").contains("a.b: 1\n"));
}

#[test]
fn aliases_property_tags_and_tag() {
    let t = T::new();
    assert_eq!(
        t.ok(&["property:read", "file=Alpha", "name=aliases"]),
        "Al\n"
    );
    assert_eq!(t.code(&["property:read", "file=Beta", "name=aliases"]).0, 1);
    assert_eq!(t.ok(&["tags"]), "#index\n#project\n#work\n");
    assert_eq!(
        t.ok(&["tags", "counts"]),
        "#index\t1\n#project\t1\n#work\t1\n"
    );
    assert_eq!(
        t.ok(&["tags", "format=csv", "counts"]),
        "#index,1\n#project,1\n#work,1\n"
    );
    let j: serde_json::Value =
        serde_json::from_str(&t.ok(&["tags", "format=json", "counts"])).unwrap();
    assert_eq!(j[2], serde_json::json!({"tag": "#work", "count": 1}));
    assert_eq!(t.ok(&["tags", "total"]), "3\n");
    assert_eq!(t.ok(&["tags", "file=Alpha"]), "#project\n#work\n");
    assert_eq!(t.ok(&["tag", "name=#work"]), "#work\t1\n");
    assert_eq!(
        t.ok(&["tag", "name=work", "verbose"]),
        "#work\t1\nProjects/Alpha.md\n"
    );
    assert_eq!(t.ok(&["tag", "name=project", "total"]), "1\n");
}

#[test]
fn tasks_list_and_filter() {
    let t = T::new();
    assert_eq!(
        t.ok(&["tasks"]),
        "Home.md:6: [ ] top task\nProjects/Alpha.md:15: [x] done task\nProjects/Alpha.md:16: [/] partial\n"
    );
    assert_eq!(t.ok(&["tasks", "todo", "total"]), "2\n");
    assert_eq!(
        t.ok(&["tasks", "done"]),
        "Projects/Alpha.md:15: [x] done task\n"
    );
    assert_eq!(
        t.ok(&["tasks", "status=/"]),
        "Projects/Alpha.md:16: [/] partial\n"
    );
    assert_eq!(
        t.ok(&["tasks", "file=Alpha", "verbose"]),
        "Projects/Alpha.md\n  15: [x] done task\n  16: [/] partial\n"
    );
    assert_eq!(
        t.ok(&["tasks", "format=tsv", "done"]),
        "Projects/Alpha.md\t15\tx\tdone task\n"
    );
    let j: serde_json::Value =
        serde_json::from_str(&t.ok(&["tasks", "format=json", "todo"])).unwrap();
    assert_eq!(
        j[0],
        serde_json::json!({"path": "Home.md", "line": 6, "status": " ", "text": "top task"})
    );
    assert_eq!(t.code(&["tasks", "done", "todo"]).0, 2);
}

#[test]
fn task_add_done_edit_and_filtered_listing() {
    let t = T::new();
    // add: one line appended to the inbox, created on first use
    let out = t.ok(&[
        "task:add",
        "text=Pay rent",
        "due=2024-03-20",
        "priority=high",
    ]);
    assert_eq!(out, "Added Tasks.md:1\n");
    assert_eq!(
        t.read("Tasks.md"),
        "- [ ] Pay rent \u{1F4C5} 2024-03-20 \u{23EB}\n"
    );
    t.ok(&["task:add", "text=Call", "path=Inbox/More.md"]);
    assert_eq!(t.read("Inbox/More.md"), "- [ ] Call\n");
    assert_eq!(t.code(&["task:add", "text= ", "due=2024-03-20"]).0, 1);
    assert_eq!(t.code(&["task:add", "text=x", "due=2024-13-45"]).0, 1);
    // edit: only the named tokens change; clear removes one
    t.ok(&[
        "task:edit",
        "ref=Tasks.md:1",
        "due=2024-04-01",
        "recurrence=every week",
    ]);
    let line = t.read("Tasks.md");
    assert!(
        line.starts_with("- [ ] Pay rent")
            && line.contains("2024-04-01")
            && line.contains("every week"),
        "{line}"
    );
    assert!(
        line.contains('\u{23EB}') && !line.contains("2024-03-20"),
        "{line}"
    );
    t.ok(&["task:edit", "ref=Tasks.md:1", "clear=priority"]);
    assert!(!t.read("Tasks.md").contains('\u{23EB}'));
    assert_eq!(t.code(&["task:edit", "ref=Tasks.md:1"]).0, 2);
    // done: a recurring task writes its next occurrence above the completed line
    t.ok(&["task:done", "ref=Tasks.md:1"]);
    let text = t.read("Tasks.md");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(
        lines[0].starts_with("- [ ] Pay rent") && lines[0].contains("2024-04-08"),
        "{text}"
    );
    assert!(
        lines[1].starts_with("- [x] Pay rent") && lines[1].contains('\u{2705}'),
        "{text}"
    );
    // status=: reopen a done task (the done date goes), a custom symbol, a name, an unknown one
    t.write(
        "S.md",
        "- [x] Done one \u{2705} 2024-03-01\n- [ ] Open one\n- [ ] Third\n",
    );
    t.ok(&["task:edit", "ref=S.md:1", "status=todo"]);
    assert_eq!(t.read("S.md").lines().next().unwrap(), "- [ ] Done one");
    t.ok(&["task:edit", "ref=S.md:2", "status=/"]);
    assert_eq!(t.read("S.md").lines().nth(1).unwrap(), "- [/] Open one");
    t.ok(&["task:edit", "ref=S.md:2", "status=cancelled"]);
    assert!(t
        .read("S.md")
        .lines()
        .nth(1)
        .unwrap()
        .starts_with("- [-] Open one"));
    t.ok(&["task:edit", "ref=S.md:3", "status=in-progress"]);
    assert_eq!(t.read("S.md").lines().nth(2).unwrap(), "- [/] Third");
    t.ok(&["task:edit", "ref=S.md:3", "status=x", "due=2024-05-01"]);
    assert!(t
        .read("S.md")
        .lines()
        .nth(2)
        .unwrap()
        .starts_with("- [x] Third"));
    let before = t.read("S.md");
    let (code, err) = t.code(&["task:edit", "ref=S.md:3", "status=nope"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("valid:") && err.contains("done") && err.contains("in-progress"),
        "{err}"
    );
    assert_eq!(t.read("S.md"), before);
    // a stale or non-task line is refused and nothing is written
    let before = t.read("Tasks.md");
    assert_eq!(t.code(&["task:done", "ref=Tasks.md:99"]).0, 1);
    assert_eq!(t.read("Tasks.md"), before);
}

#[test]
fn tasks_filter_runs_a_bases_expression_over_task_rows() {
    let t = T::new();
    t.write(
        "Work.md",
        "- [ ] A \u{1F4C5} 2024-03-01\n- [ ] B \u{1F4C5} 2024-05-01\n- [x] C \u{1F4C5} 2024-03-02\n- [ ] D\n",
    );
    let o = t.ok(&[
        "tasks",
        "filter=!task.checked && task.due != null",
        "sort=task.due",
        "format=tsv",
    ]);
    let rows: Vec<&str> = o.lines().filter(|l| l.starts_with("Work.md")).collect();
    assert_eq!(rows.len(), 2, "{o}");
    assert!(rows[0].contains("A") && rows[1].contains("B"), "{o}");
    let o = t.ok(&["tasks", "filter=task.checked", "file=Work", "total"]);
    assert_eq!(o, "1\n");
    let o = t.ok(&[
        "tasks",
        "filter=!task.checked && task.due != null",
        "sort=task.due",
        "desc",
        "limit=1",
        "format=tsv",
    ]);
    assert!(o.contains("B") && !o.contains("\tA"), "{o}");
    assert_eq!(t.code(&["tasks", "filter=((("]).0, 2);
}

#[test]
fn graph_commands_cover_the_removed_link_listings() {
    let t = T::new();
    let paths = |args: &[&str]| -> Vec<String> {
        let v: serde_json::Value = serde_json::from_str(&t.ok(args)).unwrap();
        v.as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap().to_string())
            .collect()
    };
    // links file=Home: depth 1, direction out
    let hood: serde_json::Value = serde_json::from_str(&t.ok(&[
        "graph:neighbors",
        "file=Home",
        "direction=out",
        "depth=1",
        "format=json",
    ]))
    .unwrap();
    let mut out: Vec<&str> = hood["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["depth"] == 1)
        .map(|n| n["path"].as_str().unwrap())
        .collect();
    out.sort();
    assert_eq!(out, ["Projects/Alpha.md", "Projects/Beta.md"]);
    // backlinks file=Beta
    let mut sources: Vec<String> = serde_json::from_str::<Vec<serde_json::Value>>(&t.ok(&[
        "graph:backlinks",
        "file=Beta",
        "format=json",
    ]))
    .unwrap()
    .iter()
    .map(|b| b["source"].as_str().unwrap().to_string())
    .collect();
    sources.sort();
    assert_eq!(sources, ["Archive/Old.md", "Home.md", "Projects/Alpha.md"]);
    // unresolved
    let j: serde_json::Value =
        serde_json::from_str(&t.ok(&["graph:unresolved", "format=json"])).unwrap();
    assert_eq!(
        j,
        serde_json::json!([{"link": "missing note", "count": 1, "sources": ["Home.md"]}])
    );
    assert_eq!(
        t.ok(&["graph:unresolved", "format=tsv"]),
        "link\tcount\tsources\nmissing note\t1\tHome.md\n"
    );
    // orphans: no link at all by default; `incoming` is Obsidian's "nothing links to it"
    assert!(paths(&["graph:orphans", "format=json"]).is_empty());
    assert_eq!(
        paths(&["graph:orphans", "incoming", "format=json"]),
        ["Archive/Old.md", "Home.md"]
    );
    assert_eq!(
        paths(&["graph:orphans", "incoming", "limit=1", "format=json"]),
        ["Archive/Old.md"]
    );
    // deadends
    assert_eq!(
        paths(&["graph:deadends", "format=json"]),
        ["Projects/Beta.md"]
    );
    assert_eq!(t.ok(&["graph:deadends"]), "Projects/Beta.md\n");
}

#[test]
fn every_removed_command_exits_2_naming_its_replacement() {
    let t = T::new();
    for (name, replacement) in registry::REMOVED {
        if registry::find(name).is_some() {
            continue; // still registered in this tree (its feature removes it); the table then answers
        }
        let o = t.run(&[name, "file=Home"]);
        assert_eq!(o.code, 2, "{name}");
        assert_eq!(
            o.stderr,
            format!("writer: {name} was removed: use {replacement}\n"),
            "{name}"
        );
        assert_eq!(t.run(&["help", name]).code, 2, "{name}");
        // the first word of the replacement is a command that exists
        let first = replacement.split_whitespace().next().unwrap();
        assert!(registry::find(first).is_some(), "{name} -> {first}");
    }
    let o = t.run(&["backlinks", "file=Home"]);
    assert!(o.stderr.contains("use graph:backlinks"), "{}", o.stderr);
    // an unknown name stays a plain usage error
    let o = t.run(&["nonsense"]);
    assert_eq!(o.code, 2);
    assert!(!o.stderr.contains("removed"));
}

#[test]
fn help_lists_each_group_once_and_no_removed_command() {
    let t = T::new();
    let h = t.ok(&["help"]);
    let groups: Vec<&str> = h
        .lines()
        .filter(|l| l.ends_with(':') && !l.starts_with(' '))
        .collect();
    let mut unique = groups.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(groups.len(), unique.len(), "{groups:?}");
    let listed: Vec<&str> = h
        .lines()
        .filter(|l| l.starts_with("  "))
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    for (name, _) in registry::REMOVED {
        // `excalidraw:connect` is the other lane's row; the contract test is on the name list
        assert!(
            !listed.contains(name) || *name == "excalidraw:connect",
            "{name}"
        );
    }
}

#[test]
fn move_name_renames_in_place_and_combines_with_to() {
    let t = T::new();
    assert_eq!(t.code(&["move", "file=Beta"]).0, 2);
    assert_eq!(
        t.code(&["move", "file=Beta", "to=Archive/B.md", "name=C"])
            .0,
        2
    );
    let out = t.ok(&["move", "file=Beta", "to=Archive", "name=Gamma"]);
    assert!(
        out.starts_with("Moved Projects/Beta.md -> Archive/Gamma.md"),
        "{out}"
    );
    assert!(t.exists("Archive/Gamma.md") && !t.exists("Projects/Beta.md"));
}

#[test]
fn outline_and_wordcount() {
    let t = T::new();
    assert_eq!(t.ok(&["outline", "file=Alpha"]), "Alpha\n  Plan\n  Notes\n");
    assert_eq!(
        t.ok(&["outline", "file=Alpha", "format=md"]),
        "# Alpha\n## Plan\n## Notes\n"
    );
    let j: serde_json::Value =
        serde_json::from_str(&t.ok(&["outline", "file=Alpha", "format=json"])).unwrap();
    assert_eq!(
        j[1],
        serde_json::json!({"level": 2, "text": "Plan", "line": 9})
    );
    assert_eq!(t.ok(&["outline", "file=Alpha", "total"]), "3\n");
    let w = t.ok(&["wordcount", "file=Beta"]);
    assert!(
        w.starts_with("words\t") && w.contains("\ncharacters\t"),
        "{w}"
    );
    let words: usize = t
        .ok(&["wordcount", "file=Beta", "words"])
        .trim()
        .parse()
        .unwrap();
    assert!(words >= 7);
    assert!(
        t.ok(&["wordcount", "file=Beta", "characters"])
            .trim()
            .parse::<usize>()
            .unwrap()
            > words
    );
    assert_eq!(t.code(&["wordcount", "path=tasks.base"]).0, 1);
}

impl T {
    /// What the app writes when the user flips a feature's switch (global `config`, data dir).
    fn switch(&self, id: &str, on: bool) {
        self.set_config(&format!("features.{id}.enabled"), &on.to_string());
    }

    /// One key of the global config, the others kept.
    fn set_config(&self, key: &str, value: &str) {
        let path = self.data.path().join("config");
        let old = fs::read_to_string(&path).unwrap_or_default();
        let mut next = crate::config::remove_key_from_config(key, &old);
        next.push_str(&format!("{key} = {value}\n"));
        fs::write(path, next).unwrap();
    }

    /// The vault install of Writer's skills, off by default (ADR 2026-12-01).
    fn skills_install(&self, on: bool) {
        self.set_config(crate::managed_skills::SETTING_KEY, &on.to_string());
    }
}

#[test]
fn a_feature_that_is_off_answers_that_it_is_off_instead_of_running_its_commands() {
    let t = T::new();
    t.switch("bases", false);
    for line in [
        &["bases"][..],
        &["base:views", "file=tasks"],
        &["base:query", "file=tasks"],
        &["base:create", "file=tasks", "name=X"],
    ] {
        let o = t.run(line);
        assert_eq!(o.code, EXIT_FAIL, "{line:?}");
        assert!(o.stdout.is_empty(), "{line:?}: {}", o.stdout);
        assert!(
            o.stderr.contains("the bases feature is turned off")
                && o.stderr.contains("features.bases.enabled"),
            "{line:?}: {}",
            o.stderr
        );
    }
    assert!(!t.exists("X.md"), "nothing ran");
    // Usage errors and help still come first, core commands are untouched, and the command stays
    // documented.
    assert_eq!(t.code(&["bases", "bogus=1"]).0, EXIT_USAGE);
    assert!(t.ok(&["help", "base:query"]).contains("Run a base view"));
    assert!(t.ok(&["files"]).contains("tasks.base"));
    // switched on again: applies at once (the file is read each run)
    t.switch("bases", true);
    assert_eq!(t.ok(&["bases"]), "tasks.base\n");
}

#[test]
fn skills_sync_holds_the_skill_of_a_feature_that_is_off_and_leaves_what_is_installed() {
    let t = T::new();
    t.skills_install(true);
    t.switch("bases", false);
    let out = t.ok(&["skills:sync"]);
    assert!(
        out.contains(".claude/skills/writer-bases\tskipped-feature-off"),
        "{out}"
    );
    assert!(
        out.contains(".agents/skills/writer-cli\tinstalled"),
        "core skills still install: {out}"
    );
    assert!(
        !t.exists(".claude/skills/writer-bases"),
        "nothing installed"
    );
    // already installed: left exactly as it is (even edited), never removed
    t.switch("bases", true);
    t.ok(&["skills:sync"]);
    assert!(t.exists(".claude/skills/writer-bases/SKILL.md"));
    let before = t.read(".claude/skills/writer-bases/SKILL.md");
    t.switch("bases", false);
    let out = t.ok(&["skills:sync"]);
    assert!(out.contains(".claude/skills/writer-bases\tskipped-feature-off"));
    assert_eq!(t.read(".claude/skills/writer-bases/SKILL.md"), before);
}

#[test]
fn a_date_with_a_time_prints_as_local_time_with_its_offset_in_every_format() {
    let t = T::new();
    t.write(
        "Stamps/One.md",
        "---\nupdated_at: 2026-12-18T19:42:07Z\ndue: 2026-12-18\n---\nbody\n",
    );
    t.write(
        "stamps.base",
        "filters:\n  and:\n    - file.inFolder(\"Stamps\")\nviews:\n  - type: table\n    name: All\n    order: [file.name, updated_at, due]\n",
    );
    let argv = |format: &str| -> Vec<String> {
        ["base:query", "file=stamps", &format!("format={format}")]
            .map(String::from)
            .to_vec()
    };
    let in_zone = |zone: crate::local_time::Zone, format: &str| {
        let env = Env {
            zone: Ok(zone),
            ..t.env(false)
        };
        let o = execute(&argv(format), t.vault.path(), &env);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        o.stdout
    };
    let ny = crate::local_time::Zone::Fixed(-300);
    // a date alone is unchanged, a value with a time carries the offset in force
    assert_eq!(
        in_zone(ny, "json"),
        "[\n  {\n    \"file.name\": \"One.md\",\n    \"updated_at\": \"2026-12-18T14:42:07-05:00\",\n    \"due\": \"2026-12-18\"\n  }\n]\n"
    );
    assert_eq!(
        in_zone(ny, "csv"),
        "file.name,updated_at,due\nOne.md,2026-12-18T14:42:07-05:00,2026-12-18\n"
    );
    assert_eq!(
        in_zone(crate::local_time::Zone::Fixed(540), "tsv"),
        "file.name\tupdated_at\tdue\nOne.md\t2026-12-19T04:42:07+09:00\t2026-12-18\n"
    );
    assert_eq!(
        in_zone(crate::local_time::Zone::UTC, "md"),
        "| file.name | updated_at | due |\n| --- | --- | --- |\n| One.md | 2026-12-18T19:42:07+00:00 | 2026-12-18 |\n"
    );
}

#[test]
fn bases_commands_fail_when_the_system_zone_is_unknown() {
    let t = T::new();
    let env = Env {
        zone: Err(crate::local_time::ZoneError("test".into())),
        ..t.env(false)
    };
    let argv: Vec<String> = ["base:query", "file=tasks"].map(String::from).to_vec();
    let o = execute(&argv, t.vault.path(), &env);
    assert_eq!(o.code, EXIT_FAIL);
    assert!(o.stdout.is_empty());
    assert!(o.stderr.contains("time zone"), "{}", o.stderr);
}

#[test]
fn bases_commands_and_golden_query_outputs() {
    let t = T::new();
    assert_eq!(t.ok(&["bases"]), "tasks.base\n");
    assert_eq!(t.ok(&["base:views", "file=tasks"]), "All\nActive\n");
    assert_eq!(t.ok(&["base:views", "path=tasks.base"]), "All\nActive\n");
    let json = t.ok(&["base:query", "file=tasks"]);
    assert_eq!(
        json,
        "[\n  {\n    \"file.name\": \"Alpha.md\",\n    \"status\": \"active\",\n    \"priority\": 2,\n    \"due\": \"2024-03-01\"\n  },\n  {\n    \"file.name\": \"Beta.md\",\n    \"status\": \"done\",\n    \"priority\": 1,\n    \"due\": null\n  }\n]\n"
    );
    assert_eq!(json, t.ok(&["base:query", "file=tasks", "format=json"]));
    assert_eq!(
        t.ok(&["base:query", "file=tasks", "format=csv"]),
        "file.name,status,Prio,due\nAlpha.md,active,2,2024-03-01\nBeta.md,done,1,\n"
    );
    assert_eq!(
        t.ok(&["base:query", "path=tasks.base", "format=tsv"]),
        "file.name\tstatus\tPrio\tdue\nAlpha.md\tactive\t2\t2024-03-01\nBeta.md\tdone\t1\t\n"
    );
    assert_eq!(
        t.ok(&["base:query", "file=tasks", "format=md"]),
        "| file.name | status | Prio | due |\n| --- | --- | --- | --- |\n| Alpha.md | active | 2 | 2024-03-01 |\n| Beta.md | done | 1 |  |\n"
    );
    assert_eq!(
        t.ok(&["base:query", "file=tasks", "format=paths"]),
        "Projects/Alpha.md\nProjects/Beta.md\n"
    );
    assert_eq!(
        t.ok(&["base:query", "file=tasks", "view=Active", "format=md"]),
        "| file.name | tags |\n| --- | --- |\n| Alpha.md | project |\n"
    );
    // explicit errors
    assert_eq!(t.code(&["base:query", "file=tasks", "view=Nope"]).0, 1);
    assert_eq!(t.code(&["base:query", "file=tasks", "format=yaml"]).0, 2);
    assert_eq!(t.code(&["base:query", "path=Home.md"]).0, 1);
    t.write(
        "bad.base",
        "filters: 'status =='\nviews:\n  - type: table\n    name: T\n",
    );
    let (code, err) = t.code(&["base:query", "path=bad.base"]);
    assert_eq!(code, 1);
    assert!(err.contains("status =="), "{err}");
}

/// The text of the two keys of a note as `(created_at, updated_at)`.
fn stamps(t: &T, rel: &str) -> (Option<String>, Option<String>) {
    let props = crate::index::patch::read_properties(&t.read(rel)).unwrap();
    let get = |k: &str| {
        props
            .iter()
            .find(|p| p.name == k)
            .and_then(|p| p.value.as_str().map(str::to_string))
    };
    (get("created_at"), get("updated_at"))
}

#[test]
fn the_cli_writes_stamp_in_a_vault_that_keeps_the_keys_and_refuse_the_two_keys() {
    let t = T::new();
    let kept =
        "---\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
    t.write("Kept.md", kept);
    // the switch is off: nothing is stamped and the keys are ordinary properties
    t.ok(&["property:set", "file=Kept", "name=status", "value=a"]);
    assert_eq!(
        stamps(&t, "Kept.md").1.as_deref(),
        Some("2026-12-10T09:00:00Z")
    );
    t.ok(&[
        "property:set",
        "file=Kept",
        "name=updated_at",
        "value=2026-12-11T00:00:00Z",
    ]);
    t.write("Kept.md", kept);
    t.write(".writer/config", "workspace.note-timestamps = true\n");

    // another property: updated_at moves on, created_at stays
    t.ok(&["property:set", "file=Kept", "name=status", "value=a"]);
    let (created, updated) = stamps(&t, "Kept.md");
    assert_eq!(created.as_deref(), Some("2026-12-01T10:00:00Z"));
    let updated = updated.unwrap();
    assert!(updated.as_str() > "2026-12-10T09:00:00Z", "{updated}");
    // the two keys are Writer's: refused with a message, the file untouched
    let before = t.read("Kept.md");
    for line in [
        vec![
            "property:set",
            "file=Kept",
            "name=updated_at",
            "value=2030-01-01",
        ],
        vec![
            "property:set",
            "file=Kept",
            "name=created_at",
            "value=2030-01-01",
        ],
        vec!["property:remove", "file=Kept", "name=updated_at"],
    ] {
        let o = t.run(&line);
        assert_eq!(o.code, 1, "{line:?}");
        assert!(o.stderr.contains("Writer keeps"), "{}", o.stderr);
    }
    assert_eq!(t.read("Kept.md"), before);

    // append and create stamp too: a new note has both keys, the same instant
    t.ok(&["append", "file=Kept", "content=more"]);
    assert!(stamps(&t, "Kept.md").1.unwrap() >= updated);
    t.ok(&["create", "name=Fresh", "content=hello"]);
    let (c, u) = stamps(&t, "Fresh.md");
    assert!(c.is_some() && c == u, "{c:?} {u:?}");
    assert!(t.read("Fresh.md").ends_with("---\nhello"));
}

#[test]
fn base_create_stamps_the_new_note_once() {
    let t = T::new();
    t.write(".writer/config", "workspace.note-timestamps = true\n");
    t.write(
        "Inbox.base",
        "filters:\n  and:\n    - file.inFolder(\"Projects\")\n    - status == \"planned\"\n    - file.hasTag(\"todo\")\nviews:\n  - type: table\n    name: T\n",
    );
    t.ok(&[
        "base:create",
        "file=Inbox",
        "name=Stamped",
        "content=Body\\n",
    ]);
    let (c, u) = stamps(&t, "Projects/Stamped.md");
    // one write for the content and the two properties: one instant, not one per property
    assert!(c.is_some() && c == u, "{c:?} {u:?}");
    let text = t.read("Projects/Stamped.md");
    assert!(
        text.contains("status: planned") && text.contains("- todo"),
        "{text}"
    );
}

#[test]
fn a_stamped_task_edit_keeps_every_step_on_the_same_task() {
    let t = T::new();
    t.write(".writer/config", "workspace.note-timestamps = true\n");
    t.write(
        "Tasks.md",
        "- [ ] one\n- [ ] two\n- [ ] three\n- [ ] four\n",
    );
    // the due edit prepends the stamp's front matter: the status edit must still reach "four"
    t.ok(&["task:edit", "ref=Tasks.md:4", "due=2024-05-01", "status=x"]);
    let text = t.read("Tasks.md");
    assert!(text.starts_with("---\n"), "{text}");
    assert!(
        text.contains("- [ ] one\n- [ ] two\n- [ ] three\n- [x] four"),
        "{text}"
    );
    // the answer names the task where it is now, and so does an add to a new note
    assert_eq!(
        t.ok(&["task:add", "text=five", "path=New.md"]),
        "Added New.md:5\n"
    );
    assert!(t.read("New.md").lines().nth(4).unwrap().contains("five"));
}

#[test]
fn a_stamped_task_edit_remaps_the_line_when_the_front_matter_shrinks() {
    let t = T::new();
    t.write(".writer/config", "workspace.note-timestamps = true\n");
    t.write(
        "Tasks.md",
        "---\nupdated_at:\n  - 2026-12-01\n  - 2026-12-02\n---\n- [ ] one\n",
    );
    // the multiline updated_at becomes one line: the task moves up two lines
    assert_eq!(
        t.ok(&["task:edit", "ref=Tasks.md:6", "due=2024-05-01"]),
        "Edited Tasks.md:4\n"
    );
    assert!(t.read("Tasks.md").lines().nth(3).unwrap().contains("one"));
    t.write(
        "More.md",
        "---\nupdated_at:\n  - 2026-12-01\n  - 2026-12-02\n---\n- [ ] one\n",
    );
    assert_eq!(
        t.ok(&["task:add", "text=two", "path=More.md"]),
        "Added More.md:5\n"
    );
    assert!(t.read("More.md").lines().nth(4).unwrap().contains("two"));
}

#[test]
fn base_create_refuses_an_equality_filter_on_a_kept_timestamp_key() {
    let t = T::new();
    t.write(".writer/config", "workspace.note-timestamps = true\n");
    t.write(
        "Inbox.base",
        "filters:\n  and:\n    - updated_at == \"2026-01-01T00:00:00Z\"\nviews:\n  - type: table\n    name: T\n",
    );
    let o = t.run(&["base:create", "file=Inbox", "name=Denied"]);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("Writer keeps updated_at"), "{}", o.stderr);
    assert!(!t.vault.path().join("Denied.md").exists());
    t.write(
        "Created.base",
        "filters:\n  and:\n    - created_at == \"2026-01-01T00:00:00Z\"\nviews:\n  - type: table\n    name: T\n",
    );
    assert_eq!(t.code(&["base:create", "file=Created", "name=Denied"]).0, 1);
    t.write(
        "Dated.base",
        "filters:\n  and:\n    - created_at == date(\"2026-01-01\")\nviews:\n  - type: table\n    name: T\n",
    );
    assert_eq!(t.code(&["base:create", "file=Dated", "name=Denied"]).0, 1);
    for (name, filter) in [
        (
            "Inline",
            "file.inFolder(\"Inbox\") && updated_at == \"2026-01-01T00:00:00Z\"",
        ),
        ("EqualRight", "title == updated_at"),
        ("EqualLeft", "updated_at == title"),
        (
            "Conditional",
            "if(true, created_at, null) == date(\"2026-01-01\")",
        ),
        ("WrappedDate", "date(created_at) == date(\"2026-01-01\")"),
        (
            "WrappedMethod",
            "note.created_at.date() == date(\"2026-01-01\")",
        ),
        (
            "WrappedFile",
            "file.properties.updated_at == \"2026-01-01T00:00:00Z\"",
        ),
        ("MethodReadsValue", "created_at.toString() == \"x\""),
        (
            "MethodArgument",
            "'[date(\"2000-01-01\")].contains(created_at) == true'",
        ),
        (
            "Arithmetic",
            "date(created_at + \"1d\") == date(\"2000-01-01\")",
        ),
    ] {
        let base =
            format!("filters:\n  and:\n    - {filter}\nviews:\n  - type: table\n    name: T\n");
        t.write(&format!("{name}.base"), &base);
        let o = t.run(&["base:create", &format!("file={name}"), "name=Denied"]);
        assert_eq!(o.code, 1, "{name}: {}", o.stderr);
        assert!(o.stderr.contains("Writer keeps"), "{name}: {}", o.stderr);
    }
    assert!(!t.exists("Inbox/Denied.md"));
    assert!(!t.exists("Denied.md"));
    // equality inside an `or`/`not` group is refused too (only `pushdown_hint` skips those groups)
    for (name, group) in [
        ("OrGroup", "or:\n    - created_at == date(\"2024-01-01\")"),
        (
            "NotGroup",
            "not:\n    - updated_at == \"2026-01-01T00:00:00Z\"",
        ),
    ] {
        let base = format!("filters:\n  {group}\nviews:\n  - type: table\n    name: T\n");
        t.write(&format!("{name}.base"), &base);
        let o = t.run(&["base:create", &format!("file={name}"), "name=Denied"]);
        assert_eq!(o.code, 1, "{name}: {}", o.stderr);
        assert!(o.stderr.contains("Writer keeps"), "{name}: {}", o.stderr);
    }
    // A type predicate reads the stamp's type, not its instant: the created date satisfies it.
    t.write(
        "Typed.base",
        "filters:\n  and:\n    - created_at.isType(\"date\") == true\nviews:\n  - type: table\n    name: T\n",
    );
    t.ok(&["base:create", "file=Typed", "name=TypedNote"]);
    assert!(t.exists("TypedNote.md"));
    // the switch off and an ineligible note keep today's behavior
    t.write(".writer/config", "workspace.note-timestamps = false\n");
    t.ok(&["base:create", "file=Inbox", "name=Allowed"]);
    t.write(".writer/config", "workspace.note-timestamps = true\n");
    t.write(
        "Tools.base",
        "filters:\n  and:\n    - file.inFolder(\".agents\")\n    - updated_at == \"2026-01-01T00:00:00Z\"\nviews:\n  - type: table\n    name: T\n",
    );
    t.ok(&["base:create", "file=Tools", "name=Allowed"]);
}

#[test]
fn base_create_applies_the_view_filters() {
    let t = T::new();
    t.write(
        "Inbox.base",
        "filters:\n  and:\n    - file.inFolder(\"Projects\")\n    - status == \"planned\"\n    - file.hasTag(\"todo\")\nviews:\n  - type: table\n    name: T\n",
    );
    assert_eq!(
        t.ok(&[
            "base:create",
            "file=Inbox",
            "name=New item",
            "content=Body\\n",
            "open"
        ]),
        "Created Projects/New item.md\n"
    );
    assert_eq!(
        t.read("Projects/New item.md"),
        "---\nstatus: planned\ntags:\n  - todo\n---\nBody\n"
    );
    assert_eq!(
        t.ok(&["base:create", "file=Inbox"]),
        "Created Projects/Untitled.md\n"
    );
    assert_eq!(t.code(&["base:create", "file=Inbox", "name=New item"]).0, 1);
    assert_eq!(t.code(&["base:create", "file=Inbox", "view=Nope"]).0, 1);
}

#[test]
fn copy_pipes_output_to_the_clipboard_and_reports_a_missing_tool() {
    let t = T::new();
    let o = t.run(&["files", "folder=Projects", "--copy"]);
    assert_eq!(o.code, 0);
    assert_eq!(
        t.clip.borrow().as_deref(),
        Some("Projects/Alpha.md\nProjects/Beta.md\n")
    );
    assert_eq!(o.stdout, "Projects/Alpha.md\nProjects/Beta.md\n");
    let o = t.run_in(t.vault.path(), &["files", "--copy"], true);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("clipboard tool"), "{}", o.stderr);
}

#[test]
fn apply_insert_pure_cases() {
    use super::cmd_notes::apply_insert;
    assert_eq!(apply_insert("", "a", None, true, false).unwrap(), "a\n");
    assert_eq!(apply_insert("x", "a", None, true, false).unwrap(), "x\na\n");
    assert_eq!(
        apply_insert("x\r\n", "a", None, true, false).unwrap(),
        "x\r\na\r\n"
    );
    assert_eq!(
        apply_insert("---\na: 1\n---\nbody", "t", None, false, false).unwrap(),
        "---\na: 1\n---\nt\nbody"
    );
    assert_eq!(
        apply_insert("# H\nx\n# I\ny\n", "n", Some("H"), true, false).unwrap(),
        "# H\nx\nn\n# I\ny\n"
    );
    assert_eq!(
        apply_insert("# H\n", "n", Some("H"), true, false).unwrap(),
        "# H\nn\n"
    );
    assert_eq!(
        apply_insert("# H", "n", Some("H"), false, false).unwrap(),
        "# H\nn\n"
    );
    assert_eq!(
        apply_insert("```\n# H\n```\n# H\nz\n", "n", Some("H"), true, false).unwrap(),
        "```\n# H\n```\n# H\nz\nn\n"
    );
}

#[test]
fn skills_sync_installs_checks_and_reports_conflicts() {
    let t = T::new();
    t.skills_install(true);
    let out = t.ok(&["skills:sync", "check"]);
    assert!(
        out.contains(".agents/skills/writer-cli\tinstalled"),
        "{out}"
    );
    assert!(!t.exists(".agents"), "check must not write");
    let out = t.ok(&["skills:sync"]);
    assert!(
        out.contains(".claude/skills/writer-bases\tinstalled"),
        "{out}"
    );
    assert!(t.exists(".claude/skills/writer-search/SKILL.md"));
    assert!(t
        .read(".agents/skills/writer-cli/SKILL.md")
        .contains("writer-managed: true"));
    assert!(t
        .ok(&["skills:sync"])
        .lines()
        .all(|l| l.contains("\tup-to-date")));
    // A user's own skill of the same name is kept and reported on stderr.
    fs::remove_dir_all(t.vault.path().join(".claude/skills/writer-search")).unwrap();
    t.write(".claude/skills/writer-search/SKILL.md", "mine\n");
    let o = t.run(&["skills:sync"]);
    assert_eq!(o.code, EXIT_OK);
    assert!(o.stdout.contains("skipped-user-owned"), "{}", o.stdout);
    assert!(
        o.stderr.contains(".claude/skills/writer-search"),
        "{}",
        o.stderr
    );
    assert_eq!(t.read(".claude/skills/writer-search/SKILL.md"), "mine\n");
    assert_eq!(t.code(&["skills:sync", "bogus=1"]).0, EXIT_USAGE);
    assert!(t.exists(".obsidian/app.json"));
    assert_eq!(t.read(".obsidian/app.json"), "{}");
}

/// ADR 2026-12-01 point 6: the vault install is opt-in, so `skills:sync` (and `check`) refuse
/// while it is off, or unset, and point to the setting; nothing is written.
#[test]
fn skills_sync_refuses_while_the_vault_install_is_off() {
    let t = T::new();
    for setup in [None, Some(false)] {
        if let Some(on) = setup {
            t.skills_install(on);
        }
        for argv in [&["skills:sync"][..], &["skills:sync", "check"]] {
            let o = t.run(argv);
            assert_eq!(o.code, crate::cli::EXIT_FAIL, "{argv:?}: {}", o.stdout);
            assert!(
                o.stderr.contains("workspace.managed-agent-skills")
                    && o.stderr.contains("Settings"),
                "{}",
                o.stderr
            );
        }
        assert!(
            !t.exists(".agents") && !t.exists(".claude"),
            "nothing written"
        );
    }
    t.skills_install(true);
    assert!(t.ok(&["skills:sync"]).contains("installed"));
}

/// ADR 2026-12-01: `skills:bundle` prints where the bundle is and its stamp, reads only, and is
/// not an MCP tool (it prints a path of the app's own folder).
#[test]
fn skills_bundle_prints_the_folder_and_the_stamp_and_writes_nothing() {
    use crate::managed_skills::{ensure_bundle, Sweep, SKILLS};
    let t = T::new();
    let o = t.run(&["skills:bundle"]);
    assert_eq!(o.code, crate::cli::EXIT_FAIL, "no bundle yet: {}", o.stdout);
    assert!(o.stderr.contains("no skill bundle"), "{}", o.stderr);
    assert!(
        !t.data.path().join("agent-skills").exists(),
        "reading writes nothing"
    );
    let skills: Vec<_> = SKILLS.iter().collect();
    let (bundle, _) = ensure_bundle(t.data.path(), &skills, Sweep::Startup).unwrap();
    let out = t.ok(&["skills:bundle"]);
    let mut lines = out.lines();
    assert_eq!(lines.next().unwrap(), bundle.path().display().to_string());
    let stamp = crate::managed_skills::read_bundle_stamp(t.data.path()).unwrap();
    assert_eq!(
        lines.next().unwrap(),
        format!("version\t{}", crate::managed_skills::BUNDLE_VERSION)
    );
    assert_eq!(
        lines.next().unwrap(),
        format!("fingerprint\t{}", stamp.fingerprint)
    );
    assert_eq!(lines.next().unwrap(), "skills\twriter-cli writer-search");
    assert!(!crate::cli::mcp::is_tool(
        crate::cli::registry::commands()
            .find(|c| c.name == "skills:bundle")
            .unwrap()
    ));
    assert_eq!(t.code(&["skills:bundle", "bogus=1"]).0, EXIT_USAGE);
    // the vault is not touched either way
    assert!(!t.exists(".agents") && !t.exists(".claude"));
}

#[cfg(unix)]
#[test]
fn skills_sync_warns_about_a_dangling_skills_link() {
    let t = T::new();
    t.skills_install(true);
    fs::create_dir_all(t.vault.path().join(".agents")).unwrap();
    std::os::unix::fs::symlink("../nowhere", t.vault.path().join(".agents/skills")).unwrap();
    let o = t.run(&["skills:sync"]);
    assert_eq!(o.code, EXIT_OK);
    assert!(o.stdout.contains("skipped-symlink"), "{}", o.stdout);
    assert!(
        o.stderr.contains(".agents/skills/writer-cli"),
        "{}",
        o.stderr
    );
}

const LINKY: &str = "---\nrelated: \"[[Old Name]]\"\n---\n# Home\n[[Old Name]] [[Old Name|alias]] [[Old Name#H]] [[Old Name#^b]] [[docs/Old Name]] [[docs/Old Name.md#H|x]]\n[m](docs/Old%20Name.md) [n](<docs/Old Name.md#H>) [web](https://x.y/Old%20Name.md) [[Other]]\n`[[Old Name]]` code\n```\n[[Old Name]]\n```\n";

fn linky_vault() -> T {
    let t = T::new();
    t.write("docs/Old Name.md", "# Old\n## H\ntext ^b\n");
    t.write("Home2.md", LINKY);
    t.write("Other.md", "other\n");
    t.write(
        "views.base",
        "filters:\n  and:\n    - file.hasLink(link(\"Old Name\"))\n    - 'file.hasLink(file(\"docs/Old Name.md\"))'\nproperties:\n  note:\n    displayName: \"[[Old Name]]\"\nviews: []\n",
    );
    t
}

#[test]
fn rename_rewrites_every_link_form_keeping_style() {
    let t = linky_vault();
    let out = t.ok(&["move", "file=Old Name", "name=New"]);
    assert!(
        out.starts_with("Renamed docs/Old Name.md -> docs/New.md (updated "),
        "{out}"
    );
    assert!(t.exists("docs/New.md") && !t.exists("docs/Old Name.md"));
    assert_eq!(
        t.read("Home2.md"),
        "---\nrelated: \"[[New]]\"\n---\n# Home\n[[New]] [[New|alias]] [[New#H]] [[New#^b]] [[docs/New]] [[docs/New.md#H|x]]\n[m](docs/New.md) [n](<docs/New.md#H>) [web](https://x.y/Old%20Name.md) [[Other]]\n`[[Old Name]]` code\n```\n[[Old Name]]\n```\n"
    );
    let base = t.read("views.base");
    assert!(
        base.contains("link(\"New\")") && base.contains("file(\"docs/New.md\")"),
        "{base}"
    );
    assert!(base.contains("displayName: \"[[New]]\""), "{base}");
    // the index agrees: backlinks and unresolved are computed by name
    assert_eq!(t.linking_notes("file=New"), 1);
    assert_eq!(t.count(&["graph:unresolved"]), 1); // [[missing note]] only
                                                   // idempotent: the old name no longer exists
    assert_eq!(t.code(&["move", "file=Old Name", "name=New"]).0, 1);
}

#[test]
fn rename_dry_run_and_opt_out_write_nothing_to_links() {
    let t = linky_vault();
    let home = t.read("Home2.md");
    let out = t.ok(&["move", "file=Old Name", "name=New", "dry-run"]);
    assert!(
        out.starts_with("Would rename docs/Old Name.md -> docs/New.md (would update "),
        "{out}"
    );
    assert!(
        out.contains("  Home2.md (") && out.contains("  views.base ("),
        "{out}"
    );
    assert!(t.exists("docs/Old Name.md") && !t.exists("docs/New.md"));
    assert_eq!(t.read("Home2.md"), home);
    let json = t.ok(&[
        "move",
        "file=Old Name",
        "name=New",
        "dry-run",
        "format=json",
    ]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["dryRun"], true);
    assert_eq!(v["to"], "docs/New.md");
    assert!(v["links"].as_u64().unwrap() >= 10);
    // opt out: file moves, links stay
    t.ok(&["move", "file=Old Name", "name=New", "no-update-links"]);
    assert!(t.exists("docs/New.md"));
    assert_eq!(t.read("Home2.md"), home);
}

#[test]
fn a_rename_lists_and_rewrites_the_links_inside_drawings() {
    let t = linky_vault();
    let drawing = r#"{"type":"excalidraw","version":2,"elements":[{"id":"a","type":"rectangle","version":1,"link":"[[Old Name]]"}],"appState":{},"files":{}}"#;
    t.write("Arch.excalidraw", drawing);
    let out = t.ok(&["move", "file=Old Name", "name=New", "dry-run"]);
    assert!(out.contains("  Arch.excalidraw (1 link)"), "{out}");
    assert_eq!(
        t.read("Arch.excalidraw"),
        drawing,
        "a dry run writes nothing"
    );
    let json = t.ok(&[
        "move",
        "file=Old Name",
        "name=New",
        "dry-run",
        "format=json",
    ]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(v["edits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["path"] == "Arch.excalidraw" && e["links"] == 1));
    t.ok(&["move", "file=Old Name", "name=New"]);
    assert_eq!(
        t.read("Arch.excalidraw"),
        drawing
            .replace("[[Old Name]]", "[[New]]")
            .replace("\"version\":1", "\"version\":2")
    );
}

#[test]
fn rename_validates_names_and_never_overwrites() {
    let t = linky_vault();
    for bad in [
        "a/b", "a\\b", "x:y", "x?", "..", ".hidden", "a#b", "a^b", "a[b", "CON", "x.", "",
        "a\u{7}b",
    ] {
        let arg = format!("name={bad}");
        let (code, err) = t.code(&["move", "file=Old Name", &arg]);
        assert!(code == 1 || code == 2, "{bad:?} accepted: {err}");
    }
    t.write("docs/Sibling.md", "s\n");
    assert_eq!(t.code(&["move", "file=Old Name", "name=Sibling"]).0, 1);
    assert!(t.exists("docs/Old Name.md") && t.exists("docs/Sibling.md"));
    // a same-name file in another folder is not a collision
    t.write("elsewhere/Other.md", "x\n");
    t.ok(&["move", "file=Old Name", "name=Other"]);
    assert!(t.exists("docs/Other.md"));
    // the folder name stays; `.obsidian` is never a target
    assert_eq!(t.code(&["move", "file=Other", "to=.obsidian"]).0, 1);
}

#[test]
fn rename_attachments_notes_with_path_and_extension_rules() {
    let t = T::new();
    t.write("img/pic one.png", "png");
    t.write(
        "A.md",
        "![[pic one.png]] ![[img/pic one.png|200]] ![p](img/pic%20one.png) [[pic one]]\n",
    );
    t.ok(&["move", "path=img/pic one.png", "name=photo"]);
    assert!(t.exists("img/photo.png"));
    assert_eq!(
        t.read("A.md"),
        "![[photo.png]] ![[img/photo.png|200]] ![p](img/photo.png) [[pic one]]\n"
    );
    // explicit extension is accepted when it matches, appended otherwise
    t.ok(&["move", "path=img/photo.png", "name=shot.png"]);
    assert!(t.exists("img/shot.png"));
    t.ok(&["move", "path=Archive/Old.md", "name=v1.2"]);
    assert!(t.exists("Archive/v1.2.md"));
    assert!(!t.read("Projects/Beta.md").is_empty());
}

#[test]
fn rename_case_only_goes_through_a_temporary_name() {
    let t = T::new();
    t.write("Notes/gamma.md", "# g\n");
    t.write("L.md", "[[gamma]] [[Notes/gamma]]\n");
    let out = t.ok(&["move", "path=Notes/gamma.md", "name=Gamma"]);
    assert!(
        out.starts_with("Renamed Notes/gamma.md -> Notes/Gamma.md"),
        "{out}"
    );
    let names: Vec<String> = fs::read_dir(t.vault.path().join("Notes"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["Gamma.md".to_string()]);
    assert_eq!(t.read("L.md"), "[[Gamma]] [[Notes/Gamma]]\n");
}

#[test]
fn rename_with_duplicate_names_keeps_links_unambiguous() {
    let t = T::new();
    t.write("a/Twin.md", "a\n");
    t.write("b/Other.md", "b\n");
    t.write("S.md", "[[a/Twin]] [[Twin]]\n");
    // renaming a/Twin to Other creates a second `Other`: bare links to it fall back to the path
    t.ok(&["move", "path=a/Twin.md", "name=Other"]);
    let s = t.read("S.md");
    assert!(s.starts_with("[[a/Other]] "), "{s}");
    assert!(
        s.contains("[[a/Other]]\n") || s.ends_with("[[Other]]\n"),
        "{s}"
    );
    assert_eq!(t.linking_notes("path=a/Other.md"), 1);
}

#[test]
fn move_dry_run_and_rename_unresolved_target() {
    let t = T::new();
    assert_eq!(t.code(&["move", "file=does not exist", "name=x"]).0, 1);
    assert_eq!(t.code(&["move", "name=x"]).0, 2);
    let out = t.ok(&["move", "file=Beta", "to=Archive", "dry-run"]);
    assert!(
        out.starts_with("Would move Projects/Beta.md -> Archive/Beta.md"),
        "{out}"
    );
    assert!(t.exists("Projects/Beta.md"));
}

#[test]
fn title_sets_clears_and_rewrites_alias_links_without_renaming() {
    let t = T::new();
    t.write("Spec.md", "---\ntitle: Old\n---\n# Heading\n");
    t.write("Ref.md", "[[Spec|Old]] [[Spec|Other]] [[Spec]]\n");
    // show: the override, then the file name when none
    assert_eq!(t.ok(&["title", "file=Spec"]), "Old\n");
    assert_eq!(t.ok(&["title", "file=Beta"]), "Beta\n");
    // dry run writes nothing
    let out = t.ok(&["title", "file=Spec", "set=New", "dry-run"]);
    assert!(
        out.starts_with("Would set title of Spec.md to \"New\" (would update 1 link in 1 file"),
        "{out}"
    );
    assert!(out.contains("  Ref.md (1 link)"), "{out}");
    assert!(t.read("Spec.md").contains("title: Old"));
    let json = t.ok(&["title", "file=Spec", "set=New", "dry-run", "format=json"]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        (v["old"].as_str(), v["new"].as_str(), v["links"].as_u64()),
        (Some("Old"), Some("New"), Some(1))
    );
    // apply
    t.ok(&["title", "file=Spec", "set=New"]);
    assert_eq!(t.read("Ref.md"), "[[Spec|New]] [[Spec|Other]] [[Spec]]\n");
    assert_eq!(t.read("Spec.md"), "---\ntitle: New\n---\n# Heading\n");
    assert!(t.exists("Spec.md"));
    // opt out of link updates, then clear (drops the alias)
    t.ok(&["title", "file=Spec", "set=Third", "no-update-links"]);
    assert_eq!(t.read("Ref.md"), "[[Spec|New]] [[Spec|Other]] [[Spec]]\n");
    t.ok(&["title", "file=Spec", "set=New", "no-update-links"]);
    t.ok(&["title", "file=Spec", "clear"]);
    assert_eq!(t.read("Ref.md"), "[[Spec]] [[Spec|Other]] [[Spec]]\n");
    assert!(!t.read("Spec.md").contains("title"));
    // usage
    assert_eq!(t.code(&["title", "file=Spec", "set=x", "clear"]).0, 2);
    assert_eq!(t.code(&["title", "file=Spec", "set="]).0, 2);
}

#[test]
fn title_respects_chat_note_ownership_like_a_move() {
    let t = T::new();
    fs::write(t.data.path().join("device-id"), "dev-a\nhost\n").unwrap();
    t.write("Spec.md", "---\ntitle: Old\n---\n# Heading\n");
    let own_path = ".writer/chats/2026-01-01-own-22222222.md";
    let foreign_path = ".writer/chats/2026-01-01-foreign-11111111.md";
    let legacy_path = ".writer/chats/2026-01-01-legacy-33333333.md";
    let own = "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\n[[Spec|Old]]\n";
    let foreign = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n[[Spec|Old]]\n";
    let legacy = "---\nwriter-chat-id: 33333333-3333-4333-8333-333333333333\n---\n\n[[Spec|Old]]\n";
    t.write(own_path, own);
    t.write(foreign_path, foreign);
    t.write(legacy_path, legacy);
    t.ok(&["title", "file=Spec", "set=New"]);
    assert_eq!(t.read(own_path), own.replace("Old", "New"));
    assert_eq!(t.read(legacy_path), legacy.replace("Old", "New"));
    assert_eq!(
        t.read(foreign_path),
        foreign,
        "a foreign chat note is untouched"
    );
    // retitling a foreign-owned chat note itself is refused and writes nothing
    let before = t.read(foreign_path);
    let o = t.run(&["title", &format!("path={foreign_path}"), "set=Hijack"]);
    assert_eq!(o.code, EXIT_FAIL, "{}", o.stderr);
    assert_eq!(t.read(foreign_path), before);
    // this device's own chat note may be retitled
    t.ok(&["title", &format!("path={own_path}"), "set=Own title"]);
    assert!(t.read(own_path).contains("title: Own title"));
}

#[test]
fn search_finds_a_note_by_its_title_override_and_prints_only_paths() {
    let t = T::new();
    t.write(
        "Spec.md",
        "---\ntitle: Zephyrine Quartz\n---\n# Heading\nbody\n",
    );
    // the override word is nowhere else in the note; output stays a plain path list
    assert_eq!(t.ok(&["search", "query=Zephyrine"]), "Spec.md\n");
    assert_eq!(
        t.ok(&["search", "query=Zephyrine", "format=json"]).trim(),
        "[\n  \"Spec.md\"\n]"
    );
    // clearing the override removes it from search too
    t.ok(&["title", "file=Spec", "clear"]);
    assert_eq!(t.ok(&["search", "query=Zephyrine"]), "No matches\n");
}

#[test]
fn nested_tags_match_ancestors_in_tag_and_search() {
    let t = T::new();
    for (rel, body) in crate::index::NESTED_TAG_NOTES {
        t.write(rel, body);
    }
    assert_eq!(t.ok(&["tag", "name=research", "total"]), "3\n");
    assert_eq!(t.ok(&["tag", "name=#research/hlo", "total"]), "2\n");
    assert_eq!(t.ok(&["tag", "name=research/hlo/docs", "total"]), "1\n");
    assert_eq!(t.ok(&["tag", "name=researcher", "total"]), "1\n");
    assert_eq!(t.ok(&["tag", "name=research/h", "total"]), "0\n");
    assert_eq!(
        t.ok(&["search", "query=tag:research nested", "total"]),
        "3\n"
    );
    assert_eq!(t.ok(&["search", "query=tag:res nested", "total"]), "0\n");
}

// ------------------------------------------------------------------------ project archive

fn make_project(t: &T, rel: &str) {
    t.write(
        &format!("{rel}/project.md"),
        "---\ncopilot-project-id: p1\ncopilot-project-name: Demo\n---\nbody\n",
    );
    t.write(&format!("{rel}/.chats/c.md"), "chat");
}

#[test]
fn project_archive_and_unarchive_round_trip_through_the_one_function() {
    let t = T::new();
    t.default_archive();
    make_project(&t, "Work/Demo");
    assert_eq!(
        t.ok(&["project:archive", "path=Work/Demo"]),
        "Archived Work/Demo -> Archive/Projects/Demo\n"
    );
    assert!(!t.exists("Work/Demo"));
    assert!(t.exists("Archive/Projects/Demo/.chats/c.md"));
    let md = t.read("Archive/Projects/Demo/project.md");
    assert!(md.contains("copilot-project-archived-at:"), "{md}");
    assert!(
        md.contains("writer-project-archived-from: Work/Demo"),
        "{md}"
    );
    // the app's function gives the same state for the same folder
    let listed =
        crate::agent::project::list(&t.vault.path().canonicalize().unwrap(), true).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].info.path, "Archive/Projects/Demo");
    assert!(listed[0].info.archived_at.is_some());

    assert_eq!(
        t.ok(&["project:unarchive", "path=Archive/Projects/Demo"]),
        "Unarchived Archive/Projects/Demo -> Work/Demo\n"
    );
    assert!(t.exists("Work/Demo/.chats/c.md") && !t.exists("Archive/Projects/Demo"));
    assert!(!t.read("Work/Demo/project.md").contains("archived"));
}

#[test]
fn project_archive_rewrites_own_and_legacy_chat_links_and_skips_a_foreign_chat() {
    let t = T::new();
    t.default_archive();
    fs::write(t.data.path().join("device-id"), "dev-a\nhost\n").unwrap();
    make_project(&t, "Work/Demo");
    t.write("Work/Demo/Note.md", "# Note\n");
    let own_path = "Work/Demo/.chats/2026-01-01-own-22222222.md";
    let foreign_path = "Work/Demo/.chats/2026-01-01-foreign-11111111.md";
    let legacy_path = "Work/Demo/.chats/2026-01-01-legacy-33333333.md";
    let own = "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\n[[Work/Demo/Note]]\n";
    let foreign = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n[[Work/Demo/Note]]\n";
    let legacy =
        "---\nwriter-chat-id: 33333333-3333-4333-8333-333333333333\n---\n\n[[Work/Demo/Note]]\n";
    t.write(own_path, own);
    t.write(foreign_path, foreign);
    t.write(legacy_path, legacy);
    assert_eq!(
        t.ok(&["project:archive", "path=Work/Demo"]),
        "Archived Work/Demo -> Archive/Projects/Demo\n"
    );
    assert_eq!(
        t.read("Archive/Projects/Demo/.chats/2026-01-01-own-22222222.md"),
        own.replace("Work/Demo/Note", "Archive/Projects/Demo/Note"),
        "the own chat note's link follows the folder"
    );
    assert_eq!(
        t.read("Archive/Projects/Demo/.chats/2026-01-01-foreign-11111111.md"),
        foreign,
        "the foreign chat note is untouched"
    );
    assert_eq!(
        t.read("Archive/Projects/Demo/.chats/2026-01-01-legacy-33333333.md"),
        legacy.replace("Work/Demo/Note", "Archive/Projects/Demo/Note"),
        "the legacy chat note's link follows the folder"
    );
    t.ok(&["project:unarchive", "path=Archive/Projects/Demo"]);
    assert_eq!(
        t.read(own_path),
        own,
        "the own chat note's link comes back on unarchive"
    );
    assert_eq!(t.read(foreign_path), foreign);
}

#[test]
fn project_archive_honours_the_global_setting_and_refuses_bad_input() {
    let t = T::new();
    make_project(&t, "Work/Demo");
    fs::write(
        t.data.path().join("config"),
        "files.archive-folder = Old/Stuff\n",
    )
    .unwrap();
    assert_eq!(
        t.ok(&["project:archive", "path=Work/Demo"]),
        "Archived Work/Demo -> Old/Stuff/Projects/Demo\n"
    );
    // a folder outside the vault, a missing project, a plain folder and a missing path
    fs::write(
        t.data.path().join("config"),
        "files.archive-folder = ../out\n",
    )
    .unwrap();
    make_project(&t, "Work/Other");
    assert_eq!(t.code(&["project:archive", "path=Work/Other"]).0, EXIT_FAIL);
    assert!(t.exists("Work/Other/project.md"));
    assert_eq!(t.code(&["project:archive", "path=Nope"]).0, EXIT_FAIL);
    assert_eq!(t.code(&["project:archive", "path=Projects"]).0, EXIT_FAIL);
    assert_eq!(t.code(&["project:archive"]).0, EXIT_USAGE);
    assert_eq!(t.code(&["project:archive", "path=.obsidian"]).0, EXIT_FAIL);
}

#[test]
fn project_commands_follow_the_agent_feature_switch() {
    let t = T::new();
    make_project(&t, "Work/Demo");
    t.switch("agent", false);
    let o = t.run(&["project:archive", "path=Work/Demo"]);
    assert_eq!(o.code, EXIT_FAIL);
    assert!(
        o.stderr.contains("the agent feature is turned off"),
        "{}",
        o.stderr
    );
    assert!(t.exists("Work/Demo/project.md"));
}

#[test]
fn a_nested_feature_says_it_is_turned_off_with_its_parent() {
    let t = T::new();
    t.switch("agent", false);
    let o = t.run(&["run_python", "code=print(1)"]);
    assert_eq!(o.code, EXIT_FAIL);
    // the parent's name comes from its manifest, not from this test's wording of an id
    assert!(
        o.stderr
            .contains("the python feature is turned off with Agent"),
        "{}",
        o.stderr
    );
    // its own switch off says so in its own words, with the parent on
    t.switch("agent", true);
    t.switch("python", false);
    let o = t.run(&["run_python", "code=print(1)"]);
    assert!(
        o.stderr
            .contains("the python feature is turned off (features.python.enabled)"),
        "{}",
        o.stderr
    );
}

#[test]
fn icon_commands_set_get_and_remove_through_the_one_store() {
    let t = T::new();
    assert_eq!(
        t.code(&["icon:get", "path=Home.md"]).0,
        EXIT_FAIL,
        "no icon yet"
    );
    assert!(t
        .ok(&["icon:set", "path=Projects", "icon=emoji:📁"])
        .contains("Set emoji:📁 on Projects"));
    // a bare name, a note by file name, and a colour
    t.ok(&[
        "icon:set",
        "file=Beta",
        "icon=Rocket01Icon",
        "color=#ff8800",
    ]);
    assert_eq!(t.ok(&["icon:get", "path=Projects"]), "emoji:📁\n");
    assert_eq!(
        t.ok(&["icon:get", "path=Projects/Beta.md"]),
        "icon:Rocket01Icon\n"
    );
    let json = t.ok(&["icon:get", "path=Projects/Beta.md", "format=json"]);
    assert!(
        json.contains("\"source\": \"writer\"") && json.contains("#ff8800"),
        "{json}"
    );
    assert!(t
        .read(".writer/icons.json")
        .contains("\"Projects/Beta.md\""));
    t.ok(&["icon:remove", "path=Projects"]);
    assert_eq!(t.code(&["icon:get", "path=Projects"]).0, EXIT_FAIL);
}

#[test]
fn icon_commands_refuse_bad_input_and_never_touch_obsidian() {
    let t = T::new();
    assert_eq!(
        t.code(&["icon:set", "path=Home.md", "icon=smile"]).0,
        EXIT_FAIL
    );
    assert_eq!(
        t.code(&["icon:set", "path=Home.md", "icon=🚀", "color=red"])
            .0,
        EXIT_FAIL
    );
    assert_eq!(
        t.code(&["icon:set", "path=Nope.md", "icon=🚀"]).0,
        EXIT_FAIL
    );
    assert_eq!(t.code(&["icon:set", "path=Home.md"]).0, EXIT_USAGE);
    assert_eq!(
        t.code(&["icon:set", "path=.obsidian", "icon=🚀"]).0,
        EXIT_FAIL
    );
    assert_eq!(t.code(&["icon:set", "path=../x", "icon=🚀"]).0, EXIT_FAIL);
    assert!(!t.exists(".writer/icons.json"), "nothing was written");
}

#[test]
fn an_iconize_icon_shows_through_icon_get_and_is_hidden_by_remove() {
    let t = T::new();
    let data = ".obsidian/plugins/obsidian-icon-folder/data.json";
    t.write(data, r#"{"settings":{},"Home.md":"🏠"}"#);
    let before = t.read(data);
    assert_eq!(t.ok(&["icon:get", "path=Home.md"]), "emoji:🏠\n");
    assert!(t
        .ok(&["icon:get", "path=Home.md", "format=json"])
        .contains("\"source\": \"iconize\""));
    t.ok(&["icon:remove", "path=Home.md"]);
    assert_eq!(
        t.code(&["icon:get", "path=Home.md"]).0,
        EXIT_FAIL,
        "hidden, not revealed"
    );
    assert_eq!(t.read(data), before, "Iconize's file is never written");
}

#[test]
fn rename_and_delete_keep_the_icons_in_step() {
    let _on = crate::icons::TEST_SWITCH.lock();
    crate::icons::set_enabled(true);
    let t = T::new();
    t.ok(&["icon:set", "path=Projects/Beta.md", "icon=🎯"]);
    t.ok(&["move", "path=Projects/Beta.md", "name=Gamma"]);
    assert_eq!(t.ok(&["icon:get", "path=Projects/Gamma.md"]), "emoji:🎯\n");
    assert_eq!(t.code(&["icon:get", "path=Projects/Beta.md"]).0, EXIT_FAIL);
    t.ok(&["delete", "path=Projects/Gamma.md", "permanent"]);
    assert!(!t.read(".writer/icons.json").contains("Gamma"));
}

#[test]
fn icon_commands_follow_the_icons_feature_switch() {
    let t = T::new();
    t.switch("icons", false);
    for line in [
        &["icon:set", "path=Home.md", "icon=🚀"][..],
        &["icon:get", "path=Home.md"],
        &["icon:remove", "path=Home.md"],
    ] {
        let o = t.run(line);
        assert_eq!(o.code, EXIT_FAIL, "{line:?}");
        assert!(
            o.stderr.contains("the icons feature is turned off"),
            "{line:?}: {}",
            o.stderr
        );
    }
    assert!(!t.exists(".writer/icons.json"), "nothing was written");
}

#[cfg(unix)]
#[test]
fn move_refuses_a_symlinked_note_and_changes_nothing() {
    let t = T::new();
    std::os::unix::fs::symlink(
        t.vault.path().join("Projects/Beta.md"),
        t.vault.path().join("Link.md"),
    )
    .unwrap();
    let before = t.read("Home.md");
    let o = t.run(&["move", "path=Link.md", "to=Moved.md"]);
    assert_ne!(o.code, EXIT_OK, "{}", o.stdout);
    assert!(
        o.stderr.to_lowercase().contains("symbolic link"),
        "{}",
        o.stderr
    );
    assert!(std::fs::symlink_metadata(t.vault.path().join("Link.md")).is_ok());
    assert!(t.exists("Projects/Beta.md") && !t.exists("Moved.md"));
    assert_eq!(t.read("Home.md"), before);
    // dry-run is refused the same way
    assert_ne!(
        t.run(&["move", "path=Link.md", "to=Moved.md", "dry-run"])
            .code,
        EXIT_OK
    );
}

/// A script given as `code=-` reaches the command byte for byte: the CLI route of `run_python`
/// when Writer's MCP server is blocked (ADR 2026-12-01 addendum). Backslashes, quotes and the
/// final newline are the script's own.
#[test]
fn a_verbatim_script_on_stdin_arrives_byte_for_byte() {
    const SCRIPT: &str = "print(\"\\n\".join(['a', 'b']))\nx = '\\t'\n";
    let data = TempDir::new().unwrap();
    let env = Env {
        clipboard: Box::new(FakeClipboard(Rc::new(RefCell::new(None)), false)),
        launcher: Box::new(NoLauncher),
        read_stdin: || Ok(SCRIPT.to_string()),
        ..Env::for_tests(Some(data.path().to_path_buf()))
    };
    let argv = ["run_python", "code=-"].map(String::from);
    let inv = args::parse(&argv).unwrap();
    let spec = registry::find("run_python").unwrap();
    let parsed = args::validate(&inv, spec).unwrap();
    let ctx = Ctx::new(&env, data.path(), None);
    let resolved = resolve_verbatim_inputs(&ctx, inv.stdin_allowed, spec, parsed).unwrap();
    assert_eq!(resolved.get("code"), Some(SCRIPT));
    // a script's `@decorator` first line (more lines follow) is not a file name
    let argv = [
        "run_python".to_string(),
        "code=@d\ndef f(): pass".to_string(),
    ];
    let inv = args::parse(&argv).unwrap();
    let parsed = args::validate(&inv, spec).unwrap();
    let resolved = resolve_verbatim_inputs(&ctx, true, spec, parsed).unwrap();
    assert_eq!(resolved.get("code"), Some("@d\ndef f(): pass"));
}

/// `skill_update` takes its description and body as verbatim text, like `skill_create`: on the
/// shell route `body=-` is standard input byte for byte and an inline value keeps its backslashes
/// and quotes, so the digest of the call is the same bytes as over MCP (`identity` normalisation).
#[test]
fn skill_update_text_arrives_unchanged_on_the_shell_route() {
    const BODY: &str = "a\\b \"q\"\n";
    let data = TempDir::new().unwrap();
    let env = Env {
        clipboard: Box::new(FakeClipboard(Rc::new(RefCell::new(None)), false)),
        launcher: Box::new(NoLauncher),
        read_stdin: || Ok(BODY.to_string()),
        ..Env::for_tests(Some(data.path().to_path_buf()))
    };
    let spec = registry::find("skill_update").unwrap();
    let ctx = Ctx::new(&env, data.path(), None);
    let resolve = |line: &[&str]| {
        let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
        let inv = args::parse(&argv).unwrap();
        let parsed = args::validate(&inv, spec).unwrap();
        resolve_verbatim_inputs(&ctx, inv.stdin_allowed, spec, parsed).unwrap()
    };
    let from_stdin = resolve(&["skill_update", "name=x", "body=-"]);
    assert_eq!(from_stdin.get("body"), Some(BODY));
    let inline_body = format!("body={BODY}");
    let inline = resolve(&[
        "skill_update",
        "name=x",
        &inline_body,
        &format!("description={BODY}"),
    ]);
    assert_eq!(inline.get("body"), Some(BODY));
    assert_eq!(inline.get("description"), Some(BODY));
    // standard input is read once: `body=-` with `code=-` is refused by name, never one of them
    // silently empty
    let argv: Vec<String> = ["skill_update", "name=x", "body=-", "code=-"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let inv = args::parse(&argv).unwrap();
    let parsed = args::validate(&inv, spec).unwrap();
    let Err(CliError::Usage(e)) = resolve_verbatim_inputs(&ctx, inv.stdin_allowed, spec, parsed)
    else {
        panic!("refused");
    };
    assert!(e.contains("body=- and code=-"), "{e}");
}

/// ADR 2026-12-16: `skill_update`'s `code` is `run_python`'s: inline, `code=-` (a here-document or
/// a file from anywhere on standard input) and `code=@<vault file>` give the same text, which is
/// what the call forwards to the app, so the same script plans the same change on every route.
#[test]
fn skill_update_code_is_the_same_text_inline_on_stdin_and_from_a_vault_file() {
    const SCRIPT: &str = "from pathlib import Path\np = Path('SKILL.md')\np.write_text(p.read_text().replace('a', 'b'))\n";
    let data = TempDir::new().unwrap();
    fs::write(data.path().join("update.py"), SCRIPT).unwrap();
    let env = Env {
        clipboard: Box::new(FakeClipboard(Rc::new(RefCell::new(None)), false)),
        launcher: Box::new(NoLauncher),
        read_stdin: || Ok(SCRIPT.to_string()),
        ..Env::for_tests(Some(data.path().to_path_buf()))
    };
    let spec = registry::find("skill_update").unwrap();
    let ctx = Ctx::new(&env, data.path(), None);
    let resolve = |line: &[&str]| {
        let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
        let inv = args::parse(&argv).unwrap();
        let parsed = args::validate(&inv, spec).unwrap();
        resolve_verbatim_inputs(&ctx, inv.stdin_allowed, spec, parsed).unwrap()
    };
    let inline = format!("code={SCRIPT}");
    for line in [
        vec!["skill_update", "name=x", inline.as_str()],
        vec!["skill_update", "name=x", "code=-"],
        vec!["skill_update", "name=x", "code=@update.py"],
    ] {
        assert_eq!(resolve(&line).get("code"), Some(SCRIPT), "{line:?}");
    }
    // a parameter the list does not offer still parses: the app refuses it with the hint
    let edits = r#"edits=[{"old":"a","new":"b"}]"#;
    assert_eq!(
        resolve(&["skill_update", "name=x", edits]).get("edits"),
        Some(r#"[{"old":"a","new":"b"}]"#)
    );
}

/// A vault with a shelved note in the default archive folder, linked from and linking to live
/// notes (`SPECs/search-spec.md` "Archive").
fn archive_vault() -> T {
    let t = T::new();
    t.default_archive();
    t.write(
        "Archive/Projects/Shelf/Shelved.md",
        "shelved [[Beta]] zebrafish\n",
    );
    t.write("Home2.md", "see [[Shelved]] and zebrafish live\n");
    t
}

#[test]
fn an_archived_note_is_left_out_of_search_and_files_unless_archived_is_set() {
    let t = archive_vault();
    let shelved = "Archive/Projects/Shelf/Shelved.md";
    for line in [
        &["search", "query=zebrafish"][..],
        &["search", "query=/zebrafish/"],
        &["search:context", "query=zebrafish"],
        &["search:context", "query=/zebrafish/"],
        &["search", "query=kind:note path=Archive"],
        &["files"],
    ] {
        let out = t.ok(line);
        assert!(!out.contains(shelved), "{line:?}: {out}");
    }
    assert!(t.ok(&["search", "query=zebrafish"]).contains("Home2.md"));
    assert!(!t.ok(&["folders"]).contains("Archive"));
    // the `archived` flag brings it back everywhere
    for line in [
        &["search", "query=zebrafish", "archived"][..],
        &["search", "query=/zebrafish/", "archived"],
        &["search:context", "query=zebrafish", "archived"],
        &["files", "archived"],
    ] {
        assert!(t.ok(line).contains(shelved), "{line:?}");
    }
    assert!(t
        .ok(&["folders", "archived"])
        .contains("Archive/Projects/Shelf"));
    // an explicit scope inside the archive is a choice: it lists what is there
    assert!(t
        .ok(&["files", "folder=Archive/Projects/Shelf"])
        .contains(shelved));
    assert!(t
        .ok(&["folders", "folder=Archive/Projects"])
        .contains("Archive/Projects/Shelf"));
    for line in [
        &["search", "query=zebrafish", "path=Archive"][..],
        &["search", "query=zebrafish", "path=Archive/Projects"],
        &["search", "query=/zebrafish/", "path=Archive/Projects/Shelf"],
        &["search:context", "query=zebrafish", "path=Archive"],
    ] {
        assert!(t.ok(line).contains(shelved), "{line:?}");
    }
}

#[test]
fn an_archived_note_still_takes_part_in_links_and_backlinks() {
    let t = archive_vault();
    // the archived note is a link target and a link source, found by name
    assert_eq!(t.linking_notes("file=Shelved"), 1);
    assert!(t.linking_notes("file=Beta") >= 2);
    let unresolved = t.ok(&["graph:unresolved"]);
    assert!(!unresolved.contains("Shelved"), "{unresolved}");
    assert!(t
        .ok(&["file", "path=Archive/Projects/Shelf/Shelved.md"])
        .contains("Shelved"));
}

#[test]
fn the_archive_setting_moves_a_note_in_and_out_of_search_without_a_reindex() {
    let t = archive_vault();
    t.write("Old/Stuff/Gone.md", "gone zebrafish\n");
    let gone = "Old/Stuff/Gone.md";
    assert!(t.ok(&["search", "query=zebrafish"]).contains(gone));
    t.set_config("files.archive-folder", "Old/Stuff");
    let out = t.ok(&["search", "query=zebrafish"]);
    assert!(!out.contains(gone), "{out}");
    // the old default folder is searchable again
    assert!(out.contains("Archive/Projects/Shelf/Shelved.md"), "{out}");
    // unset is the default again
    t.default_archive();
    assert!(t.ok(&["search", "query=zebrafish"]).contains(gone));
}

#[test]
fn with_the_agent_feature_off_the_archive_is_still_left_out() {
    let t = archive_vault();
    t.switch("agent", false);
    let shelved = "Archive/Projects/Shelf/Shelved.md";
    assert!(!t.ok(&["search", "query=zebrafish"]).contains(shelved));
    assert!(!t.ok(&["files"]).contains(shelved));
    assert!(t
        .ok(&["search", "query=zebrafish", "archived"])
        .contains(shelved));
}

/// A parameter is plain, verbatim or literal, never verbatim and literal at once (the kinds are
/// two flags of `ParamSpec`, not one field, while other modules read `verbatim` directly).
#[test]
fn no_parameter_is_both_verbatim_and_literal() {
    for spec in registry::commands() {
        for p in spec.params {
            assert!(!(p.verbatim && p.literal), "{} {}", spec.name, p.name);
        }
    }
}

/// The calls only a `writer` process of its own may make (no feature scope; the whole process).
const UNSCOPED: &[&str] = &["Spawner::detached()", "harden_process()"];

/// `(file, function)` of the one seam that decides (`Env::spawner`).
const SEAMS: &[(&str, &str)] = &[("src/cli/mod.rs", "spawner")];

/// The calls of [`UNSCOPED`] in `text` (a handler file, `rel` its path) whose function does not ask
/// first, on a line of its own, `if ctx.env.in_app()` or `if !ctx.env.in_app()`; a mention in a
/// comment or anywhere else is no guard. Test modules (`#[cfg(test)] mod ...`) are left out.
fn unguarded(rel: &str, text: &str) -> Vec<String> {
    let code = text.split("#[cfg(test)]\nmod ").next().unwrap();
    let mut bad = Vec::new();
    for pattern in UNSCOPED {
        for (at, _) in code.match_indices(pattern) {
            let before = &code[..at];
            let Some(fn_at) = before.rfind("fn ") else {
                bad.push(format!("{rel}: {pattern} outside a function"));
                continue;
            };
            let name: String = before[fn_at + 3..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let guarded = before[fn_at..].lines().any(|l| {
                let l = l.trim_start();
                l.starts_with("if ctx.env.in_app()") || l.starts_with("if !ctx.env.in_app()")
            });
            let seam = SEAMS.iter().any(|(f, n)| rel.ends_with(f) && *n == name);
            if !guarded && !seam {
                bad.push(format!("{rel}: {name} calls {pattern}"));
            }
        }
    }
    bad
}

/// ADR 2026-12-15, review fixes 1 and F4: the handlers a chat's in-process tool reaches run inside
/// the app. A detached spawner (no feature scope) or `harden_process` (the whole process) in one of
/// them is only right in a `writer` process of its own: each sits in a function that asks
/// `if ctx.env.in_app()` first, or is the one seam that decides (`Env::spawner`). Scans the core
/// handlers (`cli/`) and every feature's `rust/cli.rs`.
#[test]
fn no_handler_reachable_in_process_starts_unscoped_or_hardens_the_app_unguarded() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(manifest.join("src/cli"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .filter(|p| !p.to_string_lossy().ends_with("tests.rs"))
        .collect();
    for feature in std::fs::read_dir(manifest.join("../features")).unwrap() {
        let cli = feature.unwrap().path().join("rust/cli.rs");
        if cli.exists() {
            files.push(cli);
        }
    }
    let mut bad = Vec::new();
    let mut seen = 0;
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let rel = file
            .strip_prefix(manifest)
            .unwrap_or(&file)
            .to_string_lossy()
            .into_owned();
        seen += UNSCOPED
            .iter()
            .map(|p| {
                text.split("#[cfg(test)]\nmod ")
                    .next()
                    .unwrap()
                    .matches(p)
                    .count()
            })
            .sum::<usize>();
        bad.extend(unguarded(&rel, &text));
    }
    assert!(seen > 0, "the scan found the seam at least");
    assert!(bad.is_empty(), "unguarded in a handler: {bad:?}");
}

/// The scan's own rule: a commented `in_app()` or a mere mention is no guard; an `if` line is; a
/// test module is skipped.
#[test]
fn the_unscoped_scan_takes_only_an_if_line_as_a_guard() {
    let commented =
        "fn a(ctx: &Ctx) {\n    // if ctx.env.in_app() { return }\n    harden_process();\n}\n";
    assert_eq!(unguarded("x.rs", commented).len(), 1);
    let mention = "fn a(ctx: &Ctx) {\n    let _ = ctx.env.in_app();\n    Spawner::detached();\n}\n";
    assert_eq!(unguarded("x.rs", mention).len(), 1);
    let guarded = "fn a(ctx: &Ctx) {\n    if ctx.env.in_app() {\n        return;\n    }\n    harden_process();\n}\n";
    assert!(unguarded("x.rs", guarded).is_empty());
    let in_tests =
        "fn a() {}\n#[cfg(test)]\nmod login_tests {\n    fn b() { harden_process(); }\n}\n";
    assert!(unguarded("x.rs", in_tests).is_empty());
}

/// A fact of a list is computed once for the whole list, and asked again by the next list and
/// outside any (a switch changes the next list); a list inside a list is the outer one.
#[test]
fn a_list_fact_is_computed_once_per_list() {
    use crate::cli::registry::{list_fact, one_list};
    let asked = std::cell::Cell::new(0);
    let ask = || {
        list_fact("test.fact", || {
            asked.set(asked.get() + 1);
            true
        })
    };
    one_list(|| {
        ask();
        ask();
        one_list(ask);
    });
    assert_eq!(asked.get(), 1);
    one_list(ask);
    assert_eq!(asked.get(), 2);
    ask();
    ask();
    assert_eq!(asked.get(), 4);
}

#[test]
fn search_where_filters_on_properties_with_the_bases_language() {
    let t = T::new();
    // alone: every file the filter accepts, no lines
    assert_eq!(
        t.ok(&["search", "where=status == \"done\""]),
        "Projects/Beta.md\n"
    );
    assert_eq!(
        t.ok(&[
            "search",
            "where=priority >= 1 && due < date(\"2025-01-01\")"
        ]),
        "Projects/Alpha.md\n"
    );
    assert_eq!(
        t.ok(&["search", "where=aliases.contains(\"Al\")"]),
        "Projects/Alpha.md\n"
    );
    assert_eq!(
        t.ok(&["search", "where=file.hasTag(\"project\")", "format=json"]),
        "[\n  \"Projects/Alpha.md\"\n]\n"
    );
    // ANDed with the text: a word both notes hold, narrowed by the filter
    assert_eq!(
        t.ok(&["search", "query=beta", "where=status == \"active\""]),
        "Projects/Alpha.md\n"
    );
    // with the scope and the boolean query
    assert_eq!(
        t.ok(&[
            "search",
            "query=needle OR plan",
            "where=priority == 1",
            "path=Projects"
        ]),
        "Projects/Beta.md\n"
    );
    assert_eq!(
        t.ok(&["search:context", "query=needle", "where=status == \"done\""]),
        "Projects/Beta.md:6: beta body with the word Needle\n"
    );
    // nothing accepted says so, naming the filter
    assert_eq!(
        t.ok(&["search", "where=status == \"nope\""]),
        "No matches (where=status == \"nope\")\n"
    );
    assert_eq!(
        t.ok(&["search", "where=status == \"nope\"", "format=json"]),
        "[]\n"
    );
    assert_eq!(
        t.ok(&["search", "where=status == \"done\"", "total"]),
        "1\n"
    );
}

#[test]
fn search_where_errors_name_the_cause_and_never_return_an_empty_result() {
    let t = T::new();
    // a syntax error carries the engine's position and the expression
    let o = t.run(&["search", "where=status =="]);
    assert_eq!(o.code, 1, "{}", o.stderr);
    assert!(
        o.stderr.contains("where `status ==`") && o.stderr.contains("column"),
        "{}",
        o.stderr
    );
    // an evaluation error is an explicit error too (a filter error is an error state, never a miss)
    let o = t.run(&["search", "where=nosuchfunction(1)"]);
    assert_eq!(o.code, 1, "{}", o.stderr);
    assert!(o.stderr.contains("nosuchfunction"), "{}", o.stderr);
    // neither query nor where, and a regex scan with where, are usage errors
    assert_eq!(t.code(&["search"]).0, 2);
    assert_eq!(
        t.code(&["search", "query=/beta/", "where=priority == 1"]).0,
        2
    );
}

#[test]
fn functions_lists_the_filter_language_from_the_engines_own_table() {
    let t = T::new();
    let all = t.ok(&["functions"]);
    assert!(all.contains("hasTag") && all.contains("contains"), "{all}");
    let one = t.ok(&["functions", "name=hasTag"]);
    assert_eq!(one.lines().count(), 1, "{one}");
    assert!(one.contains("[on file]"), "{one}");
    let (code, out) = t.code(&["functions", "name=zzz"]);
    assert_ne!(code, 0);
    assert!(out.contains("no function named zzz"), "{out}");
    let j = json_of(&t, &["functions", "name=hasTag", "format=json"]);
    assert_eq!(j[0]["name"], "hasTag");
}

/// The language is written once (`index::query_help`, built from the filter registry): the CLI help, the MCP
/// tool schema, the skill and the spec must all carry its operators, every filter key and the
/// `where` argument, so a new filter or operator that is not documented everywhere fails here.
#[test]
fn the_query_language_is_documented_the_same_everywhere() {
    let help = crate::index::query_help();
    let operators = [
        "AND",
        "OR",
        "NOT",
        "( )",
        "NOT > AND > OR",
        "uppercase",
        "tag:budget OR",
    ];
    let keys = crate::index::filter_keys();
    for k in &keys {
        assert!(help.contains(&format!("{k}:")), "QUERY_HELP lacks {k}:");
    }
    for o in operators {
        assert!(help.contains(o), "QUERY_HELP lacks {o}");
    }
    let search = |name: &str| {
        super::registry::commands()
            .find(|c| c.name == name)
            .unwrap()
    };
    for name in ["search", "search:context"] {
        let spec = search(name);
        let q = spec.params.iter().find(|p| p.name == "query").unwrap();
        assert_eq!(q.text(), help, "{name} query= is not the one text");
        for p in ["query", "where", "path", "limit", "format"] {
            let param = spec.params.iter().find(|x| x.name == p).unwrap();
            assert!(
                param.text().len() > 20,
                "{name} {p}= has no real description"
            );
        }
        let w = spec.params.iter().find(|p| p.name == "where").unwrap();
        assert!(w.desc.contains("Bases") && w.desc.contains("writer functions"));
        assert!(
            !spec
                .params
                .iter()
                .find(|p| p.name == "query")
                .unwrap()
                .required
        );
        for flag in ["case", "score"] {
            assert!(
                spec.flags.iter().any(|f| f.0 == flag && f.1.len() > 20),
                "{name} {flag}"
            );
        }
    }
    // the skill and the spec carry the same operators and every key
    let root = env!("CARGO_MANIFEST_DIR");
    let skill = fs::read_to_string(format!("{root}/skills/writer-search/SKILL.md")).unwrap();
    let spec = fs::read_to_string(format!("{root}/../../../SPECs/search-spec.md")).unwrap();
    for (what, text) in [
        ("the writer-search skill", &skill),
        ("search-spec.md", &spec),
    ] {
        for k in &keys {
            assert!(text.contains(&format!("`{k}:")), "{what} lacks {k}:");
        }
        for o in ["`AND`", "`OR`", "`NOT`", "where", "NOT` > `AND` > `OR"] {
            assert!(text.contains(o), "{what} lacks {o}");
        }
    }
    // every filter row of the skill and the spec is the registry's, line by line (the generated
    // tables), and its doc is in the help
    for (what, text) in [
        ("the writer-search skill", &skill),
        ("search-spec.md", &spec),
    ] {
        for (keys, doc) in crate::index::filter_rows() {
            assert!(
                text.lines()
                    .any(|l| l.starts_with(&format!("| {keys} "))
                        && l.contains(&format!("| {doc} "))),
                "{what} has no row for {keys}: {doc}"
            );
            assert!(
                help.contains(doc.split(':').next().unwrap()),
                "help lacks {doc}"
            );
        }
    }
    // the kinds the help names are the registry's unscoped ones; the spec states the limits
    let scoped = crate::index::kinds::scoped_ids();
    for id in crate::index::kinds::ids() {
        if !scoped.contains(&id) {
            assert!(help.contains(id), "QUERY_HELP lacks kind {id}");
        }
    }
    for (name, n) in [
        ("CASE_SCAN_CAP", crate::index::CASE_SCAN_CAP),
        ("MAX_QUERY_CHARS", crate::index::MAX_QUERY_CHARS),
        ("MAX_TERMS", crate::index::MAX_TERMS),
        ("MAX_DEPTH", crate::index::MAX_DEPTH),
    ] {
        assert!(
            spec.contains(&n.to_string()),
            "search-spec.md lacks {name} ({n})"
        );
    }
}

#[cfg(unix)]
#[cfg(unix)]
#[test]
fn title_refuses_an_own_chat_note_through_a_leaf_or_folder_alias() {
    let t = T::new();
    fs::write(t.data.path().join("device-id"), "dev-a\nhost\n").unwrap();
    let own = "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\nBody.\n";
    t.write(".writer/chats/own.md", own);
    std::os::unix::fs::symlink(
        t.vault.path().join(".writer/chats/own.md"),
        t.vault.path().join("Leaf.md"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        t.vault.path().join(".writer/chats"),
        t.vault.path().join("Alias"),
    )
    .unwrap();
    for path in ["Leaf.md", "Alias/own.md"] {
        let o = t.run(&["title", &format!("path={path}"), "set=Hijacked"]);
        assert_ne!(o.code, EXIT_OK, "{path}: {}", o.stdout);
        assert!(
            o.stderr.contains("goes through a link"),
            "{path}: {}",
            o.stderr
        );
        assert_eq!(t.read(".writer/chats/own.md"), own, "{path}");
        assert!(
            !t.read(".writer/chats/own.md").contains("Hijacked"),
            "{path}"
        );
    }
    // a plain note and the typed real path still work, and `file=` (no typed path) still works
    t.write("Plain.md", "---\ntitle: Old\n---\n# Heading\n");
    t.ok(&["title", "path=Plain.md", "set=New"]);
    assert!(t.read("Plain.md").contains("title: New"));
    t.ok(&["title", "file=Plain", "set=ByFile"]);
    assert!(t.read("Plain.md").contains("title: ByFile"));
    t.ok(&["title", "path=.writer/chats/own.md", "set=Own title"]);
    assert!(t.read(".writer/chats/own.md").contains("title: Own title"));
}

#[test]
fn move_and_title_refuse_a_chat_note_through_a_folder_alias() {
    let t = T::new();
    fs::write(t.data.path().join("device-id"), "dev-a\nhost\n").unwrap();
    let foreign = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\nBody.\n";
    t.write(".writer/chats/foreign.md", foreign);
    std::os::unix::fs::symlink(
        t.vault.path().join(".writer/chats"),
        t.vault.path().join("Alias"),
    )
    .unwrap();
    let o = t.run(&["move", "path=Alias/foreign.md", "to=moved.md"]);
    assert_ne!(o.code, EXIT_OK, "{}", o.stdout);
    assert!(
        o.stderr
            .contains(crate::agent::chat_store::ownership_refused_message()),
        "{}",
        o.stderr
    );
    let o = t.run(&["title", "path=Alias/foreign.md", "set=Hijacked"]);
    assert_ne!(o.code, EXIT_OK, "{}", o.stdout);
    assert!(
        o.stderr
            .contains(crate::agent::chat_store::ownership_refused_message()),
        "{}",
        o.stderr
    );
    assert_eq!(t.read(".writer/chats/foreign.md"), foreign);
    assert!(!t.exists("moved.md"));
}

#[test]
fn env_device_id_reads_the_data_dir_id_without_minting_one() {
    let _env = ENV_LOCK.lock();
    let dir = TempDir::new().unwrap();
    let env = Env::for_tests(Some(dir.path().to_path_buf()));
    assert_eq!(env.device_id(), None);
    assert!(
        !dir.path().join("device-id").exists(),
        "reading never mints an id"
    );
    fs::write(dir.path().join("device-id"), "dev-a\nhost\n").unwrap();
    assert_eq!(env.device_id().as_deref(), Some("dev-a"));
    // no app_data_dir: the CLI's own directory (WRITER_INDEX_DIR) is read, never minted either
    let cli = TempDir::new().unwrap();
    fs::write(cli.path().join("device-id"), "dev-c\nhost\n").unwrap();
    std::env::set_var(crate::index::paths::INDEX_DIR_ENV, cli.path());
    let via_dir = Env::for_tests(None).device_id();
    std::env::remove_var(crate::index::paths::INDEX_DIR_ENV);
    assert_eq!(via_dir.as_deref(), Some("dev-c"));
}

#[test]
fn cli_commands_read_the_device_id_from_the_cli_data_dir() {
    let _env = ENV_LOCK.lock();
    let t = T::new();
    let cli = TempDir::new().unwrap();
    fs::write(cli.path().join("device-id"), "dev-a\nhost\n").unwrap();
    fs::write(
        cli.path().join("config"),
        "files.archive-folder = Archive\n",
    )
    .unwrap();
    let env = Env {
        app_data_dir: None,
        ..t.env(false)
    };
    std::env::set_var(crate::index::paths::INDEX_DIR_ENV, cli.path());
    let run = |line: &[&str]| {
        let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
        execute(&argv, t.vault.path(), &env)
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // an own chat note and its own referrer move; a foreign note is still refused
        let own_path = ".writer/chats/2026-01-01-own-22222222.md";
        let ref_path = ".writer/chats/2026-01-02-own-ref-44444444.md";
        let foreign_path = ".writer/chats/2026-01-01-foreign-11111111.md";
        let own = "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\n[[2026-01-01-own-22222222]]\n";
        let own_ref = "---\nwriter-chat-id: 44444444-4444-4444-8444-444444444444\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\n[[2026-01-01-own-22222222]]\n";
        let foreign = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n[[2026-01-01-own-22222222]]\n";
        t.write(own_path, own);
        t.write(ref_path, own_ref);
        t.write(foreign_path, foreign);
        let o = run(&[
            "move",
            &format!("path={own_path}"),
            "to=.writer/chats/2026-01-03-moved-22222222.md",
        ]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        let new_stem = "2026-01-03-moved-22222222";
        assert_eq!(
            t.read(ref_path),
            own_ref.replace("2026-01-01-own-22222222", new_stem),
            "the own referrer follows the move"
        );
        assert_eq!(
            t.read(foreign_path),
            foreign,
            "the foreign note is not rewritten"
        );
        let o = run(&[
            "move",
            &format!("path={foreign_path}"),
            "to=.writer/chats/2026-01-04-x-11111111.md",
        ]);
        assert_ne!(o.code, EXIT_OK, "{}", o.stdout);
        assert!(
            o.stderr
                .contains(crate::agent::chat_store::ownership_refused_message()),
            "{}",
            o.stderr
        );
        assert_eq!(t.read(foreign_path), foreign);

        // retitling an own chat note reads the same device id
        let own_title = "---\nwriter-chat-id: 55555555-5555-4555-8555-555555555555\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\nBody.\n";
        let own_title_path = ".writer/chats/2026-01-05-own-title-55555555.md";
        t.write(own_title_path, own_title);
        let o = run(&["title", &format!("path={own_title_path}"), "set=Own title"]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert!(t.read(own_title_path).contains("title: Own title"));

        // project:archive rewrites an own chat note inside the project
        let project = "Work/Demo";
        t.write(
            &format!("{project}/project.md"),
            "---\ncopilot-project-id: p9\ncopilot-project-name: Demo\n---\nbody\n",
        );
        t.write(&format!("{project}/Note.md"), "# Note\n");
        let own_chat = "---\nwriter-chat-id: 66666666-6666-4666-8666-666666666666\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\n[[Work/Demo/Note]]\n";
        let foreign_chat = "---\nwriter-chat-id: 77777777-7777-4777-8777-777777777777\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n[[Work/Demo/Note]]\n";
        let own_chat_path = format!("{project}/.chats/2026-01-06-own-66666666.md");
        let foreign_chat_path = format!("{project}/.chats/2026-01-07-foreign-77777777.md");
        t.write(&own_chat_path, own_chat);
        t.write(&foreign_chat_path, foreign_chat);
        let o = run(&["project:archive", &format!("path={project}")]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert_eq!(
            t.read("Archive/Projects/Demo/.chats/2026-01-06-own-66666666.md"),
            own_chat.replace("Work/Demo/Note", "Archive/Projects/Demo/Note"),
            "the own chat note's link follows the archived project"
        );
        assert_eq!(
            t.read("Archive/Projects/Demo/.chats/2026-01-07-foreign-77777777.md"),
            foreign_chat,
            "the foreign chat note is untouched"
        );
    }));
    std::env::remove_var(crate::index::paths::INDEX_DIR_ENV);
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
