//! The environment of every program Writer starts (issue #4): the user's, not the AppImage's.
//!
//! What the v0.10.0 AppImage does to its environment (read from its `AppRun`, the AppImageKit
//! C launcher, and `apprun-hooks/linuxdeploy-plugin-gtk.sh`): it prepends `$APPDIR` entries to
//! `PATH`, `LD_LIBRARY_PATH`, `PYTHONPATH`, `XDG_DATA_DIRS`, `PERLLIB`, `QT_PLUGIN_PATH`,
//! `GSETTINGS_SCHEMA_DIR`, `GST_PLUGIN_SYSTEM_PATH[_1_0]`; sets `PYTHONHOME` and the hook's
//! `GTK_DATA_PREFIX`, `GTK_EXE_PREFIX`, `GTK_PATH`, `GTK_IM_MODULE_FILE`, `GI_TYPELIB_PATH`,
//! `GIO_MODULE_DIR`, `GDK_PIXBUF_MODULE_FILE` to `$APPDIR` paths; and sets `GTK_THEME` to
//! `Adwaita:<variant>`, which names no path. It saves no original value. A child inherits all of
//! it: the host's `git` loads the bundle's `libpcre2`, a Python credential helper loses its
//! `encodings`. Writer itself needs them (WebKit's helper processes, GTK modules), so the process
//! environment is left alone and every child is cleaned instead, here, once:
//!
//! - [`apply`] for a `Command` that inherits the environment,
//! - [`vars`] / [`var`] where Writer reads the environment to build a child's own list
//!   (the agent's, the login-shell `PATH`).
//!
//! The rule is generic, not a list of names: in any variable, a `:`-separated entry under
//! `$APPDIR` is dropped (`LD_PRELOAD`: space or `:`), and the variable too when nothing is left,
//! so a user's own entries stay. `APPDIR`, `ARGV0` and `GTK_THEME` ([`RUNTIME_ONLY`]: the runtime's
//! or the hook's own, no path in them) are dropped; `APPIMAGE` stays (the `writer` shim and the
//! updater read it). Limits: a variable the runtime replaced loses the user's value for good
//! (nothing is saved), and a value that merely names the mount inside other text is dropped
//! whole. Outside an AppImage on Linux (`APPIMAGE` and `APPDIR` both set), on macOS and in a .deb
//! or .rpm, nothing changes. The spawn guard in the tests pins that every spawn goes through here.
//! Spec: `SPECs/linux-support-spec.md`; ADR `2026-11-30-give-every-child-the-hosts-environment-not-the-appimages`.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;

type Vars = Vec<(OsString, OsString)>;

/// Set by the AppImage runtime or its GTK hook for the run, with no path in them to filter.
const RUNTIME_ONLY: &[&str] = &["APPDIR", "ARGV0", "GTK_THEME"];

fn lookup<'a>(vars: &'a Vars, name: &str) -> Option<&'a OsString> {
    vars.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

/// The mount a running AppImage lives in: `APPDIR` without trailing slashes, when `APPIMAGE` is
/// set too and it is absolute and not just `/`.
fn appdir(vars: &Vars) -> Option<Vec<u8>> {
    lookup(vars, "APPIMAGE").filter(|v| !v.is_empty())?;
    let dir = lookup(vars, "APPDIR")?;
    if !Path::new(dir).is_absolute() {
        return None;
    }
    let mut bytes = dir.as_encoded_bytes();
    while let Some(rest) = bytes.strip_suffix(b"/") {
        bytes = rest;
    }
    (!bytes.is_empty()).then(|| bytes.to_vec())
}

fn under(entry: &[u8], dir: &[u8]) -> bool {
    entry.starts_with(dir) && matches!(entry.get(dir.len()), None | Some(b'/'))
}

fn mentions(value: &[u8], dir: &[u8]) -> bool {
    value.windows(dir.len()).any(|w| w == dir)
}

/// `value` without its entries under `dir`; `None` when nothing is left. Entries are `:`
/// separated; `LD_PRELOAD`'s also by spaces, and what is left is joined with spaces.
fn strip_entries(name: &OsStr, value: &OsStr, dir: &[u8]) -> Option<OsString> {
    let bytes = value.as_encoded_bytes();
    let spaced = name == "LD_PRELOAD";
    let sep = |b: &u8| *b == b':' || (spaced && *b == b' ');
    let join = if spaced { b' ' } else { b':' };
    let kept: Vec<&[u8]> = bytes.split(sep).filter(|e| !under(e, dir)).collect();
    let joined = kept.join(&join);
    (!joined.is_empty()).then(
        || // SAFETY: `joined` is pieces of `as_encoded_bytes` split at ASCII `:` or space and joined with
        // the same ASCII, which the OsStr docs allow.
        unsafe { OsString::from_encoded_bytes_unchecked(joined) },
    )
}

/// `vars` as a child should see them. Pure: unchanged unless this is an AppImage run.
pub fn sanitize(vars: Vars) -> Vars {
    let Some(dir) = appdir(&vars) else {
        return vars;
    };
    vars.into_iter()
        .filter_map(|(k, v)| {
            if RUNTIME_ONLY.iter().any(|n| k == *n) {
                return None;
            }
            if !mentions(v.as_encoded_bytes(), &dir) {
                return Some((k, v));
            }
            let v = strip_entries(&k, &v, &dir)?;
            Some((k, v))
        })
        .collect()
}

fn raw() -> Vars {
    std::env::vars_os().collect()
}

/// The running process's environment, as a child should see it.
pub fn vars() -> Vars {
    if cfg!(target_os = "linux") {
        sanitize(raw())
    } else {
        raw()
    }
}

/// [`vars`] as UTF-8 pairs, for code that builds a child's environment from strings (the agent's,
/// the plugin host's `os_info`); a name or value that is not UTF-8 is left out.
pub fn vars_utf8() -> Vec<(String, String)> {
    vars()
        .into_iter()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// One variable of [`vars`].
pub fn var(name: &str) -> Option<OsString> {
    lookup(&vars(), name).cloned()
}

/// Make `cmd` start with `after` where `before` differs: removed variables are removed, changed
/// or new ones set. Pure over its inputs (the test seam of [`apply`]).
pub(crate) fn apply_from(cmd: &mut Command, before: &Vars, after: &Vars) {
    for (k, _) in before {
        if !after.iter().any(|(a, _)| a == k) {
            cmd.env_remove(k);
        }
    }
    for (k, v) in after {
        if before.iter().find(|(b, _)| b == k).map(|(_, v)| v) != Some(v) {
            cmd.env(k, v);
        }
    }
}

/// Make `cmd` start with [`vars`] instead of the raw environment, for a command that inherits it.
/// Entries the caller sets afterwards (`cmd.env`) still win; after an `env_clear` the caller
/// builds the list itself, from [`vars`].
pub fn apply(cmd: &mut Command) {
    apply_from(cmd, &raw(), &vars());
}

/// Whether children are being cleaned in this run (an AppImage on Linux).
pub fn active() -> bool {
    cfg!(target_os = "linux") && appdir(&raw()).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vars {
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect()
    }

    fn get(vars: &Vars, name: &str) -> Option<String> {
        lookup(vars, name).map(|v| v.to_string_lossy().into_owned())
    }

    const APP: &[(&str, &str)] = &[
        ("APPIMAGE", "/home/u/Writer.AppImage"),
        ("APPDIR", "/tmp/.mount_x"),
        ("ARGV0", "writer"),
    ];

    fn appimage(extra: &[(&str, &str)]) -> Vars {
        env(&[APP, extra].concat())
    }

    #[test]
    fn keeps_only_the_users_library_path() {
        let out = sanitize(appimage(&[(
            "LD_LIBRARY_PATH",
            "/tmp/.mount_x/usr/lib:/usr/local/lib:/tmp/.mount_x/usr/lib64",
        )]));
        assert_eq!(get(&out, "LD_LIBRARY_PATH").unwrap(), "/usr/local/lib");
    }

    #[test]
    fn a_variable_with_nothing_left_is_dropped() {
        let out = sanitize(appimage(&[
            ("LD_LIBRARY_PATH", "/tmp/.mount_x/usr/lib"),
            ("PYTHONHOME", "/tmp/.mount_x/usr"),
            ("PYTHONPATH", "/tmp/.mount_x/usr/lib/python3"),
            ("GIO_MODULE_DIR", "/tmp/.mount_x/usr/lib/gio"),
            (
                "GDK_PIXBUF_MODULE_FILE",
                "/tmp/.mount_x/usr/lib/loaders.cache",
            ),
            (
                "GST_PLUGIN_SYSTEM_PATH",
                "/tmp/.mount_x/usr/lib/gstreamer-1.0",
            ),
        ]));
        for n in [
            "LD_LIBRARY_PATH",
            "PYTHONHOME",
            "PYTHONPATH",
            "GIO_MODULE_DIR",
            "GDK_PIXBUF_MODULE_FILE",
            "GST_PLUGIN_SYSTEM_PATH",
        ] {
            assert_eq!(get(&out, n), None, "{n}");
        }
    }

    #[test]
    fn what_the_v0_10_0_apprun_exports_is_cleaned() {
        // the shapes read from the release's AppRun and GTK hook: `$APPDIR//usr/...` included
        let out = sanitize(appimage(&[
            ("PYTHONHOME", "/tmp/.mount_x/usr/"),
            ("PYTHONPATH", "/tmp/.mount_x/usr/share/pyshared/:"),
            ("GTK_PATH", "/tmp/.mount_x//usr/lib/gtk-3.0"),
            ("GIO_MODULE_DIR", "/tmp/.mount_x//usr/lib/gio/modules"),
            ("GTK_THEME", "Adwaita:light"),
            ("XDG_DATA_DIRS", "/tmp/.mount_x/usr/share:/usr/share:"),
            ("PERLLIB", "/tmp/.mount_x/usr/share/perl5/:"),
        ]));
        for n in ["GTK_PATH", "GIO_MODULE_DIR", "GTK_THEME"] {
            assert_eq!(get(&out, n), None, "{n}");
        }
        // the runtime's own `:` joiner leaves an empty entry; it is the user's (empty) value
        assert_eq!(get(&out, "XDG_DATA_DIRS").unwrap(), "/usr/share:");
        assert_eq!(get(&out, "PYTHONHOME"), None);
    }

    #[test]
    fn a_trailing_slash_on_appdir_changes_nothing() {
        for dir in ["/tmp/.mount_x/", "/tmp/.mount_x//"] {
            let out = sanitize(env(&[
                ("APPIMAGE", "/a.AppImage"),
                ("APPDIR", dir),
                ("LD_LIBRARY_PATH", "/tmp/.mount_x/usr/lib:/usr/local/lib"),
            ]));
            assert_eq!(
                get(&out, "LD_LIBRARY_PATH").unwrap(),
                "/usr/local/lib",
                "{dir}"
            );
        }
    }

    #[test]
    fn an_empty_or_root_appdir_is_not_an_appimage() {
        for dir in ["", "/", "relative"] {
            let plain = env(&[
                ("APPIMAGE", "/a.AppImage"),
                ("APPDIR", dir),
                ("PATH", "/usr/bin"),
            ]);
            assert_eq!(sanitize(plain.clone()), plain, "{dir:?}");
        }
    }

    #[test]
    fn ld_preload_is_split_on_spaces_too() {
        let out = sanitize(appimage(&[(
            "LD_PRELOAD",
            "/tmp/.mount_x/usr/lib/a.so /usr/lib/b.so:/tmp/.mount_x/usr/lib/c.so",
        )]));
        assert_eq!(get(&out, "LD_PRELOAD").unwrap(), "/usr/lib/b.so");
    }

    #[test]
    fn apply_removes_changed_and_leaves_the_rest() {
        let before = appimage(&[
            ("LD_LIBRARY_PATH", "/tmp/.mount_x/usr/lib:/usr/local/lib"),
            ("PYTHONHOME", "/tmp/.mount_x/usr"),
            ("HOME", "/home/u"),
        ]);
        let after = sanitize(before.clone());
        let mut cmd = Command::new("true");
        apply_from(&mut cmd, &before, &after);
        let envs: std::collections::HashMap<_, _> = cmd.get_envs().collect();
        // changed: set to the cleaned value
        assert_eq!(
            envs.get(OsStr::new("LD_LIBRARY_PATH")),
            Some(&Some(OsStr::new("/usr/local/lib")))
        );
        // removed: marked for removal (`None`)
        for gone in ["PYTHONHOME", "APPDIR", "ARGV0"] {
            assert_eq!(envs.get(OsStr::new(gone)), Some(&None), "{gone}");
        }
        // untouched: not mentioned at all
        assert!(!envs.contains_key(OsStr::new("HOME")));
        assert!(!envs.contains_key(OsStr::new("APPIMAGE")));
    }

    #[test]
    fn apply_outside_an_appimage_sets_nothing() {
        let env = env(&[("PATH", "/usr/bin")]);
        let mut cmd = Command::new("true");
        apply_from(&mut cmd, &env, &sanitize(env.clone()));
        assert_eq!(cmd.get_envs().count(), 0);
    }

    #[test]
    fn path_and_data_dirs_lose_only_the_bundles_entries() {
        let out = sanitize(appimage(&[
            ("PATH", "/tmp/.mount_x/usr/bin:/usr/bin:/bin"),
            ("XDG_DATA_DIRS", "/tmp/.mount_x/usr/share:/usr/share"),
            ("MOUNT_LOOKALIKE", "/tmp/.mount_xyz/lib"),
        ]));
        assert_eq!(get(&out, "PATH").unwrap(), "/usr/bin:/bin");
        assert_eq!(get(&out, "XDG_DATA_DIRS").unwrap(), "/usr/share");
        // a sibling folder that merely starts with the mount's name is not under it
        assert_eq!(get(&out, "MOUNT_LOOKALIKE").unwrap(), "/tmp/.mount_xyz/lib");
    }

    #[test]
    fn runtime_variables_go_but_the_image_path_stays() {
        let out = sanitize(appimage(&[("HOME", "/home/u")]));
        assert_eq!(get(&out, "APPDIR"), None);
        assert_eq!(get(&out, "ARGV0"), None);
        assert_eq!(get(&out, "APPIMAGE").unwrap(), "/home/u/Writer.AppImage");
        assert_eq!(get(&out, "HOME").unwrap(), "/home/u");
    }

    #[test]
    fn outside_an_appimage_nothing_changes() {
        // a package install or a shell that has an APPDIR of its own, but no APPIMAGE
        let plain = env(&[
            ("LD_LIBRARY_PATH", "/tmp/.mount_x/usr/lib:/usr/local/lib"),
            ("PYTHONHOME", "/tmp/.mount_x/usr"),
            ("APPDIR", "/tmp/.mount_x"),
        ]);
        assert_eq!(sanitize(plain.clone()), plain);
        let bare = env(&[("LD_LIBRARY_PATH", "/usr/local/lib"), ("PATH", "/usr/bin")]);
        assert_eq!(sanitize(bare.clone()), bare);
    }

    // ---- every spawn goes through here ----

    /// A program started without `host_env::apply` at the call site, with why that is right.
    /// `cfg` (when set) must precede the call: a macOS or Windows-only opener is not an AppImage.
    struct Exempt {
        file: &'static str,
        /// What the call spells, to tell two calls in one file apart.
        call: &'static str,
        cfg: Option<&'static str>,
        why: &'static str,
    }

    /// What makes the command of a child: the last two put a server's confinement in front of it.
    const MAKES_A_COMMAND: &[&str] = &[
        "Command::new(",
        "SpawnIdentity::command(",
        "spawner.command(",
    ];

    /// Where the programs of an agent are started: never by a plain `Command::new`, which would
    /// leave a server's confinement out (`agent_confinement`).
    const STARTS_AGENTS: &[&str] = &[
        "agent/",
        "plugin_proc.rs",
        "serve/",
        "features/agent/",
        "features/gateway/",
        "features/opencode/",
    ];

    const ELSEWHERE: &[Exempt] = &[
        Exempt {
            file: "agent_confinement.rs",
            call: "Command::new(program)",
            cfg: None,
            why: "makes the command; the callers of `SpawnIdentity::command` clean it",
        },
        Exempt {
            file: "agent_confinement.rs",
            call: "Command::new(tool)",
            cfg: None,
            why: "makes the command; the callers of `SpawnIdentity::command` clean it",
        },
        Exempt {
            file: "spawn_identity.rs",
            call: "Command::new(program)",
            cfg: None,
            why: "makes the command; the callers of `SpawnIdentity::command` clean it",
        },
        Exempt {
            file: "features/scope.rs",
            call: "SpawnIdentity::command(",
            cfg: None,
            why: "`Spawner::command`, whose callers clean it",
        },
        Exempt {
            file: "pysandbox/run.rs",
            call: "Command::new(&wrapped.program)",
            cfg: None,
            why: "env_clear + the run's few names, taken from `agent::env::child_env` over `host_env::vars_utf8`",
        },
        Exempt {
            file: "agent/binary.rs",
            call: "spawner.command(program)",
            cfg: None,
            why: "`helper_command`: env_clear + its callers' env, from `agent::env` over `host_env::vars`",
        },
        Exempt {
            file: "agent/config_sync.rs",
            call: "spawner.command(&t.program)",
            cfg: None,
            why: "env_clear + the probe target's env, from `agent::env::current`",
        },
        Exempt {
            file: "features/opencode/rust/server.rs",
            call: "spawner.command(&spec.program)",
            cfg: None,
            why: "env_clear + the launch spec's env, from `agent::env::current`",
        },
        Exempt {
            file: "writer_cli.rs",
            call: "Command::new(program)",
            cfg: None,
            why: "`app_command` passes `host_env::apply` as the cleaning (a test seam)",
        },
        Exempt {
            file: "commands/fs.rs",
            call: "Command::new(\"open\")",
            cfg: Some("target_os = \"macos\""),
            why: "macOS `open -R`",
        },
        Exempt {
            file: "commands/fs.rs",
            call: "Command::new(\"explorer\")",
            cfg: Some("target_os = \"windows\""),
            why: "Windows explorer",
        },
        Exempt {
            file: "commands/shell_install.rs",
            call: "Command::new(\"osascript\")",
            cfg: Some("macos"),
            why: "macOS osascript",
        },
        Exempt {
            file: "writer_cli.rs",
            call: "Command::new(\"open\")",
            cfg: Some("macos"),
            why: "macOS `open`",
        },
    ];

    fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                sources(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    /// `text` without its inline test modules: each `#[cfg(...test...)]` whose next line opens a
    /// module body (`mod x {`) is cut with its brace span (braces counted, so code below it stays);
    /// `#[cfg(test)] mod x;` (a file) cuts nothing.
    fn strip_tests(text: &str) -> String {
        let lines: Vec<&str> = text.lines().collect();
        let mut out: Vec<&str> = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            let opens_module = i + 1 < lines.len() && {
                let next = lines[i + 1].trim_start_matches("pub ");
                lines[i].starts_with("#[cfg(")
                    && lines[i].contains("test")
                    && next.starts_with("mod ")
                    && next.trim_end().ends_with('{')
            };
            if !opens_module {
                out.push(lines[i]);
                i += 1;
                continue;
            }
            let mut depth = 0i32;
            out.push(""); // blank lines keep the line numbers of what follows
            i += 1;
            while i < lines.len() {
                out.push("");
                depth +=
                    lines[i].matches('{').count() as i32 - lines[i].matches('}').count() as i32;
                i += 1;
                if depth <= 0 {
                    break;
                }
            }
        }
        out.join("\n")
    }

    fn code(path: &Path) -> String {
        strip_tests(&std::fs::read_to_string(path).unwrap())
    }

    /// Every production source file as (short path, text without its inline tests), read once for
    /// the whole test binary: the three scans below share it.
    fn production_files() -> &'static [(String, String)] {
        static FILES: std::sync::LazyLock<Vec<(String, String)>> =
            std::sync::LazyLock::new(read_production_files);
        &FILES
    }

    /// The names of the files `text` declares as test code: `#[cfg(test)]` (or `all(test, ...)`)
    /// on its own line, then `mod name;` (`git/test_child.rs`).
    fn test_only_modules(text: &str) -> impl Iterator<Item = &str> {
        text.lines()
            .zip(text.lines().skip(1))
            .filter(|(cfg, _)| *cfg == "#[cfg(test)]" || cfg.starts_with("#[cfg(all(test, "))
            .filter_map(|(_, decl)| {
                let decl = decl.strip_suffix(';')?;
                ["mod ", "pub mod ", "pub(crate) mod "]
                    .iter()
                    .find_map(|m| decl.strip_prefix(m))
            })
    }

    fn read_production_files() -> Vec<(String, String)> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        sources(&root.join("src"), &mut files);
        sources(&root.join("../features"), &mut files);
        let texts: Vec<String> = files
            .iter()
            .map(|f| std::fs::read_to_string(f).unwrap())
            .collect();
        // one pass over the tree: asking it once per file took over a minute in a debug build
        let test_only: std::collections::HashSet<&str> =
            texts.iter().flat_map(|t| test_only_modules(t)).collect();
        files
            .iter()
            .zip(&texts)
            .filter(|(f, _)| {
                let name = f.file_name().unwrap().to_string_lossy();
                let stem = f.file_stem().unwrap().to_string_lossy();
                name != "tests.rs"
                    && !name.ends_with("_tests.rs")
                    && !test_only.contains(&*stem)
                    && !f.components().any(|c| c.as_os_str() == "tests")
            })
            .map(|(f, text)| {
                let rel = f.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                let rel = rel
                    .strip_prefix("src/")
                    .or_else(|| rel.strip_prefix("../"))
                    .unwrap_or(&rel)
                    .to_string();
                (rel, strip_tests(text))
            })
            .collect()
    }

    /// The `Command::new(` call sites of `text` (file `rel`) that neither call
    /// `host_env::apply(` within 10 lines nor are exempt; `used` collects the exemptions met.
    fn unclean_spawns(rel: &str, text: &str, used: &mut Vec<&'static str>) -> Vec<String> {
        let lines: Vec<&str> = text.lines().collect();
        let mut bad = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if !MAKES_A_COMMAND.iter().any(|c| line.contains(c)) {
                continue;
            }
            if lines[i..lines.len().min(i + 10)]
                .join("\n")
                .contains("host_env::apply(")
            {
                continue;
            }
            let before = lines[i.saturating_sub(12)..i].join("\n");
            let exempt = ELSEWHERE.iter().find(|e| {
                rel.ends_with(e.file)
                    && line.contains(e.call)
                    && e.cfg.is_none_or(|c| before.contains(c))
                    && !e.why.is_empty()
            });
            match exempt {
                Some(e) => used.push(e.call),
                None => bad.push(format!("{rel}:{}", i + 1)),
            }
        }
        bad
    }

    #[test]
    fn every_spawn_call_site_is_cleaned_by_host_env() {
        let mut offenders = Vec::new();
        let mut used = Vec::new();
        for (rel, text) in production_files() {
            offenders.extend(unclean_spawns(rel, text, &mut used));
        }
        assert!(
            offenders.is_empty(),
            "Command::new without host_env::apply(: {offenders:?}"
        );
        let unused: Vec<_> = ELSEWHERE
            .iter()
            .map(|e| e.call)
            .filter(|c| !used.contains(c))
            .collect();
        assert!(
            unused.is_empty(),
            "no longer spawns, drop from ELSEWHERE: {unused:?}"
        );
    }

    #[test]
    fn an_agents_program_is_started_through_the_servers_confinement() {
        let plain: Vec<_> = production_files()
            .iter()
            .filter(|(rel, _)| STARTS_AGENTS.iter().any(|s| rel.starts_with(s)))
            .filter(|(_, text)| text.contains("Command::new("))
            .map(|(rel, _)| rel)
            .collect();
        assert!(
            plain.is_empty(),
            "use `Spawner::command` or `SpawnIdentity::command`: {plain:?}"
        );
    }

    #[test]
    fn a_test_module_file_does_not_hide_a_spawn_after_it() {
        let hidden = "#[cfg(test)]\nmod x;\nfn run() { let c = Command::new(\"git\"); }\n";
        let found = unclean_spawns("x.rs", &strip_tests(hidden), &mut Vec::new());
        assert_eq!(found, ["x.rs:3"]);
        // code below an inline test module is still scanned, the module itself is not
        let below = "#[cfg(test)]\nmod tests {\n fn t() { Command::new(\"sh\"); }\n}\nfn run() { let c = Command::new(\"git\"); }\n";
        assert_eq!(
            unclean_spawns("z.rs", &strip_tests(below), &mut Vec::new()),
            ["z.rs:5"]
        );
        // an inline test module is cut, and a call that cleans itself passes
        let inline = "fn a() { let mut c = Command::new(\"git\"); host_env::apply(&mut c); }\n#[cfg(all(test, unix))]\nmod tests {\n fn t() { Command::new(\"sh\"); }\n}\n";
        assert!(unclean_spawns("y.rs", &strip_tests(inline), &mut Vec::new()).is_empty());
    }

    #[test]
    fn the_environment_is_only_read_through_host_env() {
        let mut offenders = Vec::new();
        for (rel, text) in production_files() {
            if rel == "host_env.rs" {
                continue;
            }
            for needle in [
                "env::var(\"PATH\")",
                "env::var_os(\"PATH\")",
                "env::vars_os()",
                "env::vars()",
            ] {
                // `host_env::vars()` is the sanctioned reader and contains `env::vars()`
                if text
                    .match_indices(needle)
                    .any(|(i, _)| !text[..i].ends_with("host_"))
                {
                    offenders.push(format!("{rel}: {needle}"));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "read the environment through host_env (var, vars): {offenders:?}"
        );
    }

    #[test]
    fn the_children_environments_come_from_the_cleaned_one() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        assert!(code(&root.join("agent/env.rs")).contains("crate::host_env::vars_utf8()"));
        assert!(code(&root.join("plugin_env.rs")).contains("crate::host_env::vars_utf8()"));
        for f in [
            "git/transport.rs",
            "commands/workspace.rs",
            "plugin_proc.rs",
            "plugin_env.rs",
            "writer_cli.rs",
            "system_open.rs",
        ] {
            assert!(code(&root.join(f)).contains("host_env::apply"), "{f}");
        }
        // the opener plugin starts xdg-open with the raw environment: nobody calls it directly
        for (rel, text) in production_files() {
            if rel == "system_open.rs" || rel == "host_env.rs" {
                continue;
            }
            assert!(
                !text.contains(".open_path(")
                    && !text.contains(".open_url(")
                    && !text.contains("tauri_plugin_opener::open_"),
                "{rel} opens through the opener plugin, use system_open"
            );
        }
    }
}
