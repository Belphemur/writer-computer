//! Inventory: every use of the file system by a plain path, in the whole crate and the features'
//! Rust. On a headless host Writer runs as a user that may read what the agent may not, and the
//! agent can put a link where a vault file or a folder above it was. So a file of the vault is
//! read, written, made, renamed and removed through `open_folder` (or `vault_ops`, which does), and
//! what still names a file by its path is listed here with why that is safe. The counts are pinned:
//! one more use in a listed file fails too, so it is looked at.
//!
//! It reads the text of the code, not its meaning: a call through a crate that opens files itself
//! (`gix`, `rusqlite`, `ignore`, a started program) is not seen, nor is `is_dir()` of metadata told
//! from `is_dir()` of a path (both are counted).

use regex_lite::Regex;
use std::collections::BTreeMap;
use std::path::Path;

/// (why it is safe, the files it is said of and how many uses each has).
type Table = &'static [(&'static str, &'static [(&'static str, usize)])];

/// Uses that read, write, make, rename or remove what is at the path.
const CONTENT: Table = &[
    (
        "Writer's own folders (app data, logs, the agents' programs), which a server's agent cannot write (its confinement), or a new private entry of the temporary folder",
        &[
            ("agent/cli_launcher.rs", 3),
            ("agent/mcp_servers.rs", 2),
            ("agent/mcp_wiring.rs", 1),
            ("agent/model_cache.rs", 4),
            ("agent/pending_delete.rs", 4),
            ("agent/route_memory.rs", 3),
            ("agent/vault_identity.rs", 2),
            ("cli/vault.rs", 1),
            ("commands/logs.rs", 1),
            ("commands/recents.rs", 4),
            ("commands/workspace.rs", 6),
            ("config.rs", 7),
            ("control/devices.rs", 2),
            ("control/identity.rs", 5),
            ("control/pairing.rs", 12),
            ("device.rs", 3),
            ("features/agent/rust/host_ports.rs", 1),
            ("features/gateway/rust/core/store.rs", 6),
            ("host_secret.rs", 3),
            ("features/gateway/rust/matrix/matrix_transport.rs", 18),
            ("features/opencode/rust/plugin_tools.rs", 7),
            ("features/opencode/rust/server.rs", 4),
            ("features/recovery.rs", 4),
            ("features/server/rust/store.rs", 2),
            ("features/skills/rust/manifests.rs", 3),
            ("git/location.rs", 2),
            ("git/signing.rs", 2),
            // the 0700 folder of one call of `ssh`
            ("git/ssh.rs", 2),
            ("git/vouch.rs", 3),
            ("hotkeys.rs", 6),
            ("index/schema.rs", 3),
            ("ipc/client.rs", 1),
            ("ipc/endpoint.rs", 10),
            ("ipc/server.rs", 3),
            ("logging.rs", 5),
            ("logging/tail.rs", 1),
            ("managed_skills/bundle_dir.rs", 13),
            ("managed_skills/migrate.rs", 3),
            ("managed_skills/mod.rs", 1),
            ("managed_skills/user_dir.rs", 9),
            ("plugin_consent.rs", 3),
            ("previews.rs", 4),
            ("serve/agents.rs", 4),
            ("serve/cli.rs", 2),
            ("serve/health.rs", 2),
            ("serve/secret_move.rs", 5),
            ("serve/secrets.rs", 2),
            ("settings_snapshot.rs", 3),
            ("spawn_identity.rs", 2),
            ("skills_state.rs", 3),
            ("spellcheck/dictionaries.rs", 12),
            ("spellcheck/ignored.rs", 3),
            ("telemetry.rs", 5),
            ("updater.rs", 3),
        ],
    ),
    (
        "a run's own folder under the app data, made by Writer; a vault file is read into it through `open_folder`",
        &[
            ("pysandbox/chat_tmp.rs", 1),
            ("pysandbox/chat_tmp_files.rs", 2),
            ("pysandbox/engine.rs", 1),
            ("pysandbox/envs.rs", 4),
            ("pysandbox/layer.rs", 2),
            ("pysandbox/policy.rs", 2),
            ("pysandbox/run.rs", 10),
            ("pysandbox/skill.rs", 2),
            ("pysandbox/stage.rs", 39),
        ],
    ),
    (
        "the desktop's: a window, a community plugin or an installer asks it, none of which runs on a host",
        &[
            ("cli_install.rs", 4),
            ("commands/fs.rs", 5),
            ("dropped.rs", 6),
            ("plugin_env.rs", 2),
            ("plugin_home_files.rs", 7),
            ("plugin_store.rs", 7),
            ("plugins.rs", 18),
        ],
    ),
    (
        "a file of the user's outside the vault, picked or imported on a desktop",
        &[
            ("agent/memory.rs", 1),
            ("attachments.rs", 1),
            ("git/forgejo.rs", 1),
            // the encrypted export of the user's secrets, where they save it or choose it
            ("secret_entry/transfer.rs", 1),
        ],
    ),
    (
        "the system's own files",
        &[
            ("ipc/peer.rs", 2),
            ("local_time.rs", 1),
            // the version of the kernel
            ("platform.rs", 1),
            ("pysandbox/boot.rs", 1),
            ("pysandbox/mode.rs", 1),
        ],
    ),
    (
        "a small regular file of which only a yes or no leaves the function",
        &[
            ("agent/gate_source.rs", 1),
            ("agent/project_context.rs", 1),
            ("agent/shell_gate.rs", 1),
            ("features/skills/rust/write.rs", 1),
        ],
    ),
    (
        "the repository's own `config`, `HEAD` or `info/attributes`: only whether it has some words is kept",
        &[
            ("git/lfs.rs", 1),
            ("git/mod.rs", 1),
            ("git/repo.rs", 1),
        ],
    ),
    (
        "the opened folder itself: its form off Unix, and its walk from `/`",
        &[
            ("open_folder.rs", 19),
            ("pysandbox/nofollow.rs", 3),
            ("pysandbox/tree_walk.rs", 4),
        ],
    ),
    (
        "the one read of a skill's files: opened with no link followed at its name, and where it really is checked on the opened file",
        &[
            ("skills_run.rs", 1),
        ],
    ),
    (
        "a vault file is hashed or judged to be text; its bytes stay in the function, so a link an agent put there tells it no more than whether the file is the one of before the run",
        &[
            ("pysandbox/writeback.rs", 3),
        ],
    ),
    (
        "a helper of the tests",
        &[
            ("vault_ops.rs", 2),
        ],
    ),
];

/// Uses that learn a name, a size, a time or where a path leads, and move no byte.
const LOOKS: Table = &[
    (
        "Writer's own folders and the programs it starts",
        &[
            ("agent/binary.rs", 1),
            ("agent/cli_launcher.rs", 3),
            ("agent/program_file.rs", 1),
            // is this a container (`/.dockerenv`)?
            ("pysandbox/mode.rs", 1),
            // the folders no agent may see, and what is beside them
            ("agent_confinement.rs", 5),
            ("cli/vault.rs", 6),
            ("commands/recents.rs", 4),
            ("control/identity.rs", 10),
            ("control/pairing.rs", 6),
            ("features/gateway/rust/core/store.rs", 5),
            ("features/gateway/rust/matrix/matrix_transport.rs", 6),
            ("features/opencode/rust/plugin_tools.rs", 14),
            ("features/opencode/rust/server.rs", 1),
            ("features/server/rust/commands.rs", 1),
            ("features/skills/rust/manifests.rs", 2),
            ("git/location.rs", 8),
            // the vault's folder as the name of its mounted key, twice, and the folders a killed server
            // on a Mac left in its temp folder
            ("git/ssh.rs", 5),
            ("git/transport.rs", 3),
            ("hotkeys.rs", 3),
            ("index/exempt.rs", 5),
            ("index/schema.rs", 1),
            ("ipc/endpoint.rs", 1),
            ("ipc/peer.rs", 3),
            ("ipc/server.rs", 2),
            ("local_time.rs", 2),
            ("logging.rs", 5),
            ("logging/tail.rs", 1),
            ("managed_skills/bundle_dir.rs", 17),
            ("managed_skills/user_dir.rs", 4),
            ("previews.rs", 6),
            ("serve/agents.rs", 1),
            ("serve/cli.rs", 7),
            ("serve/health.rs", 1),
            ("spellcheck/dictionaries.rs", 4),
            ("spellcheck/ignored.rs", 5),
        ],
    ),
    (
        "the desktop's: a window, a community plugin, a dialog or an installer asks it",
        &[
            ("cli_install.rs", 8),
            ("commands/fs.rs", 31),
            ("commands/hotkeys.rs", 1),
            ("commands/images.rs", 2),
            ("commands/plugins.rs", 2),
            ("commands/search.rs", 3),
            ("commands/startup.rs", 1),
            ("commands/vault_edit.rs", 2),
            ("commands/workspace.rs", 11),
            ("dock_menu.rs", 1),
            ("dropped.rs", 17),
            ("lib.rs", 5),
            ("open_target.rs", 6),
            ("plugin_env.rs", 22),
            ("plugin_home_files.rs", 11),
            ("plugin_proc.rs", 4),
            ("plugin_store.rs", 2),
            ("plugins.rs", 24),
            ("state.rs", 5),
            ("terminals.rs", 1),
        ],
    ),
    (
        "a run's own folder, the folders the user granted, and the walk of what a run may see",
        &[
            ("features/python/rust/cli.rs", 3),
            ("pysandbox/chat_tmp.rs", 10),
            ("pysandbox/chat_tmp_files.rs", 1),
            ("pysandbox/engine.rs", 1),
            ("pysandbox/envs.rs", 9),
            ("pysandbox/grants.rs", 19),
            ("pysandbox/landlock_sandbox.rs", 1),
            ("pysandbox/layer.rs", 13),
            ("pysandbox/run.rs", 3),
            ("pysandbox/skill.rs", 10),
            ("pysandbox/stage.rs", 36),
            ("pysandbox/toolchain.rs", 7),
            ("pysandbox/tree_walk.rs", 4),
            ("pysandbox/writeback.rs", 23),
        ],
    ),
    (
        "the check itself: where a path really is, before `open_folder` opens it with no link followed, or what the folder it opened is",
        &[
            ("code_files.rs", 1),
            ("fs_entry.rs", 14),
            ("open_folder.rs", 12),
            ("skills_run.rs", 17),
            ("vault_ops.rs", 17),
        ],
    ),
    (
        "no path: the size or the time of a file that `open_folder` has opened, asked of the open file",
        &[
            ("control/commands.rs", 1),
            ("features/server/rust/followed_send.rs", 3),
        ],
    ),
    (
        "the repository and its files: what is there, how big and since when",
        &[
            ("features/git/rust/commands.rs", 1),
            // (the fourth: is the private repository there yet)
            ("features/git/rust/host.rs", 4),
            ("features/git/rust/runtime.rs", 4),
            ("git/guard.rs", 5),
            ("git/history.rs", 5),
            ("git/host.rs", 7),
            ("git/lfs.rs", 4),
            ("git/mod.rs", 10),
            ("git/repo.rs", 21),
            ("git/resolve.rs", 3),
            ("git/served.rs", 4),
            ("git/signing.rs", 2),
            ("git/sync.rs", 10),
        ],
    ),
    (
        "the vault: what is there, how big and since when, to list it, name it or refuse; its text is read elsewhere",
        &[
            ("agent/branch_notes.rs", 2),
            ("agent/changes.rs", 31),
            ("agent/chat_store.rs", 21),
            ("agent/config_sync.rs", 7),
            ("agent/files.rs", 2),
            ("agent/gate_source.rs", 3),
            ("agent/memory.rs", 11),
            ("agent/permission_rules.rs", 1),
            ("agent/ports.rs", 3),
            ("agent/project.rs", 19),
            ("agent/project_context.rs", 10),
            ("agent/session.rs", 2),
            ("agent/shell_gate.rs", 3),
            ("agent/skills.rs", 14),
            ("agent/stdio_transport.rs", 1),
            ("archive.rs", 1),
            ("attachments.rs", 2),
            ("cli/cmd_app.rs", 1),
            ("cli/cmd_bases.rs", 1),
            ("cli/cmd_files.rs", 3),
            ("cli/cmd_icons.rs", 1),
            ("cli/cmd_notes.rs", 4),
            ("cli/cmd_stamps.rs", 6),
            ("cli/mod.rs", 3),
            ("cli/shell_gate.rs", 2),
            ("device_tabs.rs", 11),
            ("features/agent/rust/commands/mod.rs", 1),
            ("features/agent/rust/commands/projects.rs", 3),
            ("features/agent/rust/commands/skills.rs", 1),
            ("features/charts/rust/cli.rs", 3),
            ("features/charts/rust/commands.rs", 1),
            ("features/excalidraw/rust/cli.rs", 2),
            ("features/graph/rust/config_file.rs", 1),
            ("features/icons/rust/commands.rs", 2),
            ("features/opencode/rust/commands.rs", 1),
            ("features/opencode/rust/config.rs", 8),
            ("features/skills/rust/claude_folder.rs", 2),
            ("features/skills/rust/cli.rs", 2),
            ("features/skills/rust/commands.rs", 1),
            ("features/skills/rust/run_allow.rs", 1),
            ("features/skills/rust/trust.rs", 1),
            ("icons.rs", 1),
            ("ignore.rs", 2),
            ("index/build.rs", 8),
            ("index/mod.rs", 2),
            ("index/search.rs", 1),
            ("ipc/chat.rs", 1),
            ("ipc/registry.rs", 2),
            ("ipc/render.rs", 3),
            ("ipc/render_testkit.rs", 1),
            ("managed_skills/claude_folder.rs", 11),
            ("managed_skills/migrate.rs", 6),
            ("managed_skills/mod.rs", 13),
            ("md_table.rs", 1),
            ("note_stamp.rs", 1),
            ("property_types.rs", 3),
            ("relocate/mod.rs", 14),
            ("relocate/retitle.rs", 1),
            ("skills_state.rs", 3),
            ("skills_store.rs", 27),
            ("spellcheck/personal.rs", 1),
            ("vault_events.rs", 1),
            ("vault_writes.rs", 6),
            ("watcher.rs", 4),
        ],
    ),
    (
        "whether a permission request names a folder: a yes, through a link too, only makes Writer ask; a no is confined by `vault_ops` and opens nothing",
        &[
            ("features/opencode/rust/modes.rs", 1),
        ],
    ),
];

const CONTENT_FNS: &str = "read|read_to_string|write|copy|rename|remove_file|remove_dir|remove_dir_all|create_dir|create_dir_all|set_permissions|hard_link|soft_link|symlink|symlink_file|symlink_dir";
const LOOK_FNS: &str = "metadata|symlink_metadata|read_dir|read_link|canonicalize|exists";

fn content_uses(code: &str) -> usize {
    uses(
        code,
        CONTENT_FNS,
        r"\bfs::\*|\bFile::(?:open|create|create_new|options)\b|\b(?:OpenOptions|DirBuilder)::new\b|\blibc::(?:open|open64|openat|openat2|creat|clonefile|truncate|chmod|fchmodat|chown|fchownat|lchown|lchownat|utimensat|rename|renameat|renameat2|unlink|unlinkat|mkdir|mkdirat|link|linkat|symlink|symlinkat|rmdir|mknod|mknodat)\b|\bplugins::write_atomic\w*",
    )
}

fn look_uses(code: &str) -> usize {
    uses(
        code,
        LOOK_FNS,
        r"\blibc::(?:stat|stat64|lstat|lstat64|fstatat|newfstatat|fstatat64|statx|statfs|access|faccessat|realpath|readlink|readlinkat|opendir)\(|\.(?:metadata|symlink_metadata|read_dir|read_link|canonicalize|exists|try_exists|is_file|is_dir|is_symlink)\(\)",
    )
}

/// The functions `fns` of an `fs` module (called, passed on or imported, one by one or in a group)
/// and what else matches `more`.
fn uses(code: &str, fns: &str, more: &str) -> usize {
    let one = Regex::new(&format!(r"\bfs::(?:{fns})\b|{more}")).unwrap();
    let group = Regex::new(r"\bfs::\{([^}]*)\}").unwrap();
    let imported = group
        .captures_iter(code)
        .flat_map(|g| g.get(1).unwrap().as_str().split(','))
        .filter_map(|item| item.split_whitespace().next())
        .filter(|name| fns.split('|').any(|f| f == *name))
        .count();
    one.find_iter(code).count() + imported
}

/// The live code of the crate and of the features' Rust, by file (`features/<id>/..` for the
/// latter): no test file, no test module at the end of a file, no comment line. The one source of
/// every test that reads the code.
pub(crate) fn live_code() -> BTreeMap<String, String> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out = BTreeMap::new();
    for (base, prefix) in [("src", ""), ("../features", "features/")] {
        let base = manifest.join(base);
        collect(&base, &base, prefix, &mut out);
    }
    out
}

fn collect(dir: &Path, base: &Path, prefix: &str, out: &mut BTreeMap<String, String>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !["web", "tests", "node_modules", "target"].contains(&name.as_str()) {
                collect(&path, base, prefix, out);
            }
            continue;
        }
        let of_tests = name.ends_with("tests.rs")
            || name.ends_with("_test.rs")
            || [
                "test_child.rs",
                "test_script.rs",
                "testkit.rs",
                "test_support.rs",
                "host_rig.rs",
            ]
            .contains(&name.as_str());
        if name.ends_with(".rs") && !of_tests {
            let rel = path.strip_prefix(base).unwrap().to_string_lossy();
            let code = live(&std::fs::read_to_string(&path).unwrap());
            out.insert(format!("{prefix}{}", rel.replace('\\', "/")), code);
        }
    }
}

/// What comes before the inline test module of a file (a column-0 `#[cfg(test)]` or
/// `#[cfg(all(test, ..))]` followed by `mod name {`), without its comment lines.
fn live(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let opens_tests = |i: usize| {
        (lines[i].starts_with("#[cfg(test)]") || lines[i].starts_with("#[cfg(all(test"))
            && lines[i + 1..]
                .iter()
                .find(|l| !l.starts_with("#["))
                .is_some_and(|l| {
                    let l = l.strip_prefix("pub(crate) ").unwrap_or(l);
                    l.starts_with("mod ") && l.ends_with('{')
                })
    };
    let end = (0..lines.len())
        .find(|&i| opens_tests(i))
        .unwrap_or(lines.len());
    lines[..end]
        .iter()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(|l| [l, "\n"])
        .collect()
}

fn differences(table: Table, count: impl Fn(&str) -> usize) -> Vec<String> {
    let mut listed: BTreeMap<&str, usize> = BTreeMap::new();
    for (why, files) in table {
        assert!(!why.is_empty());
        for (file, n) in *files {
            assert!(listed.insert(file, *n).is_none(), "{file} is listed twice");
        }
    }
    let mut out = Vec::new();
    let code = live_code();
    for (file, text) in &code {
        let (found, listed) = (count(text), listed.remove(file.as_str()).unwrap_or(0));
        if found != listed {
            out.push(format!("{file}: listed {listed}, found {found}"));
        }
    }
    out.extend(listed.keys().map(|file| format!("{file}: is gone")));
    out
}

#[test]
fn every_use_of_a_file_by_its_plain_path_is_listed_with_its_reason() {
    let wrong = differences(CONTENT, content_uses);
    assert!(
        wrong.is_empty(),
        "a file of the vault is reached through `open_folder` or `vault_ops`; list any other use \
         with why it is safe: {wrong:#?}"
    );
}

#[test]
fn every_look_at_a_plain_path_is_listed_with_its_reason() {
    let wrong = differences(LOOKS, look_uses);
    assert!(
        wrong.is_empty(),
        "what is learned of a plain path must not decide how it is opened later (`open_folder` \
         follows no link); list the look with why it is safe: {wrong:#?}"
    );
}

/// The scan sees each kind of use, however it is written, and nothing else.
#[test]
fn the_inventory_sees_every_kind_of_use() {
    for name in CONTENT_FNS.split('|') {
        assert_eq!(content_uses(&format!("let x = std::fs::{name}(p)?;")), 1);
        assert_eq!(content_uses(&format!("paths.map(fs::{name})")), 1, "{name}");
        assert_eq!(content_uses(&format!("use std::fs::{{self, {name}}};")), 1);
        assert_eq!(content_uses(&format!("use std::{{fs::{name}, io}};")), 1);
    }
    for name in LOOK_FNS.split('|') {
        assert_eq!(look_uses(&format!("std::fs::{name}(p)")), 1, "{name}");
        assert_eq!(look_uses(&format!("use std::fs::{{\n  {name},\n}};")), 1);
        assert_eq!(look_uses(&format!("path.{name}()")), 1, "{name}");
    }
    for one in [
        "use std::fs::*;",
        "File::open(p)",
        "std::fs::File::create(p)",
        "File::create_new(p)",
        "File::options().read(true).open(p)",
        "OpenOptions::new().append(true).open(p)",
        "DirBuilder::new().create(p)",
        "libc::open(p, 0)",
        "libc::open64(p, 0)",
        "libc::openat(d, p, 0)",
        "libc::openat2(d, p, 0, 0)",
        "libc::unlink(p)",
        "libc::unlinkat(d, p, 0)",
        "libc::rename(p, q)",
        "libc::renameat(d, p, e, q)",
        "libc::mkdirat(d, p, 0o777)",
        "libc::mknod(p, 0, 0)",
        "libc::utimensat(d, p, q, 0)",
        "crate::plugins::write_atomic(d, n, b)",
        "crate::plugins::write_atomic_private(d, n, b, 0o600)",
        "std::os::unix::fs::symlink(p, q)",
    ] {
        assert_eq!(content_uses(one), 1, "{one}");
    }
    for one in [
        "p.is_file()",
        "p.is_dir()",
        "p.is_symlink()",
        "p.try_exists()",
        "libc::fstatat(d, p, &mut st, 0)",
        "libc::lstat64(p, &mut st)",
        "libc::statfs(p, &mut buf)",
    ] {
        assert_eq!(look_uses(one), 1, "{one}");
    }
    let sanctioned = "use crate::open_folder::{self, Folder};\nopen_folder::read(p)?;\n\
         vault_ops::write_bytes(p, b)?;\nfolder.rename(a, &into, b)?;\ncommands::fs::read_file(p);";
    assert_eq!(content_uses(sanctioned) + look_uses(sanctioned), 0);
    let file =
        "use std::fs;\n// fs::read(p)\n    /// fs::write(p, b)\nfn f() { fs::copy(a, b); }\n\
         #[cfg(test)]\nmod tests;\n#[cfg(unix)]\n#[cfg(test)]\nmod tests {\n    fs::read(p);\n}\n";
    assert_eq!(content_uses(&live(file)), 1);
}
