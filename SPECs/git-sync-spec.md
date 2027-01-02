# Git sync

Status: **phases 1 to 5 implemented** (2026-11-20; phase 1 is described here, the others in their own paragraphs below): local version history only, no remote and no network: setup by default when a vault opens (below; "Local history only" and "Use existing repository" stay as the choices of Settings > Git), the History tab with diffs and Restore (`git:diff`, `git:show`, `git:restore`; the shared text diff `src-tauri/src/text_diff/`), the managed ignore block, the cadence, `type(scope): subject` commit messages with trailers, agent-turn commits through the agent's points, the status item, the panel, Settings > Git (short layout, no remote controls), `writer git:status`, `git:log`, `git:commit` and the `writer-git` skill. LFS (phase 5) is built, see LFS. **2026-11-24 (planned, not built): gix does everything but push and LFS, signing is run by Writer, and a repository can be cloned from the welcome screen:** [ADR use gix for every git call except push and LFS](../docs/decisions/2026-11-24-use-gix-for-everything-but-push-and-lfs.md), [ADR start a workspace from a git repository](../docs/decisions/2026-11-24-start-a-workspace-from-a-git-repository.md). Decision: [ADR 2026-11-18 sync vaults with a built-in Git feature](../docs/decisions/2026-11-18-sync-vaults-with-a-built-in-git-feature-rust-merge-and-system-git-transport.md) (accepted, phase 1 in code).

Phase 3 (sync with a remote) **implemented** (2026-11-20), in code and tested, not seen in a real window or against a real remote. Built as specified in Sync, Merge, Credentials, Cadence and Status and panel, with these deviations:

- **Replay** (`git/sync.rs`): each unpushed commit is re-made on a virtual tree built from the remote head, per file (base: the commit's parent, mine: the commit, theirs: the accumulating tree); message, author and committer are kept, a commit that becomes empty is dropped. A file that overlaps or is held back is skipped for the rest of the replay: its version stays on disk and `.writer/git/conflicts.json` blocks commits of it. Atomic through `.writer/git/sync-state.json` `{old_head, new_head, skip}`: record, move HEAD (compare-and-set), then the working tree and index; recovery resumes at new head or discards at old head.
- **Renames** are followed in the replay since phase 4 (see there).
- **Token hold-back** happens when the commit is made and in the replay, not as a push-time filter: a held plugin's `data.json` never enters a commit that could be pushed ("Sync anyway" and "Never sync this plugin" record the decision).
- **Overlap with unsaved typing** in an open note: the user's text stays (autosave writes it locally), the note shows the "Changed on another device" bar and the merge view (phase 4) settles it.
- **No device-flow sign-in**: "Sign in with GitHub" and "Sign in with Forgejo" are one action through a forge CLI (`gh`, `fj`; "Sign in" below); without the CLI, "Install GitHub CLI" / "Install Forgejo CLI" opens its page. No OAuth client id is invented.
- **Credential source** (`token`, `gh` or `fj`) is device-local state, not a setting; the helper is Writer's own binary (`writer git-credential`), registered as the only helper for Writer's calls; it relays to the process that started git, which answers only `get` over https, for the token's host (see Credentials).
- The one bounded runner is `src-tauri/src/process_run.rs` (a scope `Spawner`, timeout, stdin text, output cap, killed on stop): git's `Exec` and the agent's `claude` probes and title call run through it; child `PATH` comes from `plugin_env::search_dirs`, `git` and `gh` are found with `plugin_env::which`.

Phase 4 (conflicts and the merge view) **implemented** (2026-11-20), in code and tested, not seen in a real window. Built as specified in Merge, Merge view and Status and panel, with these notes:

- **Settling** (`git/resolve.rs`, Tauri-free, shared with the CLI): `open` lays out the file as settled text and overlaps over the recorded base, the other side's HEAD version and the user's buffer; `save` composes the result (front matter with the chosen side per conflicting property, then the Result column's text), writes it through the app's one atomic write after telling the editors (`git:applying`), forgets the conflict and commits it as `user(merge)` on top of HEAD, which completes what the replay left out; the next sync pushes it. `take` settles a whole side (`writer git:resolve path=… take=mine|theirs|both`; a binary's `both` keeps the conflict copy). Cancel is the absence of any call: the file stays conflicted and sync stays paused for it, the note on disk keeps mine, never markers. The feature is busy (`busy_guard`) and holds the repository's write lock while a resolution writes.
- **The record** (`.writer/git/conflicts.json`) now also holds the base blob id and, after a rename, `theirs_path` (where the other side's version is; `path` is always where mine is on disk). A file already in conflict is never overwritten by a later sync's worktree update.
- **Renames in the replay** (`git/renames.rs`, `git/sync.rs`): a commit's deleted and added files pair as a rename by Writer's `Writer-Move-From/To` trailers, then by the same blob, then by at least half shared lines of one extension; the other side's renames since the merge base are found the same way. A rename here with an edit there lands as the edited file at the new name; an edit here with a rename there follows the rename (the edit lands at the new name, no duplicate); renamed on both sides to one name merges the edits; to different names, or edited on both sides with a rename on one, is a conflict whose record names both paths and the merge view offers the name to keep. Only the replay follows renames: a pull that only updates the worktree (an open note edited while the other device renamed it) still keeps the edit and brings the renamed file beside it.
- **The merge view** (`features/git/web/components/merge-page.tsx`, page kind `git-merge`, core): Mine, Result and Theirs. Result is a CodeMirror editor on the app's own stack (`@codemirror/state`, `view`, `commands`; `@codemirror/merge` is not a dependency and none was added): a state field tracks every overlap through edits, a block of Take mine, Take theirs and Take both sits above it, the overlap starts as mine's lines and counts as decided once a button is used or the user types in it; Save waits until every overlap and property is decided. Mine and Theirs are read-only editors marking the same overlaps; the page is one scroller (the columns grow with their text, so overlaps are not row-aligned across columns). Front matter conflicts are rows with both values and a choice; a rename conflict adds a choice of name.
- **Ways in**: the panel's Conflicts rows (link activation: every gesture opens it in a tab right after the active one, shown, and Navigate back returns), "Resolve conflicts" in the palette (the open note's, else the first; binaries go to the panel), and the note bar. The new core slot `note-bar` renders the git feature's one-line bar "Changed on another device — Resolve" over an open conflicted note; it never opens the view by itself and never touches the buffer, so autosave keeps writing the user's text locally (a conflicted file is never committed). Binary conflicts list the `name (conflict <device> <date>).ext` copy with Keep mine, Keep theirs and Keep both. The status reads `Conflict n` with binaries counted.
- **Mine** in the view is the editor's buffer when the note has unsaved typing, else the file. If the base object was collected the view is two-way (every difference overlaps).

## Goal

Version history and multi-device sync for a vault through Git, with merges that understand notes, so a sync never loses a change and never leaves conflict markers in a note. As much as possible in Rust; the UI in React.

## Split

| Layer                                                        | Owns                                                                                                                                                                                                                                                                                                                |
| ------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `src-tauri/src/git/` (Rust, Tauri-free, shared with the CLI) | reading the repository with `gix`, and from 2026-11-24 (planned) everything else gix can do (objects, refs, index, status, merge base, writing objects and commits), status, the 3-way merge, rebase replay, the scheduler, the managed ignore and attributes blocks, history, LFS decisions, the credential helper |
| System `git` (child process)                                 | `push` and `lfs` only (gix 0.91 has neither); planned, ADR 2026-11-24: every other git call moves to gix (fetch, clone, config, identity, signing options)                                                                                                                                                          |
| `features/git/`                                              | Tauri glue, settings fragment, secrets declaration, CLI and IPC contributions, the web panel, status item, setup page, merge view and history tab                                                                                                                                                                   |

## Requirements

- `git` installed. The setup page detects it (with a `PATH` that adds Homebrew and the standard install dirs, which a GUI app lacks) and on macOS offers "Install Command Line Tools".
- `git-lfs` only when LFS is turned on.
- `gix` (MIT/Apache-2.0, approved by the user 2026-11-20), exact version pinned when work starts, minimal features, no network features.

## Setup (Settings > Git)

**Set up by default** (the user, 2026-11-20: "By default setup the git repo"). With the feature on, a vault that opens and has no setup recorded is set up by the first pass of the cadence thread, once per open:

- the vault root is already a repository: used as it is ("Use existing repository"), the managed `.gitignore` block is written, **no extra commit** until there are changes (the block is a pending change);
- a folder above the vault is a repository (a docs folder in a code repo): **not set up automatically**, never a silent commit into a parent repository. The status item reads "History off" and a click, like Settings > Git, shows the setup choices ("Local history only" makes a repository of its own in the vault; "Use existing repository" needs the vault root itself to be one);
- otherwise "Local history only": `git init` through gix, the ignore block, and the first commit `chore(setup): start version history`;
- no git identity: the repository and the block are made but no commit; the existing "Set your git name and email" state follows, and the first commit after the user sets one is the `chore(setup)` commit (an empty repository's first commit is always that one);
- **Stop version history** (Settings > Git, per vault) removes Writer's setup record (`.writer/git/state.json` `stopped`, device-local: the vault stops counting as set up, no automatic commit, no setup on the next open) and never touches `.git` or the history. The vault then shows the setup choices; choosing one clears the record.

The setup record is that device-local state plus the managed block (`git::is_set_up`): a vault is set up when it is a repository holding the block and has not been stopped.

A remote is optional (the user, 2026-11-19). Without one, Git is local version history: automatic commits, history, diff and restore, the merge view for conflicts the user makes locally; nothing is fetched or pushed. A remote can be added, changed or removed later from the same page.

0. **Local history only**: Writer runs `git init` if the vault is not a repo, writes the ignore block and makes the first commit. No remote, no sign-in, no network.
1. **Use existing repository**: the vault is already a repo; its remote and branch are used as they are, and a repo with no remote is the local-only mode.
2. **Add a remote**: paste an SSH or HTTPS URL; Writer runs `git init` if needed, writes the ignore block, makes the first commit, and pushes. The remote is linked, changed and removed by gix in the repository's own `.git/config` (`git/config_write.rs`, no `git` binary; ADR 2026-11-24): a locked write (`config.lock`, includes not expanded, comments and order kept), the URL stored as written with git's default fetch refspec, the URL read back with `insteadOf` applied; removing it deletes `refs/remotes/origin/*` (`HEAD` included) in one ref transaction and unsets `branch.<b>.remote` / `.merge` of the branches that tracked it, `branch.<b>.pushRemote` and `remote.pushDefault` when they name it, as `git remote remove` does (a header the unset empties goes, one that still holds a comment stays). Changing the URL edits the section that holds it, never adds a second `url`; a remote defined only in an included file is refused. A remote whose URL cannot be read is an error, never "no remote": sign-in fails its Remote step and replaces nothing. A `.git/config` that is a symlink is followed and its target rewritten, as git does. The user's global config is never written.
3. **Sign in with GitHub / Forgejo** (`git/forge.rs`, `forgejo.rs`, `github.rs`, `signin.rs`; ADR 2026-11-18, notes of 2026-11-23). The forge CLIs are one table, `forge::FORGES` (id and binary `gh` / `fj`, version probe, hosts signed in to, token at use, repository creation, owner lookup, install link and every label); a third forge is one entry. Settings > Git shows each forge's rows from `git_tools`: not installed: "Install <CLI>"; signed out: "Run gh auth login" / "Run fj auth login"; signed in: "Create private repository" (one row per host for a CLI signed in to several; `fj auth list` is the host list). One click runs `git_sign_in`, one action in three reported steps, the first failure stopping it (the next ones stay "Waiting"; each failed step carries its kind, `auth`, `offline`, `local-network`, `taken`, `other`, ready for a "Show logs" button):
   - **Remote**: a remote already linked on the chosen host is used as it is; with none, `gh repo create <name> --private` / `fj -H <host> repo create <name> --private` (name by one rule: letters, digits, `-_.`) and the URL it prints is linked as `origin` over HTTPS. A remote on another host or over SSH is never replaced: the step fails "A remote is already linked: remove it first". A name already taken ("already exists") offers "Link existing <name>" (the repository of that name under the signed-in account's own login, read from `gh api user` / `fj whoami`, never another owner's) or a name field, and runs again.
   - **Credential**: the source becomes `gh` / `fj`, bound to the remote's host (device-local state). No token is created, copied or put in the keychain.
   - **First push**: `branch.<b>.remote` / `.merge` are written to the repository's own config through gix, then one whole sync runs (fetch, replay, push; an empty remote takes the history).
   - The result shows the remote and "Synced", or the failed step.

If the vault has Obsidian Git settings (`.obsidian/plugins/obsidian-git/data.json`), its intervals and commit message prefill Writer's settings once (read-only).

## Credentials

- SSH: the user's ssh-agent and keys, untouched.
- HTTPS: Writer's binary in credential-helper mode, `writer git-credential` (the git credential protocol on stdin/stdout), registered per command as git's **only** helper: `-c credential.helper= -c credential.helper=!writer …` (the empty value clears the user's helpers for that call, so git's `store` after a success never hands Writer's token to them, e.g. to `store` or the macOS keychain helper). It answers from the secret `features.git.token` (declared in `feature.json` `contributes.secrets`, stored by `features/secrets.rs` in the one Keychain item) or, when the user picked "GitHub CLI", from `gh auth token` read at that moment (never copied, GitHub hosts only).
- The token is **bound to the host it was saved for**: choosing the token source records the host of the vault's `https` remote (`token_host` in `.writer/git/state.json`, not a secret) and the vouching process applies it; no other host is answered, and nothing when no host was recorded (save the token again after linking another remote).
- The **forge CLI sources** (`gh`, `fj`) read the CLI's login at the moment of use, never copied, stored or logged, and Writer never writes the CLI's files. `gh`: `gh auth token --hostname <host>`, for GitHub's hosts only. `fj` has no command that prints a token, so the helper reads its saved login (`keys.json` in the data directory of `forgejo-cli/forgejo-cli`: `hosts` maps `name[:port]` to `{type: Application, token}` or `{type: OAuth, token, refresh_token, expires_at}`; only the asked host's `type`, `token` and `expires_at` are read, everything else skipped unread; an unknown shape is no token) and answers only the host the vault was bound to at sign-in. An OAuth login past `expires_at` is refreshed by `fj` itself, which does so on any command that talks to the host: Writer runs `fj -H <host> whoami` once (bounded, through `Exec`) and reads again; still expired, the sync says "Sign in again: fj auth login". Writer never refreshes a token itself. Format and refresh read from forgejo-cli 0.7.0 (MIT OR Apache-2.0), `src/keys.rs`.
- **macOS Local Network.** `Info.plist` carries `NSLocalNetworkUsageDescription` so macOS asks when a vault's forge is on the local network; a git failure with "No route to host" (macOS only) reads "Can't reach the server. On macOS, check Privacy & Security > Local Network." (`transport::classify`, kind `local-network`; a possibility, so the status reads Offline, not Error).
- Writer registers its helper only when it has a credential for the vault (a saved token, or a forge CLI source); otherwise git runs with the user's own helpers untouched (fix 2026-11-21).
- **The spawner vouches for its own git child** (decided with the maintainer 2026-12-03, recommended option; ADR 2026-11-18 addendum 2026-12-03; code `git/vouch.rs`, `Exec::run_git`). The helper process holds no secret and reads neither the keychain nor a forge CLI: it forwards git's request over a private Unix socket and prints what comes back. The Writer process that started git (the app's sync, or `writer git:*`; both spawn git through `git/transport.rs`) opens, per git run, a socket in a fresh 0700 folder under the OS temp dir (random name, removed when the run ends and on every error path) and mints a random nonce in memory; both reach that git child through its environment only (`WRITER_GIT_CREDENTIAL`, `WRITER_GIT_NONCE`; never argv, never another child). It answers a connection only when the peer's pid (`LOCAL_PEERPID` on macOS, `SO_PEERCRED` on Linux) is a descendant of the git child it started (`ipc/peer.rs` `level_below`, with start-time fingerprints; fail closed), the peer runs Writer's own binary, the nonce matches (constant time), and the existing rules hold (`get` only, https only, the bound host or the forge's hosts). The token is read from the keychain or the forge CLI at that moment and never kept. The nonce serves the whole run (git and LFS may ask several times); the peer check is the main guard, the nonce the second. Without the environment, a reachable socket or an answer the helper prints nothing and exits 0 (git: "authentication failed"). The helper relays only `get` and forwards only `protocol`, `host` and `username`. Anything git starts is its descendant and would pass the check, so a helper-carrying call is hardened and checked first (`git/guard.rs`, run by `Exec::run_git`, the one seam; ADR addendum "Review pass"): the inherited `GIT_*`, proxy, TLS-trust and preload environment is removed and `GIT_ALLOW_PROTOCOL=https` set; `-c core.hooksPath=/dev/null core.askPass= core.fsmonitor=false push.gpgSign=false submodule.recurse=false` (and the fetch and push submodule keys) are pinned (commit signing, which is gix's, is untouched); and the effective configuration is read with gix and git is not run, with one line ("Writer won't send your Git login: this repository's config runs programs or redirects requests (<key>)"), when it holds `hook.*.command`, `protocol.*`, `remote.*.vcs`, `lfs.customtransfer.*`, `lfs.standalonetransferagent`, `lfs.extension.*` or `url.*.insteadOf` / `pushInsteadOf` to a remote helper (`<name>::`, any scope), or, from the repository's own config only, `http.proxy`, `sslVerify` off, `sslCAInfo`, `sslCAPath`, `curloptResolve`, `sslBackend`, `remote.*.proxy`, a url-scoped `credential.*.helper`. The helper is registered, and the guard applies, only when the remote's effective URL (`insteadOf` and `pushInsteadOf` applied, fetch and push) is `https`: a remote rewritten to ssh in any scope runs with the user's own setup, with no helper, no vouch and no refusal (`transport::https_remote`). The helper's command line is only `<exe> git-credential` (git adds `get`); `--source`, `--service` and `--host` are gone, the spawner knows them. A system without Unix sockets refuses the run. Before vouching, `Exec::run_git` asks git itself (the same hardened command) for the effective fetch and push URLs and for `config --list --show-scope --show-origin -z`, and decides on that output (a listing that does not parse refuses); `core.alternateRefsCommand`, `maintenance.auto` and `gc.auto` are pinned off too. The files the check read (listing origins, includes, git's default files, absent ones too) are recorded around the listing and compared again before every answer (device, inode, size, ctime): a racing writer is caught at answer time. A probe's output is capped and a full cap refuses. **Headless `writer git:*` never vouches**: an https remote that needs Writer's login (token or forge source) is refused with "Open Writer to sync with your login"; a sync that needs none runs headless as before.
- Never: a token in argv, an environment dump, a log line, an event, a settings file or the vault.

## What is synced

Everything in the vault except device-local state. Writer keeps a managed block in the vault's `.gitignore`, only between `# writer:begin` and `# writer:end`; the user's own lines are never touched:

```
# writer:begin
.obsidian/workspace*.json
.obsidian/cache
.writer/index/
.writer/cache/
.writer/git/
.writer/trash/
.trash/
node_modules/
.DS_Store
Thumbs.db
# writer:end
```

**Never in the middle of an operation.** Writer commits nothing, sets nothing up and restores nothing while the repository has `MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`, `rebase-merge/`, `rebase-apply/` or `BISECT_LOG`, or a detached HEAD (`git::operation`, checked in `auto_setup`, the runtime's `active()` and `Repo::commit` itself, so every path refuses: user, agent, restore, close flush). The status says "Paused: merge in progress" (or rebase, detached HEAD) quietly and the history resumes by itself when the markers go.

**What it leaves out.** A file over `git.lfs-threshold-mb` (100 MB by default) is not versioned while LFS is off (or `git-lfs` is missing): the panel lists "Not versioned: too large (n)" with the names on click. With LFS on it is versioned through LFS instead (see LFS). A file already in LFS is never skipped. A folder with its own `.git` (a nested repository) and any `node_modules` are never walked into. `.obsidian/plugins/*/data.json` stays synced.

**Reading cost.** A version is looked up by its id in that commit alone, falling back to a bounded walk only for an abbreviated id; per-file lists are cached per HEAD; the Deleted list hides protected and device-local paths and shows the 200 newest with "Show more". Restore writes the open tab's unsaved edits first (the normal save), restores, then reloads the tab through the watcher's reload.

Shared Writer config (`.writer/property-types.json`, `.writer/graph.json`, `.writer/icons.json`) and plugins' code and settings in `.obsidian/` are synced.

## When off, and how it cooperates

Git is an optional built-in feature (ADR 2026-11-20 "let features cooperate through owned points, optional services and rare requires"). With `features.git.enabled` off, or on in a vault that is not set up, everything works exactly as before: the agent keeps its in-memory Changes card, diffs and Undo (`agent/changes.rs`, `agent/line_diff.rs`) as the only path, lint, the editor's save path, window close and the CLI are untouched, and no timer runs. Git adds to the agent, never replaces anything of it.

- The agent **owns** two hook points and one provider point, `agent.turn-baseline` (see "With the agent"), (contract in `agent/api.rs`, registry `features/points.rs`): `agent.turn-started` (the vault root and chat id; emitted from a blocking thread before an idle chat's message is delivered) and `agent.turn-finished` (chat id, title, backend, models, files changed with kind add/edit/delete/move; once per turn, also for a turn with no change and when the process died under it). The agent never knows git exists; with no contributor `emit` returns at once. The agent waits for `agent.turn-started` at most the hook limit and then sends: a contributor still running is left to finish alone and may still be running while the turn does; `agent.turn-finished` waits (bounded by the same limit) for a start still running, so a late start never records after the finish. While a signer is running for the vault (a commit waiting on the user's signing agent) the turn-start save and baseline are skipped at once, so a send never waits on it; edits to files the agent touches then go into the agent's commit (the turn-start save was skipped).
- Git **extends** the hooks and **provides** the baseline from its `start` (`feature.json` `extends`, with an `offNotes` line each for Settings > Features: "Your pending edits won't be saved before an agent turn", "Agent turns won't be saved in history"). The registration is skipped while git or the agent is off, a panic in git's handler fails git only, and git works alone: with the agent off it is the history of the user's edits.
- Git observes writes through `watcher::observe_paths` (no second watcher); paths the managed ignore block names (`.obsidian/workspace*.json`, `.writer/index/`, ...) never reset the quiet timer.
- Off: the Rust half is not set up until the next start (no state, no extension, no ticker), its CLI commands answer "turned off", the skill is not installed, the web half (page, status item, panel, commands) goes at once. All runtime resources belong to one struct (`runtime::Vaults`) with one `shutdown()`.
- A vault that is not set up (no repository or no managed block) gets no commit, no timer action and no error from any hook.

### Plugin settings and secrets (the user, 2026-11-20)

Plugin settings (`.obsidian/plugins/<id>/data.json`) are synced, but before every push Writer scans each changed `data.json` for token-like values: keys named like `token`, `key`, `apiKey`, `secret`, `password`, `auth`, `bearer` (case-insensitive, nested) with a non-empty string value, and long high-entropy strings (40+ chars of base64/hex alphabet). A file that matches is held back from the push (kept committed locally only if it was before; otherwise left out of the commit) and the panel says "Plugin <name>'s settings look like they contain a token — not synced", with **Sync anyway** (this file, until its token values change) and **Never sync this plugin** (adds the file to the managed ignore block). The scan runs locally, logs only the plugin id, never the value.

## Cadence

Designed with the user on 2026-11-20, after the lint lesson (fixes on every autosave rewrote the line being typed): Git never acts while the user types, and one idle constant is shared with lint.

**Commits (the user's edits)**

- A commit runs after `git.commit-after` of quiet: no file in the vault written for that long, by anyone (the editor's autosave, a lint fix, an external app). Lint's safe fixes land 5 s after typing stops, so they are always in the same commit as the edit, never their own.
- Also: on window close, before an agent turn starts (so the turn's commit holds only the agent's files), and on "Commit now".
- No user commit runs while an agent turn is running in the vault. When the turn ends, the agent's commit goes first, then the quiet timer resumes for the rest.
- A file with an open merge view is never committed until it is saved. Writes by the app are seen through the watcher's self-write detection.

**Commit messages** (designed with the user 2026-11-20): the format of conventional commits, not their spec. The type says who, the scope says what happened, so `git log` alone shows the difference between the user's and an agent's commits.

```
user(edit): Meeting notes, Plan (+2)
user(add): Ideas
user(delete): Old draft
user(move): Plan → Archive/Plan
user(restore): Plan to 2026-11-19 14:03
user(merge): Plan
agent(edit): Rewrite the interview guide
chore(setup): start version history
```

- Types: `user` (the user's edits, restores and merge-view resolutions), `agent` (one agent turn), `chore` (Writer's own housekeeping: `setup` for the first commit, `ignore` when the managed `.gitignore` block changes).
- Scopes: `edit`, `add`, `delete`, `move` (a rename is a move), `restore`, `merge`, `setup`, `ignore`. A commit whose files all share one kind takes it; a commit mixing kinds is `edit`.
- Subject for `user`: the changed notes by title (file name without `.md`, other files with their extension), at most two named, then `(+n)`; a move names `from → to`. For `agent`: the chat title.
- Trailers: `Writer-Device: <device name>` on every commit (the device's one name, `workspace.device-name`, the computer name when blank: `device.rs`, shared with the open-tabs lists); `Writer-Chat: <chat id>`, `Writer-Agent: <backend>` (`claude`, `opencode`) and `Writer-Model: <model id>` on agent commits. The model is the one the turn's main agent reported (its last `message.model`, e.g. `claude-opus-5-5`); a sub-agent that ran on another model adds one more `Writer-Model:` line per distinct model. `Writer-Turn: <turn id>` names the agent turn, so the Changes card finds its commit by chat id and turn id with no time window (two turns of one chat seconds apart resolve to their own commits). History shows it by its display name (Opus 5.5, Haiku 5.5). Backend and model are trailers, never the scope. When the backend reports no model, the trailer is left out (never guessed).
- **Identity**: the author and committer are what `git commit` resolves, and gix resolves them in process (`Repo::identities`, `git/repo.rs`; no `git` binary and no child; ADR [2026-11-24](../docs/decisions/2026-11-24-use-gix-for-everything-but-push-and-lfs.md), which replaces the `git var` call of the 2026-11-20 note and removes its `git/system.rs` lookup). So the environment (`GIT_AUTHOR_NAME/EMAIL`, `GIT_COMMITTER_NAME/EMAIL`, `EMAIL`), the repository's `.git/config`, `include` and `includeIf` (a work identity for some folders), the global `~/.gitconfig`, `$XDG_CONFIG_HOME/git/config` and the system config all apply as git applies them. gix never guesses a name from the system user and the host name (git's `user.useConfigOnly`). `EMAIL` counts, as for `git commit`: with a configured name it supplies the email, and `user.email` beats it (an explicit setting of the user, pinned against `git var`). The config of the git installation (Homebrew's `etc/gitconfig`, Apple's `share/git-core/gitconfig`) is read too: its path is worked out from where `plugin_env::which` found `git` (a Homebrew `bin/git` resolves into `<prefix>/Cellar`, an Apple one into its developer directory, the macOS `/usr/bin/git` shim stands for the Command Line Tools'; Linux's own `/etc/gitconfig` is the system config already) and handed to gix as a path, so nothing runs `git` to look for it (the macOS shim opens an install dialog when the developer tools are missing). git matches `gitdir:` against the resolved repository path and gix against the path as given, so the resolved path is tried first and the given one second, which agrees with git through a symlink. The answer is checked at setup and at every commit, and remembered per vault for the status poll (`git::IdentityCache`, owned by the feature's state), refreshed when Settings > Git opens and when a commit fails. Nothing is invented: no "Writer" fallback, no email made from user data. When no identity resolves, Writer does not commit: the status item reads Error, the panel and Settings > Git say "Set your git name and email" with `git config --global user.name "Your Name"` and `git config --global user.email you@example.com`, and the setup stops before it writes into the vault. Tests compare the engine with `git var` in a temp repository, in a hermetic child process (`git/test_child.rs`: temp `HOME` and XDG dir, no system config), with an `includeIf "gitdir:..."`, environment overrides, and a repository reached through a symlink; they skip without `git`.
- Lint fixes never get their own commit: they fall in the quiet window of the edit they follow.
- A replayed commit (sync) keeps its message and trailers.
- The template `git.commit-message` (Advanced) only shapes the subject, default `{{notes}}`; placeholders `{{notes}}`, `{{date}}`, `{{hostname}}` (the same device name), `{{numFiles}}`, `{{files}}`. Writer always adds the `type(scope): ` prefix and the trailers. History labels and badges rows from the type, scope and trailers.

**Sync (with a remote)**

- Fetch, replay and push about 10 s after each commit, every `git.sync-interval`, on vault open and on window close (short timeout), and on "Sync now".
- A fetched change to a note that is open in an editor is applied only after the same idle time as lint's fixes (5 s without typing): merged into the editor as one transaction (one undo step, `userEvent: "git.sync"`, caret and selection mapped), never a reload under the user's hands. Closed files are written at once. A true overlap leaves the file as the user has it and shows the "Changed on another device — Resolve" bar over the note; the merge view opens only when the user asks.

| Setting                | Default     | Choices / meaning                                                  |
| ---------------------- | ----------- | ------------------------------------------------------------------ |
| `git.commit-after`     | 1 min       | 30 s, 1 min, 5 min, Manual (only "Commit now", close, agent turns) |
| `git.sync-interval`    | 5 min       | 1, 5, 15 min, Manual (not shown without a remote)                  |
| `git.agent-commits`    | on          | each agent turn its own commit; off: agent edits join yours        |
| `git.commit-message`   | `{{notes}}` | Advanced; subject template, see Commit messages                    |
| `git.lfs`              | off         | Advanced; see LFS                                                  |
| `git.lfs-threshold-mb` | 100         | Advanced; see LFS                                                  |

Obsidian Git settings, when present, prefill `git.commit-after` and `git.sync-interval` once (read-only); its commit message is not imported (Writer's prefixes would be lost).

### Settings page

Short, the rest folded:

```
Git                          ● Synced 2 min ago
Remote     github.com/me/vault   [Change]
           [Sync now]  [Pause]
Save versions   [After 1 min quiet ▾]
Sync            [Every 5 min ▾]
Agent turns     [✓] Own version per turn
▸ Advanced
   Commit message     {{notes}}
   Large files (LFS)  [ ] over [100] MB
   Ignored            [Edit .gitignore block]
▸ Logs
   [All] [Errors]            [Copy] [Open log folder]
   14:03:21 ERROR git fetch failed (exit 128): fatal: Authentication failed for ...
```

Logs is a collapsed section that mounts the core log view for target `git` (today's lines, then live, errors red; no feed while collapsed). Every error (the status line, the sync error, a failed sign-in step, an action's failure) carries "Show logs", which opens the section at the latest error or warning. Every `git`, `git-lfs`, `gh` and `fj` call logs one line on target `git` (program and subcommand, duration; on failure the exit code and stderr, redacted, at most 4 KiB; never arguments, never a helper's answer). Spec: `SPECs/local-logging-spec.md` "UX".

Without a remote the Remote row reads "None" with "Add a remote", and "Sync" is hidden. Before setup the page shows the four setup choices (below) instead.

## Sync

With no remote, sync is step 1 only: commits on the cadence, never a fetch or push, never a network error.

1. Commit pending changes.
2. `git fetch` the tracking branch.
3. If the remote has commits the local branch lacks, replay the unpushed local commits in order on top of the remote head: for each commit, merge each changed file with base = that commit's parent, mine = the commit's version, theirs = the current rebuilt tree; write new commits with the same message, author and date.
4. `git push`. If rejected because the remote moved, go back to 2 (at most 3 rounds, then "Sync failed: remote keeps changing").

The state before a sync is recorded in `.writer/git/sync-state.json` (device-local, written atomically like every file of `.writer/git/`). An interrupted sync (crash, quit) resumes from it or rolls back to the recorded head; the working tree is never left half-replayed. Recovery runs under the repository's write lock **before every commit** (user, agent, setup, the close flush; `git::commit_user` and friends run it themselves) and when the vault opens; `Repo::commit` refuses while the record exists, so the files the interrupted sync had not written yet are never committed back at their old version. The record is cleared as soon as the working tree and the index follow the new head, before the push, so a failed push leaves nothing to recover. The replay's conflicts are recorded before the branch moves (a crash after the move still finds them).

**Confinement** (fix 2026-11-21). A remote tree is not trusted. Every working-tree write and removal of a sync and of the merge view goes through `vault_ops::confine_with` with `sync::PROTECTED`: `.git` in any spelling (case variants on APFS, the HFS+ ignorable code points, trailing dots, `git~1`) at any depth, the device-local `.writer/git/` (a remote `plugin-scan.json` must never pre-approve a token) and any path through a symlink (git never writes beyond a link either) are refused; `.obsidian` syncs. Refused paths are never written, are listed in the panel ("Not written: … (protected path)", dismissed with the other notices) and printed by `writer git:sync`. Writes are the app's one atomic write (`vault_ops::write_bytes`) plus git's file mode.

**The last push guard.** Before any push the unpushed commits are scanned: one that adds a held-back plugin `data.json` stops the push (also when the replay had nothing to rebuild on, e.g. an empty remote); the replay scans a merged result too.

**Status is read-only.** `git_status` never writes: a conflict the user settled outside the merge view is left out of the status and forgotten by the next commit or sync, under the write lock (`conflicts::forget_settled`).

**Open notes.** `git:applying` comes twice with one payload (`{ paths, done }`): before the writes (the editors hold every save of those notes, `lib/save.ts` `holdSaves`) and after them (the written notes are applied at the typing idle, the others released). A watcher event during a save in flight is never dropped behind it. When the buffer overlaps the synced change, the conflict is recorded in Rust (`git_conflict_record`: base = the text last saved, the buffer written as the user's version, under the write lock) so the note bar shows and no automatic commit takes the user's text over the other device's.

**Close and exit.** The sync at close runs on a feature scope thread with one deadline for all its calls and rounds (8 s, `close::FEATURE_BUDGET`, the one close budget; the window teardown that runs it is off the main thread and the exit waits for it under one total deadline, `SPECs/linux-support-spec.md` "Closing"); the closing side waits for it that long plus a short grace, never running network git itself. The cadence starts its syncs on scope threads too, so the ticker never waits on the network.

## Merge

Per file, base / mine / theirs, in `git/merge.rs`:

- **Markdown**:
  - **Front matter**: merged per property. A property changed on one side takes that side. Added on both with the same value merges cleanly; changed on both to different values is a conflict on that property only. Key order follows mine, then theirs' new keys. Formatting stays byte-minimal through the frontmatter patcher (`index/patch.rs`).
    - _Amended 2026-12-18 (note timestamps, phase 2; `SPECs/note-timestamps-spec.md`)._ One exception to "changed on both to different values is a conflict": `created_at` and `updated_at` in a note that `note_stamp::eligible` names (not `.excalidraw.md`, `.base`, tool folders) are settled by `git/merge.rs` itself and never offered, in the sync, the open-note apply and the merge view. The later `updated_at` wins and the earlier `created_at` (instants read with `note_stamp::parse_stored`, a zone-less or date-only value in this device's zone). A side that removed the key, holds it twice, or whose value does not read has no value: the other side's reading value is taken; none reads, mine stays. A value more than a day ahead of this device's clock does not read. Equal instants keep mine. The rule runs where both sides changed the key (or one removed what the other changed); a key only one side changed takes that side as any property, and a removal the other side left untouched stands. Saving the merge view applies the same rule over the front matter it composes; "Take mine" / "Take theirs" write that side's file as it is (the user's explicit whole-file choice, keys included). A front matter the property splitter cannot read (not a mapping) is still one `frontmatter` conflict.
  - **Body**: diff3 line merge over the shared line-diff core (`text_diff/lines.rs`, moved from `agent/line_diff.rs`, not copied). Non-overlapping edits, including adjacent lines, merge cleanly.
- **Other text** (`.base`, `.canvas`, `.excalidraw`, `.json`, code): line merge. JSON files whose three versions parse merge per top-level key first.
- **Binary**: no merge. The remote version stays at the path; mine is kept beside it as `name (conflict <device> <YYYY-MM-DD HHmm>).ext` (this device's name; a counter, `… HHmm 2).ext`, when that name is taken) and listed in the panel.
- **Delete vs edit**: the edit wins and the file is restored; the panel says so.
- **Rename**: within one commit, Writer's move trailers, then the same blob, then text of one extension sharing at least 3 distinctive lines (not blank, not front matter, not repeated in the file) and half of them, as a unique pair. Over the other device's range of commits only its recorded moves (chained) and exact blobs count: two notes made from one template are never one file. Edits follow the renamed file; an edit that follows a rename the other side also edited is a conflict (both paths recorded), never a silent merge.

The owner keys and the updated time of a chat note are settled by their own rule (`SPECs/server-mode-spec.md` 3.1).

A true overlap pauses the sync for that file only. Other files complete; the file is marked conflicted.

## Merge view

A page kind `git-merge` with three columns, Mine, Result and Theirs:

- Each conflicting hunk offers "Take mine", "Take theirs" and "Take both" (mine then theirs).
- The Result column is editable.
- Front matter conflicts show per property with the two values.
  - Not `created_at` and `updated_at` (see Merge): they are never rows.
- "Save" writes the result through the one write path, completes the replay and resumes sync. The note's buffer is saved before the view opens and again before Save; if the file changed on disk since the view opened, those edits are merged into the result (base: the text the view opened on), and when they overlap Save writes nothing and says "The note changed; reopen".
- `writer git:resolve` goes through the running app when it has the vault open (its editors are told, its write lock held), headless otherwise.
- "Cancel" keeps the file conflicted, and sync stays paused for it.

The note on disk keeps mine until Save; it never contains conflict markers.

## LFS

Off by default (hosting can cost money). When on and `git-lfs` is installed, files above the threshold are tracked through a managed block in `.gitattributes` (the same markers). When `git-lfs` is missing, the setting is disabled with "Install git-lfs to use this".

### Built (2026-11-20, phase 5)

In code and tested against a fake `git-lfs` and, where it is installed, the real one (the real-tool test skips without it); not run against a real remote or in a real window.

- **Settings** `git.lfs` (off) and `git.lfs-threshold-mb` (100) are one row in Advanced ("Large files (LFS) [ ] over [100] MB", `features/git/web/components/lfs-row.tsx`); the switch is disabled with "Install git-lfs to use this" when `git-lfs` is not found. `git-lfs` is found like `git` is: the user's login shell (`plugin_env::which`), cached for a minute (`Vaults::lfs_available`, refreshed when the page opens). What applies is `git::Lfs { enabled: on && installed, threshold }`, passed to the engine by the caller (the app's runtime from the settings, the CLI from the settings file); the engine never reads settings.
- **One pattern rule: per file.** A file that crosses the threshold gets its own line in the managed block of `.gitattributes`: its exact path, anchored with `/`, glob characters escaped, quoted when it holds a space (`"/my clip.mov" filter=lfs diff=lfs merge=lfs -text`). A per-extension rule would pull every small file of that extension into LFS and make "above the threshold" false. A file once in LFS stays (its line stays while the file exists); lines of files that are gone are dropped when the block is next written, in the commit that adds the next file. Written in the same commit as the pointer, sorted, idempotent, the user's own lines untouched (`git/lfs.rs` over the generalised splice `ignore::replace_block`, one code for both blocks). Two devices that each change the block merge by the union of its lines (the block stands for itself as one line while the rest of the file is merged as text, so a line either side added outside the block is kept and a true overlap outside it is a normal conflict). Only the block change is committed on top of the version in the commit (HEAD's, or the user's own edit when it is part of the commit): other unsaved edits of `.gitattributes` stay pending; a line stays while its file exists or its pointer is still in HEAD.
- **Pointers are written in-process, not through `git lfs clean`.** The format is three fixed lines and the store is `.git/lfs/objects/<aa>/<bb>/<oid>`: a commit streams the file through sha-256 (the `sha2` the app has) into the store (written under a temp name, renamed), then commits the pointer blob with the index entry carrying the real file's stat. This keeps recording a version independent of `git-lfs` (and of a child per file in the commit path) and needs no scope; `git-lfs` is used only to move objects. Rule for a file, in order: a file on disk that is itself a pointer (never downloaded) is committed as it is; one whose HEAD version is a pointer stays in LFS whatever the setting says (a moved file takes its source's version, and a delete plus an add of the same content is paired into a move _before_ the size limit is asked, comparing sizes first and hashing only a same-size candidate); one that any `.gitattributes` rule covers (the user's own `*.psd filter=lfs`, read through gix's attribute stack, or Writer's block) is a pointer whatever its size, so git's own clean filter agrees, and is never "Not versioned"; any other file is a pointer when LFS is enabled and it is above the threshold, and gets its line in the block. The object store is `<common git dir>/lfs` (a linked worktree uses the main repository's), written under a temp name in `lfs/tmp` and renamed; an object already there is not copied again.
- **`git lfs install --local`** runs once per vault (skipped when the repository's config already has `[filter "lfs"]`) before the first commit and sync with LFS on: filters and hooks in the repository's own config for the user's own git; nothing global.
- **gix never runs the LFS filter.** gix's status would start the repository's `filter.lfs` driver (`git-lfs filter-process`) itself, a child outside the feature's scope; files whose index entry is a pointer are excluded from gix's status (`:(top,literal,exclude)` pathspecs, chosen by the `filter` attribute, only looked for when some `.gitattributes` or `info/attributes` names `filter=lfs`) and compared by Writer against their pointer (size and time first, a hash only when they moved). Status, commit, merge and restore never start `git-lfs` except through `Exec`.
- **Sync.** Before the working tree follows a fetch, the large files it adds or changes whose object is missing are downloaded (`git lfs fetch origin <remote branch>`, through `Exec` and the same credential helper) so the files written are real; with `git-lfs` missing the pointers are written as they are. Files are then written from pointers as streams (compared by pointer, copied from the store through a temp file under `lfs/tmp`, the target confined to the vault, announced to the editors), never held in memory. One best-effort catch-up after every sync downloads what is still a pointer on disk; a failure is logged and the files are listed in the report (`lfs_missing`, `writer git:sync` prints them), it never stops the sync or the push. Before a push the local store's objects go first (`git lfs push origin <branch>`); with a local store and no `git-lfs` the push stops with "Install git-lfs to sync large files" rather than send pointers without their objects. LFS content moves whenever `git-lfs` is installed, whatever the setting says. Every `git lfs` call pins the server to the remote's own (`-c lfs.url` and `lfs.pushurl`, derived from an HTTPS remote the way git-lfs derives it), so a `.lfsconfig` in the vault cannot send the credentials elsewhere; SSH and `file://` remotes pin nothing. `git-lfs`'s folder (found once per runner, login shell included) is on every child's `PATH`, so git's own `pre-push` hook finds it. **The repository lock is let go for the transfers** (they only append to the object store, and can take minutes): the sync re-reads the repository afterwards and runs the round again when a commit landed meanwhile; a pre-turn commit waits for the next pass only while a sync holds the lock for a replay or write. A transfer error is one line, "Large file transfer failed" (or the same Auth / Offline lines as git's), with the sanitized output under Details; the status is Syncing during transfers, the transfer timeout is 30 minutes (close-time sync keeps its short cap).
- **Merge.** An LFS pointer is binary for the merge: two versions of a large file keep both (the remote's at the path, mine beside it), like any binary.
- **History, diff, restore.** A large file has no line counts and diffs as its two sizes (from the pointers, whether or not the object is on this device: no object is read for a list or a diff). Restore of an LFS file copies the object from the store as a stream and commits a new pointer; it refuses ("This large file is not downloaded here") rather than write a pointer over the file, and refuses ("Turn on large files (LFS) to restore this file") a file that would then be left out as too large, instead of reporting "no new version". The history text view (`git:show`) reads the object.
- **Turning LFS off later** adds nothing new (a new large file is "Not versioned: too large"), leaves existing LFS files, `.gitattributes` and history as they are, and keeps committing edits to a file already in LFS as pointers. The panel shows "Large files (LFS): n" (files whose HEAD version is a pointer and named by the managed block).
- **CLI.** `writer git:status` prints `lfs: on|off, n files in LFS` and `not versioned (too large): <path>` lines; json has `lfs: { enabled, installed, files }` and `tooLarge`. `git:commit`, `git:sync` and `git:restore` use the settings file's values. The `writer-git` skill (bundle v27) describes large files.
- **Limits.** A user's own LFS rules are honoured when committing (pointers, never "Not versioned") but their files are not counted in the panel (it counts the managed block's files). A restore of a text large file shown with `git:show` reads it whole. LFS locks and `.lfsconfig` are not read by Writer (git-lfs reads `.lfsconfig` itself, with the server pinned as above). The credential helper's host binding to the origin host for LFS requests is part of the credential-helper fixes (worktree `git-fixes-34`) and is to be checked after they land.

## History

Designed with the user on 2026-11-20.

### Built (2026-11-20)

The engine reads through gix in `git/repo.rs` (`file_versions` follows a file through renames: the `Writer-Move-From:` / `Writer-Move-To:` trailer pair (percent-encoded paths, so arrows and double spaces in names survive) Writer puts on commits that move files first, git's rename detection otherwise; `deleted_files`, `blob`, `resolve`), `git/history.rs` builds on them (`versions` with line counts, `diff` against parent, current or another version, `restore`), the commands are `plugin:git|git_history`, `git_deleted`, `git_version_diff`, `git_version_text`, `git_restore`, `git_stop`. The web half is the page kind `git-history` (core, `feature: "git"`, view in the slot `page-view:git-history`), `features/git/web/components/history-page.tsx` and `version-detail.tsx`, the pure grouping in `web/lib/history.ts`, and core's one diff component `src/components/diff/` (`TextDiffView`: rendered note, property rows, Source toggle, Formatting only; the agent's Changes card renders through it too, with git off). Cooperation: git `provides` `git.history` (a service: open a file's history) and `uses` `agent.chats` (a service the agent now provides: "Open chat" on an agent version, hidden while the agent is off). The Changes card's "View in history" goes through the same service (the agent `uses` `git.history`): `commitForTurn({chatId, turnId, finishedAt})` finds the turn's commit by the `Writer-Chat` and `Writer-Turn` trailers and answers `{rev, settled}` (`settled`: found, or git committed past the turn without one, so the card drops its `onCommit` listener and asks no more), `onCommit` tells the card to ask again, `openHistory(path, {rev})` opens the tab; with git off or the vault not set up the card shows no link. A deleted file's row in the Versions panel has Show history in its right-click menu.

Writer's own moves: a `user(move)` commit records `Writer-Move`, so a file that was moved and edited keeps its history; `relocate` itself stays unaware of git, so a move-with-edit that Writer's relocate did not commit as one move relies on git's similarity detection.

### Where

- One **History tab** per file: page kind `git-history`, a normal tab (back/forward, split, middle-click).
- Opened by "Show history" from the tab menu, the file tree menu (files and deleted entries) and the palette, and from an agent Changes card (below).
- Left: the version list. Right: the selected version.
- Header of the selected version: date, time, device or agent badge, message, then actions: **Restore**, **Copy**, **Open** (the version read-only in a tab), **Open chat** (agent versions).

### List

- Grouped by day ("Today", "Yesterday", then dates).
- A burst folds into one entry: consecutive versions from the same author (device or chat) less than 15 min apart, "14:02–14:32 · 6 saves", expandable. Nothing is hidden, only folded.
- Each entry is labelled with who changed it: the device name for automatic commits, an agent badge and the chat title for agent turns, the message for manual commits. Each also shows its +/- line counts.
- History follows renames and moves (Writer records them through `relocate`; for others, git's rename detection on the commit). Older entries show the old name.
- **Deleted notes**: the panel has a "Deleted" section listing files removed from the vault. Each opens its History tab, and the last version can be restored.

### Diff

- Selecting a version shows **what changed in that version**: that version against the file's previous version. "Compare with current" switches to that version against the file now (what Restore would change). Shift-click a second entry to compare any two.
- **Notes** are shown rendered, like the editor (headings, lists, links, embeds as their labels), with insertions underlined in the success colour and deletions struck in the danger colour. Word-level within a paragraph, unchanged blocks folded.
- **Front matter** changes show as property rows above the body (name, old → new, added, removed).
- A **Source** toggle switches to the raw line diff. A version whose only change is formatting (whitespace, line breaks) says "Formatting only" and offers the toggle.
- Other text files (`.base`, `.canvas`, `.excalidraw`, JSON, code) always show the line diff. Images show before and after side by side; other binaries show their sizes.
- **One diff component** serves the History tab and the agent's Changes card: a rendered-with-marks view over the shared text diff (`src-tauri/src/text_diff/`: `lines.rs` the Myers core moved from `agent/line_diff.rs`, `words.rs`, `note.rs`; the lint engine uses the same core), with the Source toggle. The card's current line view becomes its Source mode.

### Restore

- "Restore" writes that version back as a new change through the one write path, committed as "Restore <file> to <date time>". History is never rewritten.
- For a deleted file, the file is recreated at its last path (or a free name beside it).

### With the agent

- Each agent turn that changed files is its own commit, `agent(<kind>): <chat title>` with the trailers `Writer-Chat:` and `Writer-Agent:` (see Cadence), so history shows it with an agent badge. What Writer's own tools wrote in the turn is in it too (`SPECs/native-agent-spec.md` 6.5); a restore, a sync or a merge an agent asks for is the version it makes itself. The user's pending edits are committed just before the turn starts. A file the user also edited during the turn goes into the agent's commit when the agent touched it; otherwise into the user's next commit.
- The Changes card gets "View in history" (opens the History tab on that commit). The history entry gets "Open chat".
- The card's Undo stays as today (in-memory, this session).
- **Shell-command changes get a diff.** Git contributes to the agent's provider point `agent.turn-baseline` (contract in `agent/api.rs`; ADR 2026-11-23): "this file as it was when the turn started". At `agent.turn-started`, after the user's pending edits are committed, git notes per chat (memory only), under the repository's write lock, the HEAD commit (read once) with the turn sequence the agent gave it, and the paths still not in that commit (`git/baseline.rs`, `Repo::uncommitted_at`: skipped large files, ignored or held-back files, a turn of another chat running, symlinks, LFS pointers still on disk, skip-worktree and assume-unchanged entries). It answers, in one batch (`Repo::baselines_at`: the repository, the attribute rules and the ignore rules opened once), only for the turn it recorded (a queued message that starts a later turn gets no answer) and only for a path it can vouch for: not in the not-committed set, not under `node_modules` or a nested repository, no git conversion between blob and file (`core.autocrlf` true or input; a `text`, `eol`, `crlf`, `ident` or `working-tree-encoding` attribute; a `filter` other than lfs), and its bytes in that commit at most 2 MiB (an LFS file only when its pointer says it fits and the object is local) -> `Bytes`; or the commit has no such path under any spelling (case, NFC/NFD) and nothing pending has one, and git does not ignore it -> `Absent`. Anything else: no answer, and the file stays "listed without a diff". Nothing is noted when the history could not be brought up to the turn (a merge, rebase or detached HEAD, a sync holding the repository or to finish, history stopped, a vault inside a parent repository); a missing identity needs no check of its own, since what the commit could not take is in the not-committed set. The note is dropped when the turn finishes, at the chat's next turn, when the vault closes and when git stops (the extension is retracted with the feature's scope). Reads go through `git/repo.rs` on the thread that records the change, never the watcher's or the main thread. Git does not decide what is text: the agent does. An edit by a tool outside Writer during the turn is part of the diff; the editor's own saves and files another chat tracks are never asked about (agent side).
- The agent reads history through `writer git:log path=…`, `writer git:diff path=… [rev=…] [against=parent|current]` and `writer git:show path=… rev=…`. They are MCP read tools, and the managed skill says when to use them ("what changed in X last week", "the version before the agent's edit"). Restoring goes through `writer git:restore path=… rev=…`, a write tool.

Read through gix.

## Signing and chat notes (the user, 2026-11-23)

Built as ADR 2026-11-18's three 2026-11-23 notes say: git's effective `commit.gpgsign` decides, Writer signs the commit itself (`git/signing.rs`; gix resolves the options, `Repo::commit_signing_options`: `gpg.format`, `user.signingkey`, `gpg.program` / `gpg.ssh.program` and their arguments, a `gpg.ssh.defaultKeyCommand`; Writer runs the user's signer through `Exec` with gix-object's own argv, so the commit is the one `Commit::sign` writes and `git verify-commit` accepts: OpenPGP and X.509 `<program> [args] --status-fd=2 -bsau <key>` with the payload on stdin and `[GNUPG:] SIG_CREATED` on stderr, SSH `<program> [args] -Y sign -n git -f <key file> [-U] <payload file>` reading `<payload file>.sig`, an inline `key::` key in a private temporary file with `-U`; the signature goes in `gpgsig`, or `gpgsig-sha256`), Writer reads no key material and no `git` binary is involved, a failed signature makes no commit ("Signing failed: unlock your key", kind `signing`, retried after a minute, a sync stops before pushing), signed history or a push refused for missing signatures only suggests it (`Kind::SignatureRequired`), and the "Sign commits" switch writes the vault's own `commit.gpgsign`. Chat notes (`agent::api::is_chat_note`) are never in a user commit: `agent(chat): <title from the note>` with one `Writer-Chat` per chat, or inside their turn's commit.

Failing closed: the configuration is read once per commit (and once per replay round) with gix; only "unset" means unsigned, any other answer (a value that is not a boolean, a repository git does not trust, a timeout, a passed deadline, a stop) makes no commit. The signer runs through the feature's scope (turning the feature off kills it), the save before an agent turn has the agent's hook budget (8 s) for everything, the signer included, and no signer is asked while commits are held after a failure; a budget spent before the signer starts, or with less than 2 s left once the files are read (no time for a signer to answer in; `Exec::too_short_to_sign`, decided in auto mode, review), is "out of time", not a signing failure, and holds nothing; when it runs out between the user's commit and the chat notes' one, the save reports the commit it made and the notes stay pending; that save commits nothing it had not read when the budget ran out, since the turn's message goes out then and later reads may hold the agent's own edits (no baseline is noted either; the changes stay pending; decided in auto mode, review), and the save at close runs on a scope thread under the close budget. Turning signing on re-makes local commits that are not signed (the authors and dates kept), which unblocks a push the remote refused for missing signatures. The message is written byte for byte; an author or committer with an empty name, or a name or email containing `<`, `>` or a line break, is refused rather than cleaned. Known window: the index is read before the signer runs and written after it, so a `git add` made by hand during a long signer wait is overwritten by the commit's index write; the working tree is never touched.

## Start from a repository

Planned, not built. A "Clone from Git…" button on the welcome screen and the palette command `git.clone`: paste a URL or `owner/repo`, pick a folder, and Writer clones it and opens it as a vault. Decision and contract: [ADR 2026-11-24](../docs/decisions/2026-11-24-start-a-workspace-from-a-git-repository.md). Needs the clone engine (Lanes 1, 3 and 4 of the gix ADR).

## Status and panel

- Status item: Synced · Pending n · Syncing · Conflict n · Offline · Error, and **Local** (committed, no remote; never Offline or Error for a missing remote). A click opens the panel.
- Sidebar panel:
  - changed files;
  - conflicts (each opens the merge view);
  - last sync time;
  - "Sync now" and "Pause sync" ("Commit now" and "Pause" without a remote, plus "Add a remote").
- Errors are one line ("Push rejected: authentication failed") with "Details" copying the sanitized git output (no URLs with credentials, no tokens).

## Agents and CLI

- `writer git:status` (changed, conflicted, ahead/behind; `remote: none` without one).
- `writer git:sync` (commits only when there is no remote): through the running app over the socket when it runs (so the app's scheduler and merge view own it), else headless with the same Rust engine. A conflict headless is reported and left for the app.
- `writer git:log path=…`, `writer git:diff path=… [rev=…] [against=parent|current]`, `writer git:show path=… rev=…` (reads) and `writer git:restore path=… rev=…` (writes); see History.
- The managed `writer-cli` skill documents them.
- An agent chat's changes are committed as their own commit when the turn ends, `agent(<kind>): <chat title>` (the Changes card already knows the files).

## On a server

On a headless host (`writer serve`) the feature runs with the same engine, cadence, messages and merge, set up over the control channel. Where its repository is, how its `git` child is hardened, the clone and the control commands are [Server mode](server-mode-spec.md) §5.5 and §4.3. What differs from a desktop for this spec:

- Nothing is set up by itself when a vault opens: `git.setup` does it, once. The desktop sends it from the Git step of Settings > Server ([Server mode](server-mode-spec.md) §5.2): the same repository as the desktop's vault, over SSH with a deploy key or over `https` with a token. The desktop's own login never goes to the server.
- SSH uses the server's own key and the host keys the user accepted, never the machine's `~/.ssh` (§5.5).
- Before its first sync a new way in is checked: one read, and one write that changes nothing (`git push --dry-run`). A key that cannot write says so there, not at the first push.
- "Not set up" means that the host's private repository is not there. The managed block of `.gitignore` says nothing about it (on a desktop it does).
- `writer git:sync` and `git:resolve` as an agent's tools run in the host: there is no window to ask. `git_resolve` settles a conflict that no merge view can.

**Security: a `.gitignore` the agent edits.** The file is the user's, syncs, and must stay in the vault, so an agent (or a note that talked it into it) can write rules that keep its own work out of the history. The user would then trust a history with holes. What the host does:

- Writer's block is put back before each version. Until then `git.status` says "Writer's lines in .gitignore were changed: the next version restores them".
- What the block names (device-local files, the trash, caches) stays out of a version even when a later line un-ignores it.
- A rule outside the block is obeyed: it may be the user's. `git.status` says one of these, the first that holds: the root rules hide every new note; how many files of the last agent turn a rule kept out; how many notes (`.md`, no dot file or folder) the last look at the vault found in no version because a rule, in any folder, hides them. Other files that a rule hides are not counted. A note that has a version already keeps being versioned whatever the rules say, as in Git.
- A folder with a `.git` of its own: what has a version keeps being versioned (on a desktop such a folder is left alone), new files in it are not, and `git.status` counts its notes.
- A `.gitignore` in the vault's folder that is a link or a pipe is removed and written again as a file. One in another folder, and a `.gitattributes`, holds no rules. One over 1 MiB stops the versions, and is said: without its rules what the user keeps out would be versioned.
- What the host may not read (a mount with several owners, a mode the agent took away) is left out of versions and counted in `git.status`; the rest of the vault has its versions. It is never taken for deleted, and a sync that brings another version of such a file leaves it and records a conflict. A `.gitignore` in the vault's folder that cannot be read stops the versions, and is said.
- With `git.lfs` off a rule of `.gitattributes` sends no file to the host's large-file store, and the size limit holds for every file. A file that is in LFS already stays there, up to the limit. With it on, the `.gitattributes` files on disk count as they do for git, also the ones that the same version adds.

## Privacy and logging

Log operation names, durations and outcomes only. Never tokens, remote URLs with credentials, file contents or file paths.

## Tests

- **Merge**: property-level front matter, clean adjacent edits, true overlap, delete vs edit, binary keep-both, JSON per key, rename plus edit.
- **Replay**: order and authorship kept, a conflict pauses one file, resume and rollback from the recorded state, remote moved during push.
- **Transport** against a local bare remote: missing git, timeout, auth failure surfaced, PATH fix. **Config and remote bookkeeping** (`git/config_write_tests.rs`): the same add, set-url, tracking, ref and remove-remote sequence by git and by gix leaves the same `git config --local --list` and refs, git still reads the file, `insteadOf` is applied by the URL read and not by the write.
- **Credential helper**: answers from the secret, the `gh` path, the `fj` path (only the bound host), never logs. **Forge CLIs** (`forge_tests.rs`, `signin_tests.rs`, fake `gh` / `fj`, a fake saved login in a temp HOME, a real temporary repository; the real `fj` login and the network are never touched): the table, `gh` unchanged, `fj` state and hosts, the token read for the right host only, another host and a malformed or unknown file get nothing, an expired token refreshed by `fj` once then reread or none, create argv, and the sign-in action's steps (remote reused, created and linked, name taken then link existing, another host never overwritten, tracking set, failure stops at its step). Web: each step's state in `git-feature.test.tsx`.
- **Ignore block**: keeps user lines and is idempotent.
- **LFS** (built, `git/lfs.rs` unit tests, `git/lfs_tests.rs`, `features/git/tests/git-feature.test.tsx`): pointer format and store, the managed `.gitattributes` block (idempotent, user lines kept, patterns agree with `git check-attr`), threshold from the setting, a file over it committed as a pointer with its object stored, off skips as before, push sends objects first and a second clone gets the real content, a file arriving later is written real, two devices adding a large file each, no `git-lfs` stops the push, a sanitized LFS error line, install once, turning off leaves existing files, history sizes and Restore, no LFS child in status or commit, no LFS work when nothing is large.
- **History** (built, `git/tests.rs`, `features/git/tests/git-history.test.tsx`, `tests/text-diff-view.test.tsx`): list grouping (days, bursts of 15 min per author), labels (device, agent badge and chat title), renames followed, deleted files listed and restored; diff of a version against its parent, against current and between two; rendered diff with properties rows and Source toggle, "Formatting only"; restore as a new commit; the agent Changes card and History tab render through the one diff component; `git:log`/`git:diff`/`git:show` read and `git:restore` write over MCP.
- **Scheduler**: debounce, interval, on close, paused while a merge view is open.
- **No remote**: local-only setup from a plain folder, commits on the cadence, no fetch or push attempted, status Local (not Offline or Error), history and restore work, adding a remote later pushes the existing history, removing it returns to Local.
- **CLI**: headless and through the socket.
- **Agent**: the chat commit message.

## Not in scope

Branches other than the current one, pull requests, submodule editing, a Writer-hosted sync service, encrypting the repository, mobile.
