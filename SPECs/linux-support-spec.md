# Linux support

Status: designed with the user 2026-11-20, refreshed 2026-11-23 (git, logs, release from CI); being built. ADR: [`docs/decisions/2026-11-20-support-linux-with-appimage-deb-and-rpm-writers-own-title-bar-and-ci.md`](../docs/decisions/2026-11-20-support-linux-with-appimage-deb-and-rpm-writers-own-title-bar-and-ci.md).

## Decisions (summary)

- x86_64 AppImage, .deb, .rpm, built on Ubuntu 26.04 in CI (local runs in a Rancher Desktop container of the same image). Flatpak and aarch64 later.
- Writer's own title bar: decorations off, window controls on the right, a ☰ menu button (and Alt) opening the one menu; setting `appearance.native-decorations` for tiling WMs. Opaque window, no transparency.
- Closing the last window quits.
- `writer` on PATH: packages install `/usr/bin/writer`; the AppImage links into `~/.local/bin`.
- AppImage self-updates; .deb/.rpm notify with a download link.
- Secrets: Secret Service, else none ("No keyring found"), never a file.
- CI: GitHub Actions `ubuntu-26.04`: check, tests, clippy, fmt, bundles, e2e smoke under xvfb with the `tauri-webdriver` plugin.

## Inventory (2026-11-20, read-only; "verify" = needs a real Linux session)

### Blockers

1. `src-tauri/src/writer_cli.rs:169-173`: Linux launcher spawns `writer-desktop`, the binary is `desktop` → set `mainBinaryName` and use it.
2. `tauri.conf.json:42-43`: `targets: "all"` + `createUpdaterArtifacts` → per-OS bundle list; signing key only in CI.
3. Linux build prerequisites undocumented (webkit2gtk-4.1, libsoup-3.0, gtk3 dev, a C compiler for bundled SQLite) → README section and the CI install step.
4. `e2e/package.json:7` builds `--bundles app` → `--no-bundle` on Linux.
5. `e2e/wdio.conf.js:13-18` hardcodes `Writer.app/Contents/MacOS/desktop` → per-OS path; Linux uses the `tauri-webdriver` plugin.
6. `scripts/distribute.sh`, root `distribute` script, `docs/releasing.md`: macOS arm64 only → Linux lane; `latest.json` `linux-x86_64`.
7. No CI (`.github/` absent).

### Behaviour differs

1. `tauri.conf.json:17-24`: macOS title bar keys, transparency, `hudWindow` → `tauri.linux.conf.json` overlay: decorations off, transparent off; secondary windows (`lib.rs:223-246`) use the same overlay.
2. `App.css:55-57, 312, 399, 461, 529`: translucency assumed → opaque tokens on Linux (verify X11 without compositor); a dialog's card mixes its tint with the base colour (`--surface-card-base`) instead of transparent, since without vibrancy or blur the page's text would read through it.
3. `lib.rs:57-70`: close-to-hide is macOS-only → Linux quits on last close (decided).
4. `lib.rs:315-360`: native menu bar built on Linux with macOS-only items → menu definition + renderers; ☰ button on Linux. Decided in the build: GTK implements only About, Cut, Copy, Paste and Select All as predefined items, so on Linux Undo and Redo are dropped from the menu (the editor has Ctrl+Z) and Quit, Minimize, Full Screen and Close are ordinary items (`app.quit`, `window.minimize`, `window.fullscreen`, `window.close`) handled in Rust through `app_menu::Action`. A popup menu's accelerators never fire, so Ctrl+, and Ctrl+Q are registry bindings on Linux and nothing is reserved there (`shared/reserved-chords.json`). The popup is placed explicitly: `app_menu_popup(x, y)` gets the ☰ button's bottom-left corner (window-relative logical px, from its `getBoundingClientRect`, also for the Alt key), because GTK's pointer-based placement has no pointer position on Wayland (KDE) and centres the popup (issue #1); submenus then follow their parent row. Every native context menu is placed the same way: its surface passes the right-click's client point (or the anchor's bottom-left corner, for a menu opened by a button) to `popup_at` (`menuPointFromEvent` / `menuPointBelow`), so file and folder rows, tabs, the editor body, the footer, Git history and the language picker open under the pointer on Wayland too. The "Install 'writer' Command Line Tool…" item (`cli.toggle`) is in both menus: its label toggles with `cli_status` (set when the menu is built, on each popup open and after each run) and its outcome is the same dialog as macOS.
5. `lib.rs:384-393, 425-474`, `commands/shell_install.rs`, `commands/mod.rs:13`, `lib.rs:804-818`: CLI install macOS-only → shared core, Linux installer into `~/.local/bin`.
6. `commands/fs.rs:1105-1115`: reveal opens the parent only → opener reveal (FileManager1), fallback to the folder.
7. `commands/fs.rs:1030-1045`: trash may fail on mounts without a trash dir → clear error (verify).
8. `commands/workspace.rs:60-140`: one terminal table for macOS and Linux (see Open in Terminal).
9. `cli/clipboard.rs:34-40`: `writer --copy` needs wl-copy or xclip → document; error names them.
10. `watcher.rs:188-199, 470-485`, `commands/workspace.rs:554`: inotify watch limit → clear message with the sysctl hint; verify rename/move detection.
11. `Cargo.toml:36` keyring 4.2 → Secret Service; none → "No keyring found" (decided).
12. Single-instance plugin on sessions without a D-Bus session bus (verify).
13. `src/lib/keybindings/core-bindings.ts:205, 216`: `Meta+[`/`Meta+]` → per-OS keys (see Default hotkeys per OS).
14. `src/lib/os-drop.ts:40-44`: HiDPI drop coordinates on Linux (verify X11, Wayland, fractional).
15. `features/obsidian-host/web/host/api/network.ts:188-193`: fall-through host list lacks `writer-plugin://localhost` (verify).
16. `src/hooks/use-zoom-gestures.ts:4-15`, `mermaid-canvas.ts:33`: pinch on WebKitGTK as ctrl+wheel (verify).
17. `App.css:30, 57`: `color-mix` and `CSS.registerProperty` → minimum WebKitGTK 2.40 (Safari 16.4; the build flattens CSS nesting, so it is not probed), startup message if older.
18. `scripts/distribute.sh:157-160`, `tauri.conf.json:69`: `latest.json` darwin only → `linux-x86_64`.
19. `apps/website/src/latest-release.ts:35, 57`, `docs/website-deploy.md:48-65`: DMG only → per-OS asset.

### Cosmetic

1. `tauri.conf.json` `bundle.icon`: add the 512px PNG (`icons/icon.png`).
2. `app-layout.tsx:139-141`, `compact-file-layout.tsx:326-330`: 92px traffic-light inset → per-platform chrome inset.
3. Font stacks (`App.css:41-48`, `prosemark-theme.css:8, 117-119`, mermaid, math, html-block): fall back fine; add `system-ui`/`monospace` where missing.
4. Literals: `skills-chip.tsx:153` "Show in Finder", `file-browser.tsx:48` "⌘P", `secrets-section.tsx:37` and `feature-secrets-store.ts:72` "Keychain" → label helpers.
5. Docs and website copy: README, `docs/releasing.md`, `AGENTS.md:67`, `docs/design.md:40`, `docs/keyboard-shortcuts.md:5`, `docs/telemetry.md:66, 114`, `docs/website-analytics.md:22`, website root metadata and compare pages, `open-a-folder.md:33`, `customize-the-look.md`, `sidebar.md:46`, website font stack and Apple glyph.

### Already cross-platform

Log and data dirs, argv open path, multi-call `writer` dispatch, login-shell PATH, `claude` discovery and process-group kill, the unix CLI socket, fontconfig fonts, opener for the log folder, `#![cfg(unix)]` tests, platform UA detection, `Mod` = Ctrl, per-OS hotkeys and context-menu labels, drag regions, PDF.js worker, spellcheck dictionaries, e2e fixture scripts, telemetry `os`, file associations (verify the .desktop MIME entry).

### Since 2026-11-20 (refresh 2026-11-23)

20. `features/git/rust/commands.rs:872-883`: "Install git" is macOS-only (`xcode-select`) → Linux line "Install git with your package manager".
21. `features/agent/web/components/skills-chip.tsx:153` "Show in Finder" → label helper (cosmetic 4).
22. Git saved tokens → Secret Service, "No keyring found" without one; `gh`/`fj` unaffected; fj login in `$XDG_DATA_HOME/forgejo-cli` (done in `git/forgejo.rs`).
23. Release: the CI release workflow (ADR 2026-11-23) builds the Linux bundles; `latest.json` `linux-x86_64` → AppImage.

## Open in Terminal (macOS and Linux)

"Open in Terminal" on a folder's right-click menu (`folder-context-menu.ts:47`, `sidebar-surface-context-menu.ts:99`) opens that folder in a terminal; setting `workspace.default-terminal` (free text today), launcher `commands/workspace.rs` `terminal_launch_specs`.

- One terminal table, shared by both OSes: Ghostty, kitty, WezTerm, Alacritty, iTerm2 and Warp (macOS), foot, GNOME Terminal (Console), Konsole, xfce4-terminal, Terminal.app (macOS), `x-terminal-emulator` (Debian alternative), each with how to open a folder on that OS (`open -a <App> <dir>` on macOS; the program with its working-directory flag on Linux, e.g. `ghostty --working-directory=<dir>`, `kitty --directory <dir>`, `wezterm start --cwd <dir>`, `alacritty --working-directory <dir>`, `gnome-terminal --working-directory=<dir>`, `konsole --workdir <dir>`, `foot -D <dir>`).
- The setting becomes a dropdown of the terminals found on this machine (plus "Other…" for a name or path, today's behaviour), default "System default": Terminal.app on macOS; `$TERMINAL`, then `x-terminal-emulator`, then the first installed entry of the table on Linux.
- Detection is cheap and local (app bundle in `/Applications` and `~/Applications` on macOS, the executable on the login-shell PATH on Linux), done when the settings page opens, never at startup.

## Default hotkeys per OS

The keybinding registry already takes per-OS keys (`registry.ts` `PlatformKeys`, `Mod` = Cmd on macOS, Ctrl elsewhere); every default follows the platform's convention:

- No core or feature binding names `Meta` or `Ctrl` literally where the platforms differ; it uses `Mod` or a per-OS `{ mac, linux, other }` list. A test over every registered binding enforces it, with a named allowlist for bindings that are the same chord on every OS on purpose (`Ctrl+Tab`).
- Back/forward: macOS `Cmd+[` / `Cmd+]` everywhere (mouse side buttons send them) and `Alt+←/→` outside the note; Linux `Alt+←/→` everywhere, the note included (the desktop and browser convention; the capture-phase binding takes the keys from CodeMirror's default keymap, where Linux binds `Alt+←/→` to syntax-tree cursor motion, so that motion is given up on Linux and word motion stays on Ctrl+Arrow), and the mouse back/forward buttons (`mouseup` buttons 3 and 4) through the same commands.
- Linux defaults avoid chords the desktops reserve: anything with Super, `Ctrl+Alt+T` (terminal), `Ctrl+Alt+Arrow` (workspaces), `Alt+F2`, `Alt+Tab`, `Ctrl+Alt+Delete`, `Alt+Space`. A test checks the Linux defaults against that list.
- User overrides stay per OS (`hotkeys.json` has a section per OS).
- `docs/keyboard-shortcuts.md` shows each OS's keys (the site page renders the current OS first); the shortcuts list in Settings shows the current OS's chords.

## Lane 3 status (2026-11-23)

Built: items 6-10, 13 (reveal, trash message, terminal table and dropdown, `--copy` error, watch-limit message, per-OS history keys, mouse side buttons, HiDPI table, pinch), the label helper (`lib/platform-labels.ts`: file manager, secret store, install git), the WebKitGTK check (`lib/webview-support.ts`: it asks the web view for `color-mix` and `CSS.registerProperty`, not for nesting, minimum 2.40, and logs the refusal) and the git install hint. Item 15 needed no code (`writer-plugin://localhost` is not http, so it already falls through; a test pins it with the Windows subdomain). Item 13 found every font stack already ending in `system-ui`, `sans-serif` or `monospace`. Linux-only code is `reveal_in_file_manager_impl`'s Linux arm in `commands/fs.rs` and the `tauri_plugin_opener::reveal_item_in_dir` call; everything else compiles and is tested on macOS.

## Lanes

1. **Build and CI** (first): config overlay, `mainBinaryName`, prerequisites doc, e2e per OS, `.github/workflows/ci.yml`.
2. **Window**: decorations, window controls, chrome inset, menu definition and ☰ renderer, close, opaque theme, `appearance.native-decorations`.
3. **Behaviour and labels**: inventory items 6-10, 13-17 and the cosmetic literals.
4. **CLI install, updates, release lane**: Linux installer, updater for AppImage, notify for deb/rpm, `distribute.sh`, website download.
5. **Docs and website copy.**

## Build, CLI install and updates (lanes 1 and 4, as built)

- **Config.** `tauri.conf.json` sets `mainBinaryName` `writer-desktop` (never `writer`: that name is the CLI in `main.rs`'s multi-call dispatch; `writer_cli.rs` has a test that its constant equals it). Per-OS overlays merge over it: `tauri.macos.conf.json` (bundles `app`, `dmg`) and `tauri.linux.conf.json` (decorations off, no transparency, the whole window entry since arrays replace; bundles `appimage`, `deb`, `rpm`; the deb and rpm link `/usr/bin/writer` to `writer-desktop` from post-install scripts in `src-tauri/linux/`, removed on package removal but not upgrade; the bundler follows symlinks and copies custom files by content, so neither a link nor a copy of the binary can be listed in `files`). The 512px `icons/icon.png` is in `bundle.icon`.
- **Package list.** `scripts/linux-build-deps.txt` is the one list the README, CI (`.github/actions/setup-writer`) and `scripts/linux-container.sh` install from.
- **e2e per OS.** The same harness as macOS: `tauri-plugin-webdriver` (the `e2e` feature) and the `tauri-webdriver` intermediary both support WebKitGTK, so Linux needs no `tauri-driver` and no second harness. `e2e/app-binary.mjs` is the one place that knows the binary path and build flags per OS (`--no-bundle` on Linux; `WRITER_E2E_DEBUG=1` for a debug build; `CARGO_TARGET_DIR` honoured).
- **CI and release.** `ci.yml` (checks on `ubuntu-26.04` and `macos-latest`; Linux bundles and the e2e smoke under `xvfb`), `release.yml` (ADR 2026-11-23), logic in `scripts/release.mjs` with tests in `apps/desktop/tests/release-script.test.ts`; the repository, branch, asset names and glibc floor are `apps/desktop/shared/release.json` (the website, `distribute.sh`, the workflow and a `updater.rs` test read it). Every Linux package is built on Ubuntu 26.04, so all need glibc 2.43 or newer and WebKitGTK 2.40 (a build step fails above the floor). The `.deb`/`.rpm` post-install script is tested in `tests/linux-package-scripts.test.ts`.
- **CLI install.** Tauri-free core `src/cli_install.rs`; `commands/shell_install.rs` holds the per-OS installers and the commands `cli_status`, `install_cli`, `uninstall_cli` (macOS and Linux). Linux links `~/.local/bin/writer` to `$APPIMAGE` (else the running binary), never elevates; when `/usr/bin/writer` already links to this binary the status says `package` and there is nothing to install. `main.rs` also treats an AppImage started with `ARGV0` exactly `writer` as the CLI (the AppImage runtime sets it for a link to the file); `writer_cli.rs` launches `$APPIMAGE`, else the running binary, with `WRITER_LAUNCH_APP=1` set (and `ARGV0` removed), which `main.rs` reads and clears: an AppImage saved as `writer` would otherwise be the CLI again and relaunch itself for ever. A relative link (the package's `writer-desktop`) is resolved against its own folder; a link whose destination is gone is `broken` (the macOS link from before `mainBinaryName` became `writer-desktop`), and Install repairs it. Settings > Command line shows the state and the "not on your PATH" line (login-shell PATH, not only the process's). The menu item (`cli.toggle` in `app_menu.rs`, handled by `run_cli_toggle` in `lib.rs`, shared with macOS) calls `install_cli_blocking` / `uninstall_cli_blocking` / `cli_status_blocking` off the main thread. The agent's Bash PATH gets `~/.local/bin` last on Linux (`agent/env.rs`, from `cli_install::user_target`).
- **Child environment.** The AppImage's `AppRun` prepends `$APPDIR` entries to `PATH`, `LD_LIBRARY_PATH`, `PYTHONPATH`, `XDG_DATA_DIRS`, `PERLLIB`, `QT_PLUGIN_PATH`, `GST_PLUGIN_SYSTEM_PATH*`, sets `PYTHONHOME`, `GTK_*`, `GIO_MODULE_DIR`, `GDK_PIXBUF_MODULE_FILE` to `$APPDIR` paths and `GTK_THEME` to `Adwaita:<variant>` (read from the v0.10.0 AppImage; nothing is saved), and every program Writer starts would inherit it (issue #4). `host_env.rs` (ADR `2026-11-30-give-every-child-the-hosts-environment-not-the-appimages`) cleans each child's copy only when `APPIMAGE` and an absolute `APPDIR` are set: entries under `$APPDIR` are dropped from every variable (`LD_PRELOAD` also splits on spaces), `APPDIR`, `ARGV0` and `GTK_THEME` go, `APPIMAGE` stays. `host_env::apply` serves git (`git/transport.rs`), plugin processes, the login-shell probe, terminals, the CLI's clipboard and the CLI's relaunch of the app (`writer_cli.rs`); `host_env::vars` feeds the agent's environment (`claude`, `opencode`, the MCP probe) and the plugin `os_info`; `plugin_env::app_path` is the one cleaned `PATH` read. `system_open` starts the `open` crate's openers itself inside an AppImage; the webview opens URLs and files only through the core commands `open_external_url` (http, https, mailto) and `open_file_in_default_app` (a path the window may reach, never launchable: `plugin_env::refuse_launchable`, extension list plus the exec bit except on `0777` modes of exFAT, NTFS and SMB mounts), never the opener plugin's JS (`tests/link-activation-inventory.test.ts`; the capability grants only `opener:allow-reveal-item-in-dir`). macOS and package installs are untouched. Tests fail on a spawn call site that skips it.
- **Updates.** `updater.rs`: an AppImage (`APPIMAGE` set) and macOS self-update; any other Linux run is a package install and the "Update Available" dialog offers **Download** (the release page) instead of installing, and **Later** is remembered for that version exactly as for an AppImage (`updater.rs`, one `settle` function). The install kind comes from Tauri's own bundle type, as the updater plugin reads it.

## Closing

Issue #10 (v0.10.0 AppImage, CachyOS, KDE Plasma): the window's X did nothing, the app had to be killed and the next start logged "previous run did not exit cleanly". That message is written when the exit stage never ran, so the process hung before `RunEvent::Exit`. The cause is not proven (no log yet; #10 stays open until one arrives): the best reading is a close step on the main thread that never returned.

Design: decided in auto mode, review. One close budget and the rules live in `src-tauri/src/close.rs`.

- **One close path off macOS** (`Os::close_action`: `Hide` for macOS's main window, `Close` for its other windows, `AskWeb` elsewhere; macOS is unchanged, decided in auto mode), KDE Plasma (Wayland and X11) included, with Writer's own controls (the default) and the desktop's frame (`appearance.native-decorations`): every trigger (the X, the frame, the menu's Close, Ctrl+W, and Quit, which closes every window) ends in `CloseRequested`. Rust prevents it and emits `window:close-requested` to that window's webview only (`EventTarget::webview_window`); the web half listens on its own window (`getCurrentWebviewWindow().listen`, never the global `listen`, whose target is `Any` and would close every window), runs the flush registry (`lib/features/before-window-close.ts`, below) under a 5 s bound, logs a failure or a timeout, then calls `destroy()`. A Rust deadline (8 s) destroys the window anyway when the web does not answer.
- **One flush registry** (`beforeWindowClose`, on the `OwnedRegistry` pattern of `before-save.ts`; `beforeunload` runs the same function). Core registers the session and every dirty open file (through `flushSave`: before-save work included, a save in flight awaited); features register on activation: Excalidraw's open drawing sessions (their pending debounce) and the agent's open-chats snapshot and chat notes. The log is flushed last, before the destroy.
- **The teardown leaves the main thread.** On `Destroyed` the ordered sequence (the plugin work, the feature close hooks, the index stop, the bridge and log forgetting, the `AppState` remove) goes to one thread per window label (`close::Teardowns`) under `Limit::until(destroyed_at + CLOSE_TOTAL)` and `Destroyed` returns at once. On `Exit` the app waits for the pending teardowns under ONE total deadline (`CLOSE_TOTAL`, 24 s), then runs the exit hooks and the core steps under that same deadline, and logs the windows still running at it. A feature's exit hook is skipped while its own window hook is still running. A hook given no time (the deadline passed) is skipped and never struck. True maximum of an exit: `CLOSE_TOTAL` plus the floor (250 ms) of each of the three core steps (children, CLI socket, feature scopes), about 25 s.
- **A vault switch is ordered and synchronous, nothing cut** (`open_workspace`, `close_workspace`, a standalone file): a late hook must never touch the next vault. They are `async` commands on the blocking pool, so the main thread is free while the old vault's hooks finish, and the new vault opens only after.
- **No hook is cut sooner than its feature's own deadline.** `FEATURE_BUDGET` and `FEATURE_GRACE` are git's `CLOSE_BUDGET` and grace (its save, then its sync); `HOOK_LIMIT` is derived from them, `CLOSE_TOTAL` from that, `scope::JOIN_WAIT` is `STEP_LIMIT`. git's commit finishes or fails closed by itself, so the exit never leaves `index.lock` or `refs/*.lock` behind. A hook that overruns its limit is logged (`close: <hook> took over Ns; skipped`) and struck in containment (three strikes fail the feature); there is no skip list, so one window's stuck hook never stops the next window's. `inside.json` is left to `clean_exit`; its marker is a process-wide stack, so with hooks running concurrently a native crash may name another thread's marker (accepted: close hooks are Rust).
- **Log.** Each step logs at info, no paths: `close: requested`, `asking the window to save and close`, `window destroyed`, `window plugin work`, `feature window hooks`, `window state released`; at exit `waiting for the window teardowns`, `child processes`, `cli socket`, `feature exit hooks`, `exit done`. The last line before a stall names the step; a `warn` names the one that was cut or still running.
- **Real-session check (KDE).** Close with the X (custom and native frame), with Ctrl+W on an empty tab, from the menu (Close, Quit): each exits within a few seconds, with an agent chat running, an OpenCode server up and an unsaved edit (the edit is on disk after the close); `close: exit done` ends the log.

## Tests

See the ADR's Implementation Plan. Real-session checklist: the ADR's Verification.
