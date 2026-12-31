---
status: accepted
date: 2026-12-30
decision-makers: Writer maintainers
---

# Make the host feature plan complete: OpenCode, agent, skills, Git and the data features on a server

**Decided in auto mode, review.** The nine decisions below were taken by the lead while the maintainer was away (issue #124: a server and its gateway should run every feature that does not need a window). The points where the code did not allow a decision as it was worded are in [Open points](#open-points); read those first.

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §2.3, §3.2, §4.3, §5.1, §5.2, §5.4, §6.7, §9.2. Amends, and does not replace, [run Writer headless as a self-hosted server with a Matrix gateway and a desktop control channel](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md). Builds the clone engine of [start a workspace from a Git repository](2026-11-24-start-a-workspace-from-a-git-repository.md) for the host only, and keeps [use gix for everything but push and LFS](2026-11-24-use-gix-for-everything-but-push-and-lfs.md) as the direction.

Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`. Line numbers are of 2026-12-30, before the phase's code; the symbol is the reference.

## Context and Problem Statement

`writer serve` starts a feature only when its manifest and its parent's say `host: true` (`HostKind::runs_feature`, `ST/features/host.rs:96`). When server mode merged, that was `code-files` alone, plus the `gateway`, which is off by default. The spec named `agent`, `git`, `skills`, `python` and `opencode` as Phase 1 host features (§2.2) and then recorded the deviation in §2.3: `opencode`, `agent` and `skills` have no `host: true`, `python` is held back by its parent, and `git` "does not run on a host", with an open design point about writing a repository the agent can write too.

The result for a user of a server:

- The gateway can start Claude only. Setup offers no OpenCode, because `runnableBackends` (`F/server/web/lib/host-summary.ts:15`) reads the live features from `host.info`.
- The gateway builds its own agent store (`F/gateway/rust/host_agent.rs:325`), so a chat there has no user skills (`user_skills: None`, `:529`) and none of the agent feature's own tools.
- An agent on the server has no `base:query`, `chart:*`, `dql`, `task:*`, `lint`, `check` or `icon:*`.
- Nothing an agent does there is versioned or reaches another device by Git.

What blocks each feature is one of three things: nothing but a flag (the data features), glue that takes a Tauri `AppHandle` (`opencode`, `agent`, `skills`, `git`), or a trust question (`git`).

**The trust question.** On the image the host runs as uid 1001 and the agent as uid 1000. They share a group, and `packaging/docker/entrypoint.sh` makes the whole of `/data/vault` group-writable at every start. So the agent can write anything in the vault's `.git`, whatever the shell gate says. The code already answers this by refusing: `writable()` (`ST/git/repo.rs:408`) fails every repository write on a host, because "gix writes in `.git` by its path, so a link put there would take the write elsewhere". That elsewhere can be `/data/writer`, which holds the tokens and keys.

## Decision Drivers

- One feature registry, one agent store, one Git engine, one sync cadence (DRY > SOLID > KISS). The host is another `Host`, never another implementation.
- The uid split is the boundary (§5.4). A new host power must not give the agent a path from uid 1000 to what uid 1001 may read or write.
- Autonomous by default: nothing here may add a prompt, or wait on an answer nobody can give.
- Off must degrade: each switch keeps working on a host.
- No new dependency.

## Decision Outcome

### 1. Scope: the whole host feature plan (decided in auto mode, review)

Host-live: `opencode`, `agent`, `skills`, `python`, `git`, `bases`, `charts`, `dataview`, `excalidraw`, `icons`, `lint`, `spellcheck`, `tasks`, beside `code-files` and `gateway`.

Options: **all of them (chosen)**; OpenCode and the agent only (smaller, but each later feature repeats the same work on the same pins); the data features only (no trust question, but the gateway stays Claude-only).

Good: one phase ends the deviation. Bad: four lanes and one security-sensitive one.

`chart:preview`, `chart:export`, `excalidraw:preview` and `excalidraw:export` need a window to draw. They refuse on a host with one sentence, through the command gate `cmd_render::needs_window` (`ST/cli/cmd_render.rs:21`), and stay parked in [`docs/ideas/gateway-attachments.md`](../ideas/gateway-attachments.md).

The foundation step does the Tauri-free data features: flags, `SHIPPED_HOST_PLAN` (`ST/features/host.rs:142`), the one composition `ServeHost::start_features` (`ST/serve/host.rs:137`) and the harness `ST/serve/feature_tests.rs`.

### 2. One agent store (decided in auto mode, review)

`agent` becomes `host: true`. Its `start` builds the one `AgentSessions` of the process on both hosts. The gateway uses that one and builds none.

Options: **the feature owns the store (chosen)**; keep the gateway's store beside it (two stores for one vault: two process limits, two answers to "is a turn running"); a store in `serve/` (core would own what a feature owns on the desktop).

Good: skills, guidance, temp storage and config sync reach host chats through the code the desktop uses. Bad: the gateway now depends on a sibling feature that can be switched off.

**Design.**

| Today                                                                                    | Replaced by                                                                                                                                                        |
| ---------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `WindowSettings` (`F/agent/rust/mod.rs:43`) and `HostSettingsPort` (`host_agent.rs:986`) | one port over `Host::setting(&self, label: &str, key: &str) -> Option<ConfigValue>`                                                                                |
| `FeatureGuidance` (`:57`) and `HostGuidance` (`host_agent.rs:1000`)                      | one port; `features::agent_guidance_host(host: &dyn Host)` (`ST/features/mod.rs:1365`) and `agent_guidance` become one function that asks the runtime for its kind |
| `AppGateData` (`:73`) and `HostGateSource`                                               | one port that picks the `DiskGateSource` by `Host::spawn_identity()`                                                                                               |
| `KeychainApprovals` (`:90`)                                                              | stays desktop glue: it opens a native dialog. `HostApprovals` moves here from the gateway                                                                          |
| `AppDispatch` (`:240` on)                                                                | `Host::app_link_port()`; the desktop answers `None` there and its glue installs `AppDispatch`                                                                      |
| `desktop_chats` (`:227`)                                                                 | `DesktopChats::new` over `Host::ensure_workspace_state` and `Host::app_data_dir`, as `host_agent.rs:325` does                                                      |
| `state_of(app, "agent")` (`:175`)                                                        | `lifecycle::state_of::<AgentSessions>(&features, "agent")`, already behind `features::agent_sessions(&Features)`                                                   |

`start` takes the neutral ports, and then, under `tauri_app`, replaces approvals and the app link. `on_workspace_close` and `on_exit` need only the scope's state.

Hooks on the host: `start`, `on_workspace_close`, `on_exit`. The turn hooks are emitted by the runner and need nothing. Desktop-only: every `agent_*` Tauri command, the dialog, the pane.

The gateway:

- `HostAgent::sessions()` answers `features::agent_sessions`. With the agent off, `/new` and a message answer the existing `AGENT_UNAVAILABLE` line.
- `HostAgent::shutdown()` closes the chats it opened (`opens`) and its note writer. It never calls `kill_all` or `stop` on the store.
- `Feature::chat_sessions` and `control_chat_sessions` move to `agent`. `close_host_chat`, `flush_host_chat` and the note writer stay with the gateway.
- `start_chat` passes the chat's user skills. `user_skills` (`F/agent/rust/commands/session.rs:66`) loses its `AppHandle` and becomes the one function both starts call. On a host the folder of links is made under `Host::skills_bundle_home()`.

**With the gateway off** the store now exists and the chat-note writer does not, because the gateway owns the writer. `control_chat_sessions` then answers a store where it answered none. `ownership.give` (`ST/control/commands.rs:1995`) does not look at the gateway at all: it adopts the note. What `follow.subscribe` and `chat.action` do in that state was not checked. The lane pins all three with the gateway off, and none may start a chat whose turns nobody writes down.

### 3. OpenCode runs on the host (decided in auto mode, review)

`opencode` becomes `host: true`; `spawnsAgentChildren: true` is already there. `Servers<R>` becomes `Servers { host: Arc<dyn Host>, .. }`, with no type parameter. No server process starts until a chat or a model list asks.

Options: **make `Servers` neutral (chosen)**; a second host-side `Servers` (two owners of one process rule); ask the desktop to run it (needs a desktop that is on).

| Today (`F/opencode/rust/`)                          | Replaced by                                                                      |
| --------------------------------------------------- | -------------------------------------------------------------------------------- |
| `servers.rs:52,74` `app`, `app_data_dir()`          | `Host::clone_host()`, `Host::app_data_dir()`                                     |
| `servers.rs:116` `global_nonblank(app, label, key)` | `Host::setting(label, key)` through one shared "text, trimmed, not blank" helper |
| `servers.rs:245,352`, `driver.rs:67` `global_list`  | `Host::setting(label, key)` through the shared list helper                       |
| `servers.rs:251` `app.emit(MODELS_EVENT, ())`       | `Host::emit(MODELS_EVENT, Value::Null)` (a host only logs it)                    |
| `mod.rs:57,100,137,143`                             | `scope.manage`, `lifecycle::state_of::<Servers>`                                 |

The list and text helpers exist twice today (`config::global_*` and `host_list` / `host_string`, `host_agent.rs:911-937`); they become free functions over `&dyn Host` in `features/host.rs`.

Hooks on the host: `start`, `on_workspace_close`, `on_exit`. Desktop-only: the `opencode_*` commands. The host's model list for the gateway goes through the backend, as today.

**Its files must move.** `make` (`servers.rs`) writes the config, the config home and the shell wrapper to `<data dir>/opencode`, as 0600 and 0700 files. On the image the `opencode` process is another user and can read none of them. `/data/agents/opencode` is the agent's own 0700 folder, which the host cannot enter. Options:

- **A host-owned folder the agent may read (chosen):** `SpawnIdentity` gains `shared_dir` (`/data/agents/shared`, `writer-host:writer-agent`, 0750; files 0640, the wrapper 0750). The skills folder is the precedent. The agent can read Writer's rules for it and cannot change them, which is stronger than the desktop.
- Write them as the agent, in its own folder: the agent could then change its own deny rules.
- Make the data dir readable: gives up the boundary.

The model must be checked on the image: the fallback that starts OpenCode with an empty config home (`GlobalConfig::SkippedMcpPolicy`) hands it a folder it cannot write.

### 4. The host writes Git, in a repository of its own (decided in auto mode, review)

As decided: the desktop's engine and rule. gix in the host process for what the desktop uses it for; the system `git` child only where the desktop uses it, always under `guard.rs`; the host's uid, never the agent's; the repository's config is untrusted; the agent stays denied from `.git`; commits carry the host's own `Writer-Device:` trailer.

**What the code adds to that.** The vault's own `.git` cannot be written safely by the host (see the trust question above), and no check before the write closes the race. So the host's repository is **not in the vault**:

- The git dir is `<data dir>/git/<vault id>/.git`, 0700 `writer-host`, with `core.worktree` set to the vault and `core.bare = false`. `<vault id>` is `agent::pending_delete::vault_id`.
- The device-local state (`state.json`, `conflicts.json`, `sync-state.json`, `plugin-scan.json`) sits beside it, not in `.writer/git`. Today the agent could clear a pause, or change which host the token goes to, by editing `state.json`.
- The vault's `.git`, when there is one, is read as data and never written.

Options:

| Option                                             | Good                                                                                                                                                    | Bad                                                                                                               |
| -------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| **A private repository over the vault (chosen)**   | The agent has no path to it. Its config is Writer's own, so it holds no foreign program. The existing refusals fall away for a reason, not by exception | `git log` in the agent's shell finds no repository in a server-made vault. A mounted clone has two histories (6b) |
| The vault's `.git`, with ownership and link checks | One history                                                                                                                                             | A race; `entrypoint.sh` re-opens it at every start; a mounted `.git` may belong to uid 1000, which is the agent   |
| Run Git as the agent's uid                         | One history, no escalation                                                                                                                              | The token is then readable by the agent; contradicts decision 5                                                   |
| Report only                                        | No risk                                                                                                                                                 | Nothing is versioned, which is the point of the phase                                                             |

**One seam, `git::location`.** `Location { git_dir, local_dir }` for a root. On the desktop it is `<root>/.git` and `<root>/.writer/git`. A host registers its data dir once, before a vault opens, as `agent::vault_identity::use_data_dir` does (`ST/agent/vault_identity.rs:255`). Users of the seam: `Repo::open`, `Repo::init`, `open_gix`, `plain_repository`, the info/attributes read (`ST/git/repo.rs`), `operation`, `is_set_up`, `write_local`, `read_local`, `remove_local` (`ST/git/mod.rs`), and through them the control command `vault.info`, which calls `git::status(root)` itself. `writable()` then means "the git dir is the host's own" and still fails for any other.

`open_options()` on a host keeps `Options::isolated()` (no system or user config) and drops the `of_the_machine` filter for the private repository only. gix reads `core.worktree` only from a section that passes the filter and lies in that git dir (`is_eligible_worktree_config_section`, gix 0.91), so with today's filter it would be ignored. This was read in gix's source and not run: **the first step of the lane is a test** that opens, reads the status, commits and checks out with an outside git dir while another `.git` is in the vault. If it fails, the fallback is report only, and the lead decides again.

**Who runs what, as whom.**

| Step                                                   | Runs in                                         | uid                                                    | Config it obeys                       |
| ------------------------------------------------------ | ----------------------------------------------- | ------------------------------------------------------ | ------------------------------------- |
| Init, status, commit, replay, history, checkout        | gix, in `writer serve`                          | 1001                                                   | the private repository's              |
| `fetch`, `push`, `ls-remote`, `git lfs push` / `fetch` | system `git`                                    | 1001, no agent identity (`spawnsAgentChildren: false`) | the private repository's, pins on top |
| Credential helper                                      | `writer`, started by that git child             | 1001                                                   | none                                  |
| Files read from and written to the vault               | `open_folder` and `vault_ops`, no link followed | 1001                                                   | -                                     |
| The agent's own `git`                                  | its shell                                       | 1000                                                   | the vault's; `.git` writes denied     |

**The host's `Exec` is always hardened.** Today `run_git` hardens a call only when it carries a credential helper to an https remote, and otherwise runs Git "with the user's own setup" (`ST/git/transport.rs:405-437`). There is no user on a host. A host `Exec` applies `guard::scrub`, the pins and `GIT_ALLOW_PROTOCOL=https` to every call and runs `refusal_from` before every network call, helper or not. It passes `GIT_DIR` and `GIT_WORK_TREE` after the scrub.

Refused config, unchanged: from any scope `hook.*.command`, `protocol.*`, `remote.*.vcs`, `lfs.customtransfer.*`, `lfs.standalonetransferagent`, `lfs.extension.*`, `url.*.insteadOf` to a helper; from the repository `http.*proxy`, `sslVerify=false`, `sslCAInfo`, `sslCAPath`, `curloptResolve`, `sslBackend`, `remote.*.proxy`, `credential.*.helper`.

Not on a host: signing (no config names a signer, so commits are unsigned; a remote that demands signatures is reported by the existing `SignatureRequired` kind), and `git lfs install` (it writes hooks and filters for a user's own Git; Writer writes pointers itself). `git.lfs` stays off by default.

The deny vectors for `.git` in `apps/desktop/shared/shell-gate-vectors.json` and `VAULT_CONFIG_DENY` stay: they protect the user's own clone.

**An identity for the commits.** Without `user.name` and `user.email` the engine commits nothing, and a container has neither. Setup sends the name and email Git uses on the desktop; the host stores them in the private repository's config. Options: **forward the desktop's (chosen)**: the history reads as the user's, and the trailer says which device. A made-up `writer@host` identity: a forge then shows a stranger. Ask in the dialog: one more field for something Writer knows. A desktop with no identity sends none, and the host reports `identityError`.

**Design of the glue (`F/git/rust/`).**

| Today                                                        | Replaced by                                                                                               |
| ------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------- |
| `config_of` (`runtime.rs:555`)                               | `Host::setting(label, key)`                                                                               |
| `vaults` (`:565`), `exec_of` (`sync.rs:75`)                  | `lifecycle::state_of::<Vaults>`, `lifecycle::scope_of`                                                    |
| `emit_applying` (`:51`), `announce_changed` (`:574`)         | `Host::emit_to(label, event, payload)`                                                                    |
| `sync_ignore_lines` (`:824`)                                 | `Host::points()`                                                                                          |
| `stamp_switch_changed(app, label)` (`:870`, `mod.rs:132` on) | `commands::index::stamp_switch_changed_in(&registry, label)` over `Host::index_registry()`; already there |
| `helper_for` (`sync.rs:63`)                                  | `Host::secrets()` with `features::secrets::keys_set_in`                                                   |
| `status_of` (`commands.rs:210`)                              | the same function over `&dyn Host`, used by the desktop command and by `git.status`                       |
| `in_window` (`ipc.rs:103`)                                   | on a host, `sync::run(.., Mode::Manual)` and the runtime's resolve, called directly                       |

Hooks on the host: `start`, `on_workspace_open`, `on_workspace_close` (its flush), `on_exit`, and the points `agent.turn-started`, `agent.turn-finished`, `agent.turn-baseline`. Desktop-only: the `git_*` commands, sign-in through a forge CLI, installing Git.

`git` tools served to a chat run in the host process and work. `writer git:*` typed in the agent's shell is a uid 1000 process that cannot read the repository: a command gate answers "use Writer's tools for this". The gate is not applied to the in-app route.

### 5. The token goes in as a declared secret (decided in auto mode, review)

The desktop sends an HTTPS token with the existing `secrets.put` as `features.git.token`. The host keeps it in its secret store and reads it when Git asks.

Options: **the declared secret (chosen)**; a second store under `credentials.*` (two places for one secret, and `git` already declares it); the token in the setup command's arguments (one more shape that carries a secret).

How it reaches the child: `vouch::Ports { secrets, procs }` takes a `Secrets` implementation that reads `Host::secrets()` with `features::secrets::secret_with` at the moment of the question. Git's helper asks over a socket in a 0700 folder with a nonce, both only in that one child's environment. The token is never in a file but the store, never in argv, never in Git's environment.

It is sent only to the host it was given for: `token_host`, now in the private state, set by `git.setup`.

`secrets.put` accepts a name the host declared (or one an agent asked for or was granted), and `writer serve` takes the declared list once, at startup (`ST/serve/cli.rs:551`). It is read at each call instead, so a feature switched on later works.

**Follow-up, not in this phase: a deploy key made on the host.** The image has no SSH client and no `ssh-keygen` (`packaging/docker/Dockerfile`), and gix has no SSH transport without a program. So neither making nor using a key works from what is there; it needs a package in the image. Whether the crate that makes the control channel's TLS key could write an OpenSSH key was not checked.

Forge CLIs on the host are out of scope.

### 6. Where the vault comes from (decided in auto mode, review)

**(a) A URL at setup is cloned by the host** into an empty vault. The clone engine was designed in 2026-11-24 and never built. It is: init the private repository, set the remote, ask the default branch (`git ls-remote --symref origin HEAD`), name the branch, and let the existing sync adopt the remote's history, which it does for a branch with no commit yet. Files are written through `vault_ops`, so the index sees them. "Empty" means no file but Writer's own `.gitignore` and `.writer/`. A failure removes the private repository and leaves the vault as it was.

A vault that already has notes takes a URL by the desktop's own rule for linking a remote; there is no second one.

**(b) A mounted folder that is a clone** shows its remote and state. The host reads `HEAD`, the branch's commit and `origin` from its `.git` as data (no includes, no link followed) and offers the URL in the dialog. It is only a suggestion, because the agent can write that file. When the user confirms, the private repository fetches it and starts at the clone's own commit, if the remote has that commit. If not: "This folder has versions that were never pushed. Push them first." It never starts at the remote's newest commit over an older folder: the first commit would then undo what others pushed. A clone with no `origin` takes a URL the same way.

Until it is linked, a folder with its own `.git` gets no automatic private history. Its `git.status` reports what was found.

**No remote** is local history only, and the dialog says so once: "Without a remote, versions stay on this server."

Options for (b): **a private repository started at the clone's commit (chosen, last step of the lane, can be cut)**; show the state and write nothing (cheaper, and no second history, but turns are then not committed there); take over the clone's `.git` (rejected in decision 4).

**Setup flow.** After pairing and before the agents: `secrets.put` when a token was given, then `git.setup` **always**, because it also carries the name and email without which a local-only server never commits; with a URL, poll `git.status` until the clone ends. A server set up before this phase never ran that step: its row in Settings gets the same fields under "Git…", and saving them calls the same command. Until then its status says `identityError`. The dialog's vault step gets "Git remote" (blank: none) and "Access token". The token field offers the token Writer has when it was saved for that same host. Nothing is sent without that field. A failed clone keeps the server and shows the line with Retry.

**Control commands** (in `TABLE`, `ST/control/commands.rs:268`, 27 rows today; answered by the feature through `Feature::control_call`, like `gateway.*`):

| Command                          | Arguments                                | Answer                                                                                                                                                                                            |
| -------------------------------- | ---------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `git.status`                     | none                                     | `HostGitStatus`: remote as `host/owner/repo`, branch, ahead, behind, last sync, `cloning` / `syncing`, one error line, number of conflicts, `identityError`, what a mounted clone was found to be |
| `git.setup`                      | `url?`, `name?`, `email?`, `tokenForUrl` | the status at once; the clone runs in the feature's scope                                                                                                                                         |
| `git.sync`                       | none                                     | the status; the sync runs in the scope                                                                                                                                                            |
| `git.remote.remove`              | none                                     | the status                                                                                                                                                                                        |
| `secrets.put` / `secrets.delete` | existing                                 | -                                                                                                                                                                                                 |

The names follow the desktop's own commands (`git_status`, `git_setup`, `git_remote_remove`). A call has 10 seconds, a clone may take minutes: so `git.setup` starts and does not wait. `vault.info` stays the neutral row (name, branch, remote set, dirty), and answers with the feature off. `git.status` carries no file path.

**URLs a host accepts: `https://` only.** `check_url` (`transport.rs:1213`) also takes `ssh`, `git`, `file`, scp-like names and absolute paths, which is right on a desktop. The host has its own narrower check on top: https, a host name, no user or password, no control character, no leading `-`. `ext::` and every other helper are refused by it and again by `GIT_ALLOW_PROTOCOL=https`. `file` and paths would read the server's own disk. Tests need a local bare repository: a test-only allowance in the `Exec`, never a setting.

### 7. When it pushes (decided in auto mode, review)

The desktop's cadence, unchanged: `git.commit-after`, `git.sync-interval`, a commit per agent turn. Options: **no second rule (chosen)**; push after every turn (fresher, one more timing rule to keep in step). A turn reaches other devices within the sync interval, 5 minutes by default.

### 8. Conflicts and failed logins (decided in auto mode, review)

The host merges as a desktop does. What it cannot settle is said in three places: `git.status` (the server's row on the desktop), one log line, one line in each paired user's control room.

- `git` owns a new point, `git.sync-attention` (`Point<SyncAttention>` in `ST/git/api.rs`, beside `IGNORE_LINES`): `SyncAttention { root, state }` with `Conflicts { count }`, `NeedsLogin` or `Clear`. The gateway extends it and queues a line for its worker. `git` does not know the gateway, and the gateway knows only the point.
- Told once per state. `ToldOnce` (`ST/told_once.rs`) keys on a path: the vault's root for each kind, `over` when the state clears. It does not speak again when a second file joins an open conflict; the count in `git.status` does. After a restart it speaks once more.
- The lines: "2 notes have conflicts. Resolve them in Writer." and "Git needs a new token. Set it in Writer." No path, no URL, no title.
- A 401 or no token is a failure kind the engine has (`Kind::Auth`). `GIT_TERMINAL_PROMPT=0` and no askpass mean Git cannot ask; every call has a deadline.

Options: **a point (chosen)**; the gateway polls the status (a second timer); `git` calls the gateway (a feature naming another).

### 9. No new dependency (decided in auto mode, review)

Tests use a bare local repository as the remote, fake CLIs and the real `ServeHost` (`Served`, `ST/serve/feature_tests.rs`).

### `skills` and `python` on the host

They follow from decision 2; two consequences needed a choice.

`skills` becomes `host: true`:

| Today (`F/skills/rust/`)                                                         | Replaced by                                          |
| -------------------------------------------------------------------------------- | ---------------------------------------------------- |
| `app.manage(trust::Jobs)`, `app.manage(claude_folder::Queue)` (`mod.rs:224,274`) | `scope.manage` and `lifecycle::state_of`             |
| `AppSecrets`, `AppAllow` (`secrets.rs:34,47`) over an `AppHandle`                | the same over `Arc<dyn Host>` and `Host::secrets()`  |
| `drop_chat_allowances` (`secrets.rs:142`)                                        | `features::agent_sessions(&features)`                |
| `AppState::get_or_create` (`mod.rs:224` on), `open_roots` (`:205`)               | `Host::ensure_workspace_state`, `Host::open_windows` |

Hooks on the host: `start`, `on_workspace_open`, `stop`. Desktop-only: the `skills_*` commands and the settings page.

**Skill calls that need a card are refused at once on a host (decided in auto mode, review).** `skills:write` and `skills:run` wait for a review card, and nobody can answer one there: the gateway maps no review and the answer is a Tauri command. The agent is told: "This needs the user's approval on a card, which a Writer server cannot show: don't retry." What needs no card still works: a skill that is on and has no secrets, and creating one with `agent.skills.auto-create` set to automatic. Options: **refuse (chosen)**; wait (the call hangs for the card's whole time, then says "waiting" for ever); run without asking (removes an approval). Cards in a Matrix room are a later phase.

The user-skills folder is made with the bundle's modes (0755, 0644): under the container's umask it would be writable by the agent.

`python` needs no flag. A run that needs approval (online, or with secrets) is refused like a skill card (decided in auto mode, review): see Open point 7.

Two of its assumptions look wrong on the image, read in the source and **not verified**. Its run folders are 0700 under the data dir (`ST/pysandbox/stage.rs:229`), which the sandbox's uid cannot enter; and `layer_of` (`ST/pysandbox/app_run.rs:235`) builds its engine without the identity the run uses. `shared_dir` alone does not settle the first: the sandbox must also write its `tmp/` and its layer, and use the dependency environments. So the lane starts with a Linux test of an offline run under the agent's uid and chooses the folders and modes from what fails.

### The `Host` port

**No new method is needed.** The four features are covered by what the trait has (`ST/features/host.rs`); both `TauriHost` and `ServeHost` implement each, except where noted.

| Method                                                                         | Line | Used by                                    |
| ------------------------------------------------------------------------------ | ---- | ------------------------------------------ |
| `fn app_data_dir(&self) -> Option<PathBuf>`                                    | 159  | all four                                   |
| `fn setting(&self, label: &str, key: &str) -> Option<ConfigValue>`             | 167  | `agent`, `opencode`, `git`                 |
| `fn open_windows(&self) -> Vec<(String, PathBuf)>`                             | 179  | `skills`                                   |
| `fn emit_to(&self, label: &str, event: &str, payload: serde_json::Value)`      | 181  | `git`                                      |
| `fn emit(&self, event: &str, payload: serde_json::Value)`                      | 183  | `opencode`                                 |
| `fn points(&self) -> Option<Points>`                                           | 185  | all four                                   |
| `fn features(&self) -> Option<Arc<Features>>`                                  | 191  | all four                                   |
| `fn secrets(&self) -> Option<&PluginSecrets>`                                  | 194  | `agent`, `skills`, `git`                   |
| `fn skills_bundle_home(&self) -> Option<PathBuf>`                              | 199  | `agent`, `skills`                          |
| `fn spawn_identity(&self) -> Option<SpawnIdentity>`                            | 205  | `agent`, `opencode`; `None` on the desktop |
| `fn clone_host(&self) -> Arc<dyn Host>`                                        | 209  | all four                                   |
| `fn ensure_workspace_state(&self, label: &str) -> Option<Arc<WorkspaceState>>` | 217  | `agent`, `skills`                          |
| `fn index_registry(&self) -> Option<IndexRegistry>`                            | 222  | `git`                                      |
| `fn app_link_port(&self) -> Option<Arc<dyn AppLinkPort>>`                      | 266  | `agent`; `None` on the desktop             |

What changes around it:

| Change                                                                                       | Who                                    |
| -------------------------------------------------------------------------------------------- | -------------------------------------- |
| `SpawnIdentity.shared_dir: PathBuf`, created by `entrypoint.sh` and by the host when missing | host only; the desktop has no identity |
| `host_text`, `host_list`, `host_number` over `(&dyn Host, label, key)` in `features/host.rs` | both, one implementation               |
| `ControlHost::declared_host_secrets()` computed at each call                                 | host                                   |
| `git::location::use_data_dir(&Path)`, called by `run_host`                                   | host; the desktop never calls it       |

`Host::emit_to` only logs on a host, so the desktop asks `git.status`; it is not told of a change. A pushed event is a later addition if polling proves poor.

## Considered Options

Each decision above lists its own. The choices that shape the phase:

1. **Every feature that needs no window, on one agent store, with a host-private Git repository (chosen).**
2. The same, with Git report-only on a host.
3. The same, writing the vault's own `.git` behind checks.
4. OpenCode only, with the gateway's own store kept.

## Pros and Cons of the Options

- **1.** Good, because it ends the deviation and gives the agent no path to the host's files. Bad, because of a second history on mounted clones and a gix setup that must be proven first.
- **2.** Good, because no trust question is left. Bad, because turns on a server never reach another device.
- **3.** Good, because there is one history. Bad, because the race stays and its prize is the host's keys.
- **4.** Good, because it is small. Bad, because two stores answer one question and every later feature pays again.

## Security analysis

| Threat                                                                   | Answer                                                                                                                                                                                                                               |
| ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| The agent is unattended and can write every note                         | Accepted, as on a desktop in auto mode. New: what it writes is pushed. Every turn is its own commit with the device named, so it can be read and reverted. The plugin-settings scan that holds back files with tokens runs as before |
| It links `.git` or a file in it to `/data/writer`                        | The host never writes the vault's `.git`; what it reads there is data, with no link followed                                                                                                                                         |
| It swaps a note or a folder for a link while the host reads or writes it | `open_folder`: each step from the root without following a link                                                                                                                                                                      |
| It plants a hook, filter, signer, proxy or remote helper in the config   | That config is not the one Git runs with. `.gitattributes` can name a filter, and no filter is defined. `.lfsconfig` is outranked by `-c lfs.url`                                                                                    |
| It rewrites `origin` or `state.json` to send the token elsewhere         | Both are private. In (b) the URL is shown to the user before it is used                                                                                                                                                              |
| It moves a mounted clone's `HEAD` before linking                         | The host starts from an older commit the remote has; the difference becomes one visible commit                                                                                                                                       |
| It reads the token                                                       | It is in a 0700 folder of another uid; the helper answers only descendants of the one git child                                                                                                                                      |
| It changes OpenCode's rules or its own skills                            | `shared_dir` and `skills` are not writable by it                                                                                                                                                                                     |
| A malicious remote                                                       | Trees are applied through the sync's own checks (`.git` in any spelling, device-local state, paths through links are refused) and `vault_ops`                                                                                        |
| The clone URL                                                            | https only, checked before anything is stored; never logged; errors go through `sanitize` and show `display_url`                                                                                                                     |

Left as it is: the agent's own provider login is readable by the agent (§5.4), and a user who pairs a device can set the remote.

## Consequences

- Good: a server does what a desktop does without a window, through the same code. One agent store, one engine, one cadence.
- Good: the host's Git trusts less than the desktop's does today.
- Bad: on a server-made vault the agent's shell sees no repository.
- Bad: a mounted clone that a desktop also uses has two histories of one folder, each committing the other's edits. They meet at the remote, where equal changes settle.
- Bad: removing the data volume removes the private history. What was pushed is safe; the vault volume alone is not a repository.
- Neutral: `SPECs/server-mode-spec.md` §2.3, §3.2 and §5.4 say the opposite today and are changed by the lanes that make it untrue.

## Open points

1. **Decision 4 cannot be done in the vault's own `.git`.** The code refuses it on purpose, and it is right. The private repository is this ADR's answer, not the lead's words. It rests on gix behaviour read in source only; step 0 of lane D proves it or stops the lane.
2. **Mounted clones (6b) cost a second history.** Status only is the cheaper answer. It is the last step of the lane so that it can be cut without touching the rest.
3. **"gix for fetch" is not true today.** `Transport::fetch` (`transport.rs:1123`) is the system `git`. This phase does not change that: ADR 2026-11-24 plans it for both hosts.
4. **Nobody had decided whose name is on the commits.** Decision 4 forwards the desktop's name and email. A server from before this phase has none until the user saves its Git fields once.
5. **Skill cards** are refused on a host, so a skill with secrets does not run from Matrix.
6. **OpenCode's empty config home** may need to be writable by it. To be seen on the image.
7. **An online or secret-using Python run cannot be approved from Matrix.** Its card (`AgentEvent::SecretRunRequest`) is not mapped by `notification_from_event` (`F/gateway/rust/core/agent.rs:109`), and its answer is a Tauri command. It is refused on a host like a skill card, so the scope of issue #124 stops short of runs that need approval. Offline runs work. The next phase is one card in the room for both.

## Implementation Plan

- **Affected paths**: per lane below.
- **Dependencies**: none added.

Order: foundation (running) → **S**, a small seam step that can be folded into it → **B**, **C**, **D** in parallel → **D2**, the notice, after C and D → **E** after D.

Shared by all lanes, one line each, merged by the lead: `SHIPPED_HOST_PLAN`; `ST/cli/mcp.rs` (the list of tools gone on a host, and the pinned `git:log` sentence, which move to a fixture feature when `git` lands); `lifecycle_tests.rs` (`python` is not started; the spawn-identity set). `ST/serve/feature_tests.rs` gets one new test file per lane beside it, not more tests inside it.

**S. Seams.** Owns `ST/features/host.rs` (the setting helpers), `ST/spawn_identity.rs` (`shared_dir`), `packaging/docker/entrypoint.sh`. No behaviour changes.

**B. OpenCode.** Owns `F/opencode/rust/{servers,driver,mod,server}.rs`, `F/opencode/feature.json`, its tests. `commands.rs` changes only where it names `Servers<R>`. After S. Independent of C: it answers `agent.backends`, which the gateway's store asks today.

**C. Agent, skills, python.** Owns `F/agent/rust/**`, `F/agent/feature.json`, `F/skills/rust/**`, `F/skills/feature.json`, `F/gateway/rust/host_agent.rs` and the session lines of `F/gateway/rust/mod.rs`, `ST/managed_skills/user_dir.rs`, `ST/pysandbox/{app_run,engine,stage}.rs`. After S. Order inside: the ports, `agent` live, the gateway on the shared store, then `skills`, then `python`.

**D. Git.** Owns `ST/git/**`, `F/git/rust/**`, `F/git/feature.json`, `ST/serve/cli.rs` (the location), and `declared_host_secrets` in `ST/control/commands.rs`, a file that passes to E afterwards. Order inside: step 0 the gix test; the location; the host `Exec`; the glue; the token; turn commits; the sync, which emits `git.sync-attention`; the clone; `git.setup`, `git.status`, `git.sync`, `git.remote.remove` as `control_call` in the feature; mounted clones last.

**D2. The notice.** Owns `F/gateway/feature.json` (`extends`, `offNotes`), the subscription in `F/gateway/rust/mod.rs`, and one public method in `F/gateway/rust/core/engine.rs` over the private `queue_deliver` (`:1411`). Not parallel with C, which edits the same `mod.rs`.

**E. Setup.** Owns the four rows in `ST/control/commands.rs`, `F/server/rust/**`, `F/server/web/**`. After D, whose `HostGitStatus` it shows. The type is defined once in Rust and exported. Covers new servers and the "Git…" fields of existing ones.

Each lane updates the spec sections it makes untrue. The lead writes `CHANGELOG.md` and the ADR index.

- **Patterns to follow:** `ServeHost::start_features`; `Served`; the control rows of `gateway.*`; `bundle_dir.rs` for modes; `points::extend` with a weak reference.
- **Patterns to avoid:** `if host { .. } else { .. }` inside a feature where a port answers; a second `Exec` type; a feature naming another; a path check followed by a use.

### Verification

Through the real `ServeHost`:

- [ ] **All:** `host.info.features` equals `SHIPPED_HOST_PLAN`; each switch, off and on again, works on a running host.
- [ ] **B:** no process before the first question; a chat and a model list start one with a fake `opencode`; its config and wrapper are readable and not writable by the child's uid (Linux); closing the vault and the exit end it.
- [ ] **C:** `features::agent_sessions` and the gateway's store are one `Arc`; a gateway restart leaves another chat alive; with the agent off a message gets the "agent is off" line; `ownership.give`, `follow.subscribe` and `chat.action` with the gateway off; the argv of a fake Claude has the bundle, the user skills and the guidance; a skill call and a Python run that need a card are refused within a second; an offline `run_python` runs.
- [ ] **D:** step 0; a turn of a fake agent becomes one commit with the host's trailer, in the private repository, and reaches a bare remote; the vault's `.git` is byte for byte unchanged; with `.git`, `.git/objects`, `.writer/git` or a note replaced by a link, no file outside the vault is read or written; each refused config key refuses; a sentinel token is in no file but the store, no argv, no environment of `git`, no log; 401, no token and an unreachable remote each end in time with one line; a conflict speaks once and again after it was cleared (the room's line: D2); `secrets.put` works for a feature switched on after the start; every URL form but https is refused.
- [ ] **D, clone:** an empty vault gets the remote's files and the index lists them; a default branch that is not `main`; an empty remote; a failure leaves the vault empty; a mounted clone starts at its own commit, and refuses when that was never pushed.
- [ ] **E:** the dialog with no URL (the first version is still saved, with the desktop's name), a URL, a URL and a token, a failed clone with Retry; the row shows remote, last sync and conflicts; the token is in no error, no log and no stored record.

Only a real server proves (the maintainer's checks):

- [ ] OpenCode installs, logs in, lists models and answers from Matrix on the image.
- [ ] A private https repository: clone at setup, a turn from Matrix, the commit on the forge and on the desktop.
- [ ] `run_python` and a skill script on the image, as uid 1000.
- [ ] A mounted folder that a desktop also uses, for a day.
- [ ] A revoked token: the line in the control room, then a new token from the desktop.

## More Information

- **2026-12-31.** What rests on two users no longer holds: Python refused on the image and OpenCode without chat-bound tools ([all of Writer's tools](2026-12-31-give-every-agent-on-a-server-all-of-writers-tools-over-the-desktops-own-route.md)), cards refused ([cards in the room and on the desktop](2026-12-31-show-a-server-chats-cards-in-its-matrix-room-and-on-the-desktop-that-follows-it.md)), and the private repository as something the agent cannot change ([one user under s6-overlay](2026-12-31-run-the-server-image-under-s6-overlay-with-one-user.md), section 5). The repository stays outside the vault.
- Evidence with file and line: [`.agents/skills/writer-server-mode-campaign/references/host-capability-parity.md`](../../.agents/skills/writer-server-mode-campaign/references/host-capability-parity.md).
- Issue #124. Onboarding is issue #125 and not in this phase.
- Nothing here was built or run: it was written from the code.

## Addendum 2026-12-30: lead rulings on the inventory's open points (decided in auto mode, review)

1. **The host-private repository is accepted** (`<data dir>/git/<vault id>/.git`, the vault as its work tree) for a vault the server cloned or made. An agent's shell sees no repository in such a vault. Lane D's first step is the test that proves it in gix, or the lane stops and reports only.
2. **A mounted folder that is already a clone is status only in this phase**: its remote and state are shown, the host does not commit or sync it and says so once. Giving it a second, host-private history is cut from lane D.
3. **Calls that need a card no room can show are refused at once** on a host (skill reviews, a secret-using or online Python run), with one terse line. Showing those cards in a Matrix room is a follow-up.
4. **A deploy key stays a follow-up**: the image has no SSH client, which is a new package for the maintainer to approve.
5. **An agent child's `writer` must read the host's switches and settings** on the shell route (found by the foundation step: it resolves its data folder from its own home today). Lane C closes this through the host, never by copying secrets.

## Addendum 2, 2026-12-30: rulings after the blind review of the foundation and of this ADR (decided in auto mode, review)

Where this addendum and the body disagree, the addendum holds.

1. **An agent child reads the host's switches and settings from a snapshot the host publishes.** The child's `writer` (the shell route, and OpenCode's `writer mcp`) found its data folder from its own environment, so the owner's switches and settings were defaults there. The host writes a non-secret, read-only snapshot of the host plan's settings and switches into `shared_dir` and rewrites it on every change; the variable that names it is set where `WRITER_HOST` is set. When that variable is set the snapshot overrides anything in the child's own, agent-writable, config folder, and a snapshot that cannot be read refuses the command: it never falls back to "on". The snapshot is a published view; the host's settings stay the one source. Built in lane S.
2. **OpenCode's chat-bound Writer tools are not offered on a host in this phase** (`run_python`, secrets, `temp_*`, skills: the tools that need the running app behind them). `serve` opens no socket an agent child can reach, and one that the agent's uid can reach is a new trust boundary this phase does not open. They are absent from OpenCode's tool list on a host and a call answers with one line. Claude is not affected: its tools run in-band. An agent-reachable host socket with the chat keys is a follow-up for the maintainer. Lane B verifies one plain tool, one switched-off tool and one chat-bound tool.
3. **Turning the gateway off closes only the gateway's own chats.** `kill_window` and `shutdown` of the gateway's `HostAgent` must not end other chats of the shared store (every host chat has the label `serve`). Order: close its own chats, let their last events reach the note writer, flush, drop. On exit the gateway stops before the agent.
4. **No chat starts on a host without a note writer.** The preferred shape is that the note writer moves with the store into the `agent` feature's host assembly, so chats are written with the gateway off; if that is not contained, `control_chat_sessions` answers a store only while a writer exists and otherwise gives today's refusal.
5. **Python on the image refuses when its run folders cannot be reached by the agent's uid.** Run folders and chat temp storage under the 0700 data dir are not usable by uid 1000; lane C either places them where the spawn identity says the agent may write, owned and moded explicitly, or `python` refuses on that host with one line. No silent degradation.
6. **Private or mounted is decided once, at setup, and kept in the host's private state.** It is never re-read from `<vault>/.git`, which the agent can create or remove. A vault with a `.git` entry at setup is a mounted clone (status only); anything else is private, with or without a remote. This supersedes decision 6(b), "mounted clones last" in lane D, the "D, clone" verification line and the moved-`HEAD` security row.
7. **"Set up" on a host means the private repository exists**, not Writer's block in the vault's `.gitignore`, which the agent can edit. The host re-ensures its block before a commit and reports a missing block or an ignore rule that hides everything in `git.status`.
8. **`git::location` is the only place that spells the git dir**, pinned by a source scan, with `in_parent_repo` and the nested-repository check as the two named exceptions.
9. **One launcher-folder helper for a host** (OpenCode's `cli_launcher::shared_dir` is unreadable to the agent; the gateway uses `identity.bin_dir`). **A bare host has no `SpawnIdentity`**: `shared_dir` and the skills bundle home are in its data dir there, since the uid is the same.
10. **Changing a switch or a setting on a server from the desktop is not in this phase.** No control command writes one today; the owner edits the server's config and restarts. The refusal text on a host must not point to a Settings page that does not exist. A typed `settings.get` / `settings.set` over the host plan's schema is a follow-up.

## Addendum 3, 2026-12-30: the maintainer's ruling on the review list

The maintainer, 2026-12-30, on the decisions above that traded capability for a narrower trust boundary: "Let's focus on UX for those, it's okay the gateway gets the same access to data as would the desktop client." This is the maintainer's decision, not an auto-mode one. It overrides addendum 1 item 3 and addendum 2 items 2 and 10:

1. **OpenCode on a server gets the chat-bound Writer tools** (`run_python`, secrets, `temp_*`, skills), as on the desktop. The host serves its tool channel to its agent children with the chat keys the desktop already uses, and `cli::mcp::cut_off` goes away once that channel is live. What stays is the boundary around the host's own secrets and keys (the 0700 data dir, the spawn identity): the ruling is about access to the vault's data and Writer's tools, not about the host's credentials.
2. **Cards are shown in the room.** A skill create or update review, a skill run, a secret-using or online Python run are asked in the Matrix room with the approval gesture the gateway already uses for commands, and the answer is the result of the same call (`.agents/skills/writer-cards/SKILL.md`). Nothing that has a card on the desktop is refused on a server for lack of one.
3. **A server's feature switches and settings are changed from the desktop**: typed `settings.get` / `settings.set` control commands over the host plan's schema, and a place for them in the server's row.

4. **Every host feature is on, on a server.** The maintainer, 2026-12-30: "For the gateway side, consider that all features are enabled, no reason to have gating on them for now." A server runs every feature of the host plan; nothing is built in this phase to switch one off from the desktop, and item 3 shrinks to settings (no switches UI). The switch itself (`features.<id>.enabled`) keeps working where it is set by hand, and a feature that fails still stops alone.
5. **The server image carries `uv`**, taken from uv's own published image, and a current Python installed through it. The maintainer, 2026-12-30: "we need to be sure the docker image of the gateway contains UV using the UV provided docker images as source for getting the right binaries and always keeping up to date to latest version of python." This is the maintainer's approval of that addition to the image.

Lanes: G (cards in the room, after lane C), H (the tool channel for agent children, after lane B), and lane E grows the settings commands and their UI. A deploy key (a new package in the image) and what a mounted clone does (addendum 2 item 6) are asked of the maintainer separately.
