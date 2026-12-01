---
status: accepted
date: 2026-11-30
decision-makers: Writer maintainers
---

# Give every child the host's environment, not the AppImage's

## Context and Problem Statement

Issue #4: inside an AppImage the runtime puts the bundle's own libraries and data in the environment (`LD_LIBRARY_PATH`, `PYTHONHOME`, `PYTHONPATH`, `PATH`, `XDG_DATA_DIRS`, `GIO_*`, `GTK_*`, `GST_PLUGIN_*`). Every program Writer starts inherited them: the host's `git` loaded the bundle's `libpcre2` ("no version information available") and a Python credential helper failed with `No module named 'encodings'`, so git authentication broke. The same leak reaches `gh`, `fj`, `claude`, `opencode`, the login shell, terminals and `xdg-open`. Writer itself needs those variables (WebKit's helper processes, GTK modules), so the process environment cannot just be cleaned at startup.

## Decision Drivers

- One place that knows the rule (DRY); a new spawn site must not need new knowledge.
- Never change anything on macOS, in a .deb or in a .rpm.
- Keep the user's own entries (a `PYTHONPATH` or `LD_LIBRARY_PATH` they set).

## Considered Options

- A. One module, `host_env`, cleans each child's environment; every spawn goes through it (chosen).
- B. Clean the whole process environment at startup.
- C. Per-feature fixes (git sets `LD_LIBRARY_PATH`, the agent another list).

## Decision Outcome

Chosen option: **A**. B breaks Writer's own helper processes. C is the copy-paste the bug came from.

`host_env` acts only when `APPIMAGE` and an absolute `APPDIR` are both set on Linux. The rule is generic, not a list of names, and was checked against the v0.10.0 AppImage's `AppRun` (AppImageKit's C launcher) and its `apprun-hooks/linuxdeploy-plugin-gtk.sh`: they prepend `$APPDIR` entries to `PATH`, `LD_LIBRARY_PATH`, `PYTHONPATH`, `XDG_DATA_DIRS`, `PERLLIB`, `QT_PLUGIN_PATH`, `GST_PLUGIN_SYSTEM_PATH*`, set `PYTHONHOME` and the `GTK_*`, `GIO_MODULE_DIR`, `GDK_PIXBUF_MODULE_FILE` family to `$APPDIR` paths, and set `GTK_THEME`. Nothing is saved. So: in any variable, a `:`-separated entry under `$APPDIR` is dropped (`LD_PRELOAD`: space or `:`), the variable too when nothing is left; `APPDIR`, `ARGV0` and `GTK_THEME` (no path in it) are dropped; `APPIMAGE` stays. `apply(&mut Command)` serves commands that inherit; `vars()` and `var()` serve code that builds a child's list (the agent, the login-shell `PATH`, the plugin `os_info`). The opener plugin starts `xdg-open` with the raw environment, so `system_open` starts the openers of the `open` crate (a direct dependency, already in the lock) itself inside an AppImage, and the webview opens URLs and files through Rust commands (`open_external_url`, `open_file_in_default_app`), never the plugin's JS. Tests list every `Command::new(` call site and fail on one that neither calls `host_env` nor is named with its reason, and on a read of `PATH` or the whole environment outside the module.

Limits: a variable the runtime replaced loses the user's value for good (the runtime saves none: `GTK_THEME`), and a value that mentions the mount inside other text is dropped whole. gix's own probe of the system `git` (it reads the process environment itself) is out of scope; it spawns no program with the AppImage's libraries today.

### Consequences

- Good, because one rule fixes git, the agent, plugins, terminals and the opener, and a new spawn site is caught by the test.
- Good, because the user's own entries survive.
- Bad, because the rule depends on the runtime writing `$APPDIR` paths; a future AppRun that does not needs the test and this ADR revisited.
