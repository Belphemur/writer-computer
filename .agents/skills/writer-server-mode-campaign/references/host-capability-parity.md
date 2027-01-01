# Host capability parity (Phase 12, issue #124)

> Phase 12's reference. Its two users (uid 1001 and 1000), the group of the vault and `entrypoint.sh` went in phase 15: `phase-15-server-parity.md`, spec §5.1 and §5.4.

Evidence for the phase that makes `writer serve` run the features the desktop runs. The decisions
and the lanes are in the ADR
`docs/decisions/2026-12-30-make-the-host-feature-plan-complete-opencode-agent-skills-git-and-the-data-features-on-a-server.md`;
this file holds what the code looked like and what to check at merge.

Line numbers were read on 2026-12-30 in the phase's worktree (base `67d345f4` plus the foundation
step's uncommitted edits). They drift: search the symbol, use the number as a hint. "Not verified"
means read in the source and never run. Paths are repo-relative: `ST/` is
`apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`.

## What landed (2026-12-30), read this before the evidence below

The sections below describe the code before the lanes; where they disagree with this list, this
list is the state of the phase branch at its merge.

- **Host plan:** `SHIPPED_HOST_PLAN` (`ST/features/host.rs`) holds agent, bases, charts, code-files,
  dataview, excalidraw, git, icons, lint, opencode, python, skills, spellcheck, tasks. The real-host
  test fixture is `Served` in `ST/serve/feature_tests.rs` (`Served::new/over/at`, `Served::control`,
  `chat_gate`); it owns process-wide test state, so host tests queue.
- **One agent store:** `ST/agent/host_chats.rs` `HostChats` (owned by the `agent` feature) starts
  the host's chats and writes their notes; the gateway and OpenCode are callers. `HostChats::new`
  takes the host's label, so `agent/` does not import `serve` (two imports remain in
  `agent/handoff.rs`, in TODOS).
- **Ports on a host:** `F/agent/rust/host_ports.rs` is the one place for the host's `Gate` (built
  through `DiskGateSource::of_the_host`), credentials port and `Approvals`; they are
  installed when the agent starts, not at a first chat. A card is opened as on the desktop and
  answered in the room or on a desktop that follows the chat (phase 15).
- **Launcher:** `ST/agent/cli_launcher.rs` (`folder`, `dir_for`, `given`); on the image it is
  `/data/agents/shared/bin/writer`, host-owned, made when the agent feature starts, checked by
  `packaging/docker/verify-container.sh` `assert_launcher`.
- **Python:** `ST/pysandbox/mode.rs` is the one answer to what a script's sandbox can do on a machine and
  why. bubblewrap needs the Docker options Writer passes (online and offline); with Docker's default
  settings Landlock is there and runs offline only (phase 15).
- **OpenCode:** one `opencode serve` for the vault, on Writer's own empty config home
  (`GlobalConfig::SkippedOnServer`); every Writer tool over the desktop's own
  socket, `ServeHost::open_socket` (phase 15); setting names in `F/opencode/setting-keys.json`.
- **Git:** `ST/git/location.rs` spells the git dir (`<data dir>/git/<vault id>/.git` on a server),
  `ST/git/host.rs` setup/clone/rollback/empty-vault guard, `ST/git/served.rs` reads a served vault
  with no link followed, `Exec::host_git` the hardened child; control commands `git.status`,
  `git.setup`, `git.sync`, `git.remote.remove` and the agent's `git_sync` / `git_resolve` in
  `F/git/rust/host.rs`. `https://` with a token or SSH with a deploy key, set up from the
  desktop (`F/server/web/components/git-step.tsx`, phase 15).
  Shutdown order: git's last commit comes before the agent finishes its chat notes (TODOS).
- **Image:** uv, a uv-managed Python and the OpenSSH client; CI job "Server image programs".
- **Tests:** fakes go through `ST/test_script.rs` (`write_program`, `Gate`, `HANG`), waits use
  `PATIENCE`; `no_fake_polls_with_sleep` enforces it (see `docs/testing.md`).

## Scope

- Host-live after the phase: `opencode`, `agent`, `skills`, `python`, `git`, `bases`, `charts`,
  `dataview`, `excalidraw`, `icons`, `lint`, `spellcheck`, `tasks`. Already there: `code-files`, and
  `gateway` (off by default).
- Not in it: drawing a chart or a drawing to an image (needs a window; refused by
  `cmd_render::needs_window`; parked in `docs/ideas/gateway-attachments.md`), SSH remotes and deploy
  keys, forge CLIs on the host, skill review cards in a Matrix room.

## How the host plan is decided

| What                                                                    | Where                                                      |
| ----------------------------------------------------------------------- | ---------------------------------------------------------- |
| A feature runs on a host only with `host: true` on it and on its parent | `HostKind::runs_feature`, `ST/features/host.rs:96`         |
| `host: true` must state `spawnsAgentChildren`                           | `check_host_flags`, `ST/features/mod.rs:278`               |
| Omitted `spawnsAgentChildren` reads as `true`                           | `spawns_agent_children`, `ST/features/lifecycle.rs:182`    |
| The one composition of a host's features (production and tests)         | `ServeHost::start_features`, `ST/serve/host.rs:137`        |
| The hand-written expected plan                                          | `SHIPPED_HOST_PLAN`, `ST/features/host.rs:142` (test only) |
| `host.info.features` = manifests with `host` that are live              | `ST/control/commands.rs:366`                               |
| The setup dialog offers an agent only when the host reports its feature | `runnableBackends`, `F/server/web/lib/host-summary.ts:15`  |
| A command of a feature the host does not run is refused                 | `feature_off`, `ST/cli/mod.rs:653`                         |
| A gated tool answers its reason, never "unknown tool"                   | `gated`, `ST/cli/mcp.rs:397`                               |

`runnableBackends` needs no change: OpenCode appears in setup as soon as `opencode` is live.

### Pins to flip with each new host feature

- `SHIPPED_HOST_PLAN` (registry order). Read by `lifecycle_tests.rs:1016-1019`,
  `contract_tests.rs:594`, `serve/feature_tests.rs`, `F/server/rust/tests.rs:3060,3092`.
- `lifecycle_tests::the_host_plan_never_starts_a_feature_that_cannot_be_live_there` (`:998`) asserts
  that `python` is not started.
- `lifecycle_tests::host_spawn_identity_is_attached_only_to_agent_child_features` (`:1066`).
- `ST/cli/mcp.rs:1077` lists `git_log`, `run_python`, `temp_read` as absent on a host, and `:1129`
  pins the sentence for `git:log`. When the last of them is live, move both to a fixture feature.
- `features/secrets.rs`: the test that a host declares no secret keys.
- `ST/control/tests.rs:2065-2104` (`host_info_features_list_only_registry_live_host_features`) uses
  `agent` as its example of a feature that is not a host's.
- `contract_tests.rs` pins every manifest with `host: true` (`flagged`), not only the plan.

## The settings of an agent child

- The host publishes a copy of its global settings for its children: `ST/settings_snapshot.rs`
  (`write`, `published`, `unreadable`), file `host-settings.json` in
  `spawn_identity::child_readable_dir`, named by `WRITER_HOST_SETTINGS`. One writer:
  `ServeHost::publish_settings`, from `start_features` and `change_globals`.
- It reaches a child through `Host::settings_snapshot` → `lifecycle::for_agents` (the scope of a
  feature with `spawnsAgentChildren`) → `Spawner::settings_snapshot` → `agent::env::with_vault`, or
  `agent::env::for_chat`, which does both steps of a chat's environment.
- One reader: `config::read_global_value`. `cli::feature_off` refuses every command when the copy
  cannot be read, and `cli_switch` answers off.
- **Trap:** a spawner made with `Spawner::detached()` or `for_host` names no copy, so a `writer` under
  it is refused on a host. Start chats on the feature's scope.
- A test of the shell route starts from `Served::shell` (the real child environment), never from
  `Env::for_tests(Some(data))`.

## The harness

`ST/serve/feature_tests.rs`: `Served::new()` is a real `ServeHost` over a made-up vault with the
identity of the current user, `start_features`, and an open, scanned vault. `message` / `call` send
one message to Writer's tools the way an agent process does. Extend it; do not build a second one.
Uid changes run only on Linux with the capabilities; elsewhere those tests print `SKIP`.

## Tauri spots per feature

All enter through `with_tauri_app!` (`ST/features/mod.rs:130`), which does nothing on a host. Neutral
twins of the lookups: `lifecycle::scope_of(features, id)` (`lifecycle.rs:114`) and
`lifecycle::state_of::<T>(features, id)` (`:120`).

### `opencode` (`F/opencode/rust/`)

- `servers.rs`: field `app` 52, `new` 74 (data dir), `setting` 116, `app()` 121, `on_switches` 245,
  `on_models_changed` 251 (`emit`), `providers` 352, `make` ~205 (paths).
- `driver.rs`: `Driver<R>` 58, `switch_policy` 67-73, `backend` 81, `backend_with` 86.
- `mod.rs`: `servers_if_started` 57, `start_in` 100, `on_close_in` 137, `on_exit_in` 143.
- `commands.rs` stays desktop-only.
- **Trap: files.** `make` puts the config, the config home and the shell wrapper in
  `<data dir>/opencode`. On the image the data dir is 0700 `writer-host`, and the files are written
  0600 (`server.rs:1084`) and 0700 (`WRAPPER_MODE`, `server.rs:379`): the `opencode` process, uid 1000,
  can read none of them. `/data/agents/opencode` is no answer: it is 0700 `writer-agent`, so the host
  uid cannot enter it.
- The manifest already says `spawnsAgentChildren: true`; only `host` is missing.

### `agent` (`F/agent/rust/mod.rs`)

- Ports over an `AppHandle`: `WindowSettings` 43, `FeatureGuidance` 57, `AppGateData` 73,
  `KeychainApprovals` 90 (native dialog), `desktop_chats` 227; `start_in` 240, `on_close_in` 306,
  `on_exit_in` 312.
- The host twins live in `F/gateway/rust/host_agent.rs`: `HostSettingsPort`, `HostGuidance`,
  `HostApprovals`, `HostGateSource`, `HostCredentialsPort` (986 on), `HostVaultIndex` 42,
  the store built in `sessions()` 325, killed in `shutdown` 381.
- What a host chat misses today: `user_skills: None` and `denied_skills: Vec::new()` in `start_chat`
  (~529). The desktop's `user_skills` is `F/agent/rust/commands/session.rs:66`; the shared builder is
  `agent::skills::user_skills_folder` (`ST/agent/skills.rs:675`).
- The gateway owns the chat-note writer (`HostAgent::writer`), not the store. Stopping the gateway
  must not stop the store.

### `skills` (`F/skills/rust/`)

- `mod.rs`: `start_in` 138, `on_open_in` 192, `stop_in` 205, `start_trust` 224, `start_claude_folder` 274. `trust::Jobs` and `claude_folder::Queue` are `app.manage`d, not kept in the scope.
- `secrets.rs`: `AppSecrets` 34, `AppAllow` 47, `drop_chat_allowances` 142, `allowances_of` 162, `of` 171. `ipc.rs:1208` `secrets_for`.
- **Trap: cards.** `skills:write` / `skills:run` wait on a review card (`ipc.rs` `wait_for_review`
  287). `notification_from_event` (`F/gateway/rust/core/agent.rs:109`) maps no review, and
  `skills_review_answer` is a Tauri command: nobody can answer on a host.
- `managed_skills/user_dir.rs` `build` sets no mode. The container's umask is 0002 and the agent
  shares the group, so the folder of links would be agent-writable; `bundle_dir.rs:231` sets 0755/0644.

### `python`

- No Tauri spot. `host: true` already; it was held back by its parent.
- **Trap: folders.** `python_base` is `<data dir>/python` (`ST/pysandbox/stage.rs:229`) and `Work::create`
  makes 0700 folders: unreadable for a sandbox started as uid 1000. Not verified on a container.
- **Trap: cards.** A run that needs approval raises `AgentEvent::SecretRunRequest`, which the gateway
  does not map either: refused on a host.
- **Trap: identity.** `layer_of` builds `Engine::system(dir, None)` (`ST/pysandbox/app_run.rs:235`)
  and caches it, while the run uses the host identity (`:187`): the two can disagree on the layer.

### `git` (`F/git/rust/`)

- `mod.rs`: `start_in` 132, `on_open_in` 189, `on_close_in` 197, `on_exit_in` 204.
- `runtime.rs`: `emit_applying` 51, `lfs_of` 523, `ensure_lfs_installed` 536, `config_of` 555, `vaults`
  565, `announce_changed` 574, `commit_exec` 593, `commit_user_*` 581-635, `commit_agent` 724,
  `recover_now` 766, `auto_setup_once` 789, `sync_ignore_lines` 824, `stamp_pass` 870, `tick` 914,
  `start_ticker` 957, `flush` 986, `turn_started` 1030, `turn_baseline` 1137, `turn_finished` 1176.
- `sync.rs`: `helper_for` 63, `exec_of` 75, `run` 162, `first_push` 264, `spawn` 305, `run_bounded` 328. `commands.rs`: `status_of` 210.
- `ipc.rs` `in_window` 103 goes through `ask_window`, which a host answers with `Unavailable`
  (`ST/serve/host.rs:580`).
- Neutral already: `commands::index::stamp_switch_changed_in(registry, label)`
  (`ST/commands/index.rs:318`).

## Git: what the engine does and refuses

| Fact                                                                                                                          | Where                                                                                  |
| ----------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| Every write of a repository is refused on a host, on purpose: gix writes in `.git` by path and the agent can put a link there | `writable()`, `ST/git/repo.rs:408`                                                     |
| A host trusts no section of the repository's own config                                                                       | `open_options()`, `repo.rs:367`                                                        |
| A host opens only a plain `.git`                                                                                              | `plain_repository`, `repo.rs:421`                                                      |
| `Repo::open` gates on `<root>/.git`; so do `operation`, `is_set_up`, `in_parent_repo`                                         | `repo.rs:506`, `ST/git/mod.rs:173,197,206`                                             |
| `vault.info` calls `git::status(root)` directly                                                                               | `ST/control/commands.rs:457` on                                                        |
| Device-local state is in the vault, `.writer/git`, where the agent writes                                                     | `LOCAL_DIR`, `ST/git/mod.rs:80`; one seam: `write_local`, `read_local`, `remove_local` |
| Fetch is the system `git`, not gix                                                                                            | `Transport::fetch`, `ST/git/transport.rs:1123`                                         |
| A call with no credential helper, or a remote that is not https, runs unhardened with the user's own setup                    | `Exec::run_git`, `transport.rs:405-437`                                                |
| Pins and refused keys                                                                                                         | `ST/git/guard.rs`: `pin_env` 81, `scrub` 88, `refusal_from` 116                        |
| The token crosses to git's helper over a 0700 socket folder and a nonce in one child's environment; never on disk or in argv  | `ST/git/vouch.rs`                                                                      |
| `check_url` accepts `ssh`, `file`, `git`, scp-like and absolute paths                                                         | `transport.rs:1213`                                                                    |
| Work-tree reads and writes follow no link                                                                                     | `ST/open_folder.rs`, `repo.rs:2398`, `ST/git/sync.rs:256-275`                          |
| No clone exists: `git/clone.rs` was designed (ADR 2026-11-24) and never built                                                 | -                                                                                      |
| No commit without `user.name` and `user.email`                                                                                | `Auto::Done { committed: false }`, `ST/git/mod.rs:211`                                 |

Container: `packaging/docker/entrypoint.sh` runs `chgrp -R writer-agent` and `chmod -R g+rwX` on
`/data/vault` at every start, with umask 0002. An in-vault `.git` is therefore always writable by the
agent. The image has `git` and `git-lfs`, and no SSH client.

gix 0.91, read in its source, not run: a git dir away from the work tree works through `core.worktree`
in that git dir's own config with `core.bare = false`. The section filter is applied first, so today's
`of_the_machine` filter would drop it; an API override carries no path and is not eligible.
`open_from_paths` is `pub(crate)`. The walk handles a work tree that holds another repository's `.git`
(`gix-dir` `classify::root`), and skips the name `.git`.

The agent's side of `.git` stays denied: `VAULT_CONFIG_DENY`, `ST/agent/shell_gate.rs:1068`; vectors in
`apps/desktop/shared/shell-gate-vectors.json`.

## Control channel

- `TABLE` is a fixed-size array (27), `ST/control/commands.rs:268`; a new row changes the number.
- A feature answers its own rows through `Feature::control_call` (`ST/features/mod.rs:436`), routed by
  `features::control_call` (`:1383`). `gateway_call` (`control/commands.rs:1188`) is the caller to
  generalise.
- `declared_secrets` is a snapshot made at startup (`ST/serve/cli.rs:551`): a feature switched on later
  does not get its secret accepted by `secrets.put`.
- `serve/` may not name a feature id (`serve/tests.rs:394`).

## OpenCode on the host: install and login

`ST/serve/agents.rs`: `statuses` 253, `install_or_update` 490, `import_opencode_auth` 583 (the export
goes in on stdin), `forget_login` 638, `opencode_configured` 123, `injected_env_for` 74,
`HostCredentials` 60. All were there before this phase; only the backend was missing.

## Verified on merge

Tick with the commit that proves it.

- [ ] `host.info.features` lists every feature in Scope.
- [ ] `chart:preview`, `chart:export`, `excalidraw:preview`, `excalidraw:export` refuse on a host, by shell and by tool.
- [ ] One `AgentSessions` in a host process: the gateway's and `features::agent_sessions` are the same `Arc`.
- [ ] Gateway off and on again: a chat the gateway did not open keeps running.
- [ ] A host chat gets the skill bundle, the vault's skills and the guidance.
- [ ] A skill call or a Python run that needs a card waits for the user's answer (phase 15; refused at once until then).
- [ ] OpenCode: no process before the first chat or model list; its files are readable and not writable by uid 1000.
- [ ] `run_python` runs in the image as uid 1000.
- [ ] Nothing is written in the vault's own `.git`, and a link planted there or in `.writer/git` changes no file outside the vault.
- [ ] A turn is committed with the host's `Writer-Device:` trailer and pushed.
- [ ] The token is in no file but the host's secret store, in no argv, in no log line.
- [ ] Clone into an empty vault; a failure leaves the vault empty.
- [ ] A conflict: one log line, one line per control room, once.
- [ ] A 401 and a missing token: one line, no prompt, no hang.
