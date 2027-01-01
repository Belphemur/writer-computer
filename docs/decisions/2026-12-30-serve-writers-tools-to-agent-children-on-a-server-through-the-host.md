---
status: superseded by 2026-12-31 ADR (its means only, its goal stands)
date: 2026-12-30
decision-makers: Writer maintainers
---

# Serve Writer's tools to agent children on a server through the host

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §2.2, §2.3, §5.1, §5.4, §6.7; [`SPECs/opencode-backend-spec.md`](../../SPECs/opencode-backend-spec.md) (the server section); [`SPECs/writer-cli-spec.md`](../../SPECs/writer-cli-spec.md) ("Endpoint", "Token", "Protocol").

Amends, and does not replace, [make the host feature plan complete](2026-12-30-make-the-host-feature-plan-complete-opencode-agent-skills-git-and-the-data-features-on-a-server.md): it implements addendum 3 item 1 (lane H), and with it addendum 2 item 2 no longer holds. Also amends [let the `writer` CLI talk to the running app](2026-11-18-let-the-writer-cli-talk-to-the-running-app-over-a-local-authenticated-socket.md) (a second endpoint, on a host only) and [deliver Writer's tools as each backend's own plugin](2026-12-02-deliver-writers-tools-as-each-backends-own-plugin-with-mcp-as-one-route.md) (its D4, D5 and D6 rules hold here unchanged). Keeps the protocol of [length-prefixed MessagePack with one typed command framework](2026-12-20-move-the-cli-to-app-socket-to-length-prefixed-messagepack-with-one-typed-command-framework.md) and the trust model of [run Writer headless](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md).

**Whose decision this is.** The maintainer decided that OpenCode on a server gets Writer's tools as on the desktop. How it is done, everything under [Decision Outcome](#decision-outcome), was **decided in auto mode, review**. The two points that most deserve that review are in [For review](#for-review).

Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`. Symbols are the reference; those marked (B) come from lane B of the same phase (OpenCode on the host), which lands before this work.

## Context and Problem Statement

Words used below:

- **Host**: the headless `writer serve` process. On the server image it runs as uid 1001 (`writer-host`) with a 0700 data folder that holds its tokens and keys.
- **Agent child**: anything an agent backend (Claude, OpenCode) starts. On the image it runs as uid 1000 (`writer-agent`) with no capabilities. A **bare host** (`writer serve` outside the image) has no second user: both run as the owner.
- **Chat-bound tool**: a tool that acts for one chat and may raise its cards: `run_python`, the secret tools, `temp_*`, `skill_*`. In code, `CommandSpec::chat_bound()` (`ST/cli/registry.rs`).
- **In-band**: Claude carries Writer's tool calls on its own stdin and stdout, and the app answers them inside itself (`cli::mcp::handle_in_band`).
- **D6**: a plugin's tool call is served only when it matches, by digest, a tool call the app saw running for that session, and only once (`ChatHandle::serve_plugin_call`).

On the desktop the app listens on a Unix socket, and OpenCode's plugin runs `writer tool …`, which asks the app over it. A host opens no such socket. Two things follow:

1. **OpenCode's chat-bound tools are missing on a server.** `cli::mcp::cut_off` (B) hides and refuses them. Claude has them, because its calls are in-band.
2. **A child's `writer` works on the child's own state.** `writer mcp` and `writer` in the agent's shell run every handler in the child process, as uid 1000. They build their own index, have their own device id and dictionaries, and cannot open the host's private Git repository. A settings snapshot (`WRITER_HOST_SETTINGS`) gives them the owner's switches and nothing else.

The cut was made because a socket the agent's uid can reach is a new trust boundary. The maintainer ruled on 2026-12-30: "Let's focus on UX for those, it's okay the gateway gets the same access to data as would the desktop client", and "For the gateway side, consider that all features are enabled, no reason to have gating on them for now."

The ruling is about the vault's data and Writer's tools. It does not touch the boundary around the host's own secrets, pairing keys and tokens: the 0700 data folder and the spawn identity stay as they are.

## Decision Drivers

- The same tools, with the same results and the same cards, for every backend and on both kinds of host.
- One implementation (DRY > SOLID > KISS): the existing protocol, the existing handlers, the existing chat rules.
- No path from uid 1000 to what only uid 1001 may read, and none to the control channel.
- One state: a command gives the same answer whoever runs it, and never quietly answers from other state.
- No new dependency.

## Decision Outcome

Chosen: **a second, two-command endpoint of the existing CLI socket server, in a folder the host owns and agent children can only read.** It is the only option that gives OpenCode every tool, moves the child's `writer` onto the host's state, and reuses the protocol, the handlers and the chat rules that exist.

### 1. The endpoint

|                   | Server image                                                                                           | Bare host                    |
| ----------------- | ------------------------------------------------------------------------------------------------------ | ---------------------------- |
| Folder            | `<child_readable_root>/agent-ipc`, i.e. `/data/agents/shared/agent-ipc`; 0750, host-owned, agent group | `<data dir>/agent-ipc`, 0700 |
| `ipc.sock`        | 0660                                                                                                   | 0600                         |
| `ipc.token`       | 0640, new at every start                                                                               | 0600, new at every start     |
| Accepted peer uid | `SpawnIdentity::uid`                                                                                   | the host's own               |

- `spawn_identity::child_readable_root` already names that folder's parent, and `ChildFiles` (B) already knows its modes. The agent has no write permission there, so it cannot place a link, a file or a stale socket. Creation still refuses a folder that is not a plain one, and `endpoint::clear_stale_socket` keeps its rule: only a socket nobody answers is removed; a link, a file or a live socket makes the open fail.
- The child finds the folder from the parent of the file `WRITER_HOST_SETTINGS` names. There is no new environment variable.
- The folder is not called `ipc`, on purpose. The owner of a bare host chooses `--data-dir`, and may choose the desktop app's own folder. With the desktop's name, the two would fight over one socket, and the owner's plain `writer` in a terminal would reach this endpoint and be refused.
- The desktop's socket keeps its folder, modes, uid rule and commands.

### 2. Two commands, not the desktop's set

The endpoint has a registry of its own with exactly two rows. The desktop's `status`, `open`, `active`, `python:run_online`, `skills:*` and the rest are not on it, and neither is any `control.*` command (`secrets.put`, pairing, `host.*`): their names are unknown there.

| Command    | Request                                            | Answer                                   | Runs                                                         |
| ---------- | -------------------------------------------------- | ---------------------------------------- | ------------------------------------------------------------ |
| `cli:tool` | `name`, `arguments` (JSON, as the backend gave it) | the MCP tool result (JSON)               | `cli::mcp::handle_in_band`, the function that answers Claude |
| `cli:line` | `command`, `params`, `flags`, `verbatim`           | `code`, `stdout`, `stderr` (never media) | `cli::execute_invocation`, inside a panic boundary           |

- Both need an open vault (`VaultRule::MustBeOpen`), named by the request, never by the host's own environment.
- The child resolves the vault to an absolute path before it sends. The host passes the vault's root as the working folder; the child's own is not sent. Handlers resolve paths from the vault, not from the working folder, so nothing changes for the caller.
- Both serve only commands `mcp::is_tool` accepts, so nothing is reachable here that is not already a tool of an in-band chat.
- The handler gets an `Env` built from values, as an in-band call does (`Env::for_chat`): the host's data folder, the agents' spawner, and `DirectLink` for commands that ask the app. Feature switches, vault confinement, protected folders, `open_folder`'s no-link opens and cards are therefore the in-band ones. There is no second gate to keep in step.
- Each served call runs on a blocking thread, never on a runtime worker: it may wait minutes for a card. When the peer closes the connection, the command's `Wanted` ends, `DirectLink` (which polls it through its `alive`) drops what it asked the app, and the card closes. A handler that asks the app nothing runs to its end, as an in-band one does.
- A served answer carries text only. `temp_read` of an image says so in one line and names `run_python` as the way to read it, as on the desktop's socket. An image of a few megabytes does not fit the 1 MiB frame.
- `verbatim` names the parameters whose text the child already read from its own standard input (`code=-`). The host does not interpret those again: otherwise a text starting with `@` would be read as "the file of this name".

### 3. Who is served

Checks run in this order. A failure of check 4 gives one fixed line, whatever the cause; the reason goes to the log. Check 5 keeps the words it has today.

1. The peer's uid is the accepted one. Otherwise the connection is closed with no byte sent.
2. The token matches, then the protocol version.
3. The command is one of the two, and the vault is open.
4. The peer descends from the live backend process of a live chat of that vault (`peer::level_below`). No live chat means nothing is served.
5. For a chat-bound tool, the whole of `Call::chat_routed()` as it is today: chat or session, its key, Writer's own binary within the backend's agent levels, the vault, one route at a time, and D6 for a plugin call.

An unauthenticated peer learns that a socket exists, which the folder listing already says.

**Plain commands carry no chat key, and cannot.** One OpenCode server runs every chat of a vault. Its `writer mcp` and its shell are given no key by design, and do not know which chat they work for. Check 4 ties them to a live chat's process tree and vault, which is all that is knowable. They run with no chat: `InAppCaller::chat` is `None`, and `chat_routed` refuses that, so a call made from inside such a handler can never act for a chat. The line between the two classes is `CommandSpec::chat_bound()`, a fact of the registry, never a list here.

This adds little authority. The agent's uid can already read and write the vault's files. What is new is what the host answers from its own state (index, device id, private Git history, `git:sync`), and an in-band Claude chat already has all of it.

**A shell call stays a shell call.** A call admitted with a shell key keeps `ToolRoute::Shell` through the handler. Without that, running it "inside the app" would turn it into the agent route, and a standing "Always allow" would start to cover the shell, which D4 forbids.

**Reading the peer's program across users.** `peer::allowed` compares `/proc/<pid>/exe` with Writer's launcher. The kernel lets a process read that link only for a process it could trace, and the host (uid 1001, no `CAP_SYS_PTRACE`) may not trace uid 1000. Unchanged, the check would refuse every OpenCode chat-bound call on the image. The host asks through `spawn_identity::run_as_agent`, a short-lived helper running as the agent's user, the way `ST/agent/program_file.rs` already asks about programs. The peer's start time is compared again after the answer, since starting a process takes long enough for a pid to be reused. An unreadable or late answer refuses the call. The helper trusts nothing new: a process able to tamper with it (same uid, tracing allowed) could tamper with the real `writer` process in the same way, on the desktop too.

### 4. What runs where

**Rule: on a host, a child's `writer` runs no command handler that is a tool. The host does.** The child parses the line, reads its standard input, sends the call and prints the answer. The host alone judges switches and arguments.

| Runs in the child                          | Why                                                                                                                                                                            |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `help`, `version`                          | say what this binary is                                                                                                                                                        |
| `mcp` (`initialize`, `tools/list`), `tool` | the bridge itself; each call goes to the host                                                                                                                                  |
| `shell_gate`, `codemode_gate`              | asked before every shell command; they read only the snapshot                                                                                                                  |
| `run_python` typed with no chat key        | the offline, vault-only sandbox run, which the desktop also does in the calling process. The shell gate rewrites `python` in OpenCode's shell to it, and that shell has no key |

The first three rows are what `mcp::is_tool` already excludes, so there is no new list. An unknown command or a line that does not parse is answered in the child too. `skills:sync`, `skills:bundle` and `timestamps:migrate` are also excluded there, as the owner's commands: a host's agent child refuses them.

- **OpenCode's chat-bound tools come back.** `cut_off`, its text, `Env::cut_off`, `without_skill_run` and the `WRITER_MCP_NATIVE` push in `F/opencode/rust/servers.rs` (B) are deleted. The plugin declares the tools and gets its key as on the desktop. The key file's mode becomes `ChildFiles::file_mode()`: today's 0600 cannot be read by uid 1000.
- **The settings snapshot stays.** The gates and the tool list read it without a round trip, it says "this is a host's child", and it locates the endpoint.
- **Git needs no special answer.** `writer git:*` typed in the agent's shell runs on the host, against its private repository. The planned "use Writer's tools for this" refusal is dropped.

### 5. When the host cannot be reached

One line, exit code 4: `the Writer server cannot be reached; nothing was run`. If the connection is lost after the request was sent, the line is `the Writer server stopped answering; the command may have run`, and the child does not send it again.

**A served command never falls back to running in the child.** Several handlers have such a fallback for a terminal with no app (`run_python` when the app is not running or the call is too large, `git:sync`, `git:resolve`). They are not reached, because the handler never runs in the child. The keyless `run_python` in the table is not a fallback: it is chosen before anything is sent.

### 6. Lifetime and limits

- Opened in `ServeHost::start_features`, after `publish_settings` and before `install_roots`. Closed first at shutdown (`begin_shutdown`), before the vaults close. Closing drops running calls and removes both files.
- If it cannot be opened, the host logs an error and goes on: Claude, the gateway and the control channel do not need it, and calls here get the line of section 5.
- It has a runtime of its own (one worker), so a flood on the socket cannot hold the in-band tools' runtime.
- Limits: 1 MiB per frame each way (existing), 5 s to send a request (existing), 16 connections at once on this listener (existing), 5 s to take an answer (new; today a peer that never reads holds its slot), and an overall time limit above the longest inner one (`app_run::RUN_WAIT`). A larger request gets `the request is too large`; a larger answer, `the answer is too large`. Tool text is already cut at 200 KiB.
- There is no rate limit. Concurrency is bounded, and the agent can already use that much processor time by itself.

### 7. Features

Nothing here switches a feature on or off for a server, by the maintainer's word. `features.<id>.enabled` still works, because the handler asks it.

### Non-goals

- No new dependency, no change to the control channel, no access from outside the machine.
- No change to the desktop's socket, except the parameters of the shared code and the limit on taking an answer.
- Not how a card looks or is answered in a Matrix room: that is [show every approval card in the Matrix room](2026-12-30-show-every-approval-card-in-the-matrix-room-with-its-reactions-already-on-it.md), written in the same phase. This ADR only makes the calls that raise those cards possible.
- No shared index connection. A served call opens the host's index as an in-band call does.
- No protection of one agent from another agent of the same uid. They share a user on the image as on the desktop.

## Security analysis

The attacker is code running as uid 1000: a prompt-injected agent, or something it installed.

| Attack                                                                                                                      | Defence                                                                                                                                                                                                                                                                                                                 | What is left                                                                                                                                                                                                      |
| --------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A uid-1000 process that is no chat's child (a daemon that outlived its chat, another service) calls the socket              | It can read the token, so the token does not stop it. Check 4 does: it is not below a live backend                                                                                                                                                                                                                      | None known                                                                                                                                                                                                        |
| Any other uid connects                                                                                                      | Folder and socket modes, then the peer uid check                                                                                                                                                                                                                                                                        | None known                                                                                                                                                                                                        |
| Sandboxed Python calls the socket                                                                                           | An online run cannot create a Unix socket (`needs_unix_socket_filter`, `ST/pysandbox/policy.rs`). A run the host starts is not below a backend. An offline run with no grants has no such filter: there the barrier is that the endpoint's folder is not among the files the sandbox shows, so the token cannot be read | To be proven (Verification): a keyless offline run is below OpenCode, so check 4 would let it through                                                                                                             |
| A chat's key is replayed from another chat                                                                                  | The key opens one chat, in one vault, from that chat's process tree, on its own route                                                                                                                                                                                                                                   | Two OpenCode chats of one vault share a server and a key; D6 separates them, as on the desktop                                                                                                                    |
| The key leaks to grandchildren through the environment                                                                      | Claude's shell key is inherited by design, and opens only the shell route while Writer's tools are not connected. OpenCode's key is in a file, never in an environment. Any uid-1000 process can read both, so **a key is not a secret between processes of that uid**: the tree and D6 decide                          | A descendant that sends the exact input of a running call before the real plugin does gets that one call, already asked for by the agent. Same as the desktop                                                     |
| The same, with nobody watching                                                                                              | A key approves nothing. What needs a card still raises it, and with nobody to answer it is refused when the card's time ends                                                                                                                                                                                            | None known                                                                                                                                                                                                        |
| A link or file is placed at the socket path first, or the socket is swapped                                                 | The agent cannot write the folder. The host refuses to open over anything but a dead socket                                                                                                                                                                                                                             | None known                                                                                                                                                                                                        |
| Flooding: many connections, half requests, answers never read, huge frames                                                  | 16 slots, 5 s to send, 5 s to take, 1 MiB, a runtime and a listener of its own                                                                                                                                                                                                                                          | Agents can starve each other of this channel. At most 16 admitted calls can at once use what in-band chats use too: the app-link runtime, the index, the processor. Only a live chat's process tree gets that far |
| `git:sync` is called with no chat key, and pushes with the host's credentials                                               | It pushes the vault to the remote the owner set, and takes no address or credential from the caller. An in-band chat can do the same without a card. The credential is never in an answer                                                                                                                               | An injected agent can time a push. It cannot choose where it goes                                                                                                                                                 |
| **Confused deputy**: the agent names a path and the host (uid 1001) opens it, e.g. through a link swapped in while it looks | `vault_ops::confine` and `ST/open_folder.rs`, which open each step with no link followed, were built for this and already serve in-band calls. `@file` values are confined to the vault. The vault must be one the host has open, and `.git` and `.obsidian` stay protected                                             | A handler that opens a path without those functions. `path_inventory_tests.rs` pins the list                                                                                                                      |
| Text from standard input that starts with `@` is read as a path                                                             | `verbatim`                                                                                                                                                                                                                                                                                                              | None known                                                                                                                                                                                                        |
| Reaching the host's authority: secrets, pairing, settings                                                                   | Those commands are not in the registry, and `is_tool` keeps owner commands out. The data folder stays 0700                                                                                                                                                                                                              | Secret tools show names, and values only through their card, as in-band                                                                                                                                           |
| The child lies about its environment (unsets `WRITER_HOST`, points `WRITER_HOST_SETTINGS` elsewhere)                        | The host reads nothing of the child's environment. The child can only talk to nobody, or run `writer` on its own files as its own uid                                                                                                                                                                                   | None: it had that already                                                                                                                                                                                         |
| A command is run in the shell to dodge a card                                                                               | The shell gate still decides on the command. The call keeps the shell route, so standing approvals do not cover it                                                                                                                                                                                                      | None known                                                                                                                                                                                                        |

## Consequences

- Good: OpenCode on a server has every Writer tool it has on the desktop, and a card where the desktop has one.
- Good: index, device id, dictionaries, Git history and settings have one owner on a server. A child stops building a second index of the vault.
- Good: `cut_off` and its branches in five files go away, and the git answer planned for the agent's shell is not needed.
- Bad: the agent's uid can now talk to a uid-1001 process. A bug in the frame reader or in any served handler is reachable by any process under a live chat, not only through a backend's own channel. The two-row registry, the existing size checks and the in-band handlers bound that.
- Bad: a file opened by the host is opened with the host's rights. A new handler that skips `open_folder` was an in-band risk already; it now has one more caller.
- Bad: each chat-bound call on the image starts one helper process (the `/proc` read). It adds milliseconds to calls that already start a `writer` process.
- Bad: if the host stops answering, the agent's `writer` does nothing, where it used to work on its own index. That is intended.
- Neutral: a request or an answer over 1 MiB is refused, where a child could once do that work itself. The desktop's app commands have the same limit.
- Follow-up: the specs named at the top, and the two items in `TODOS.md` about a child's own index and OpenCode's missing tools, are updated in the implementing change.

## Implementation Plan

Must land first: lane B (OpenCode on the host) and lane C (one agent store in `ServeHost`). Lane G (cards in the room) can land before or after; until it does, a call that needs a card nobody can show is refused at once, as today.

Dependencies: none added or removed. Configuration: no new setting, no new environment variable, no image change (`entrypoint.sh` already makes `/data/agents/shared`).

### Step 0: prove the cross-user read

Before anything else, a Linux test behind `spawn_identity::tests_support::skip_unless_host_ids`: as uid 1001, reading `/proc/<pid>/exe` of a uid-1000 process fails, and through `run_as_agent` it succeeds. If the second half fails on the image, stop and report. Do not add a capability and do not drop the check.

### Step 1: endpoint and admission

- `ST/ipc/endpoint.rs`: one description of an endpoint, used by both callers of `bind_unix`:

  ```rust
  pub struct Endpoint<'a> { pub dir: PathBuf, pub files: Option<&'a ChildFiles>, pub peer_uid: u32 }
  pub fn bind_unix(at: &Endpoint) -> Result<(UnixListener, String), EndpointError>
  ```

  `dir` is the socket's own folder. `files: None` is today's 0700/0600. (Pick another type name if `registry::Endpoint` makes this one confusing.)

- `ST/ipc/server.rs`: `start(rt, at: &Endpoint, launcher: PathBuf, procs: Arc<dyn Processes>, dispatcher)`. `accept_unix` compares with `peer_uid` instead of `geteuid()`. The desktop passes today's values from `ST/commands/ipc.rs`. The Windows twin of `start` takes the same arguments and ignores what has no meaning there. The answer write gets its 5 s limit here.
- `ST/ipc/peer.rs`: `AgentProcesses { identity: SpawnIdentity }`, a `Processes` that delegates to `SystemProcesses` for everything but `exe`. It starts a process, so call it from a blocking thread.
- `ST/ipc/host.rs`, defaults first, implemented for `ServeLinkHost` over the one `AgentSessions`:

  ```rust
  fn live_chats(&self, root: &Path) -> Vec<Arc<dyn ChatHandle>> { Vec::new() }
  fn agent_spawner(&self) -> Option<Spawner> { None }
  ```

### Step 2: the two commands

- New `ST/ipc/cli_calls.rs`: `cli:tool` and `cli:line` as `Rpc` rows with typed arguments and replies, and the one constant for their time limit. Follow the rows in `F/python/rust/ipc.rs`. Run the handler in `spawn_blocking`, and build its `DirectLink` with `alive` reading the call's `wanted`.
- `ST/ipc/registry.rs`:
  - `Registry::only(rows)`, with no core commands.
  - `InAppCaller` becomes `{ chat: Option<String>, tool_call: Option<String>, route: ToolRoute, media: bool }`. `chat_routed` returns its route and refuses `chat: None`. In-band callers pass `Agent` and `media: true`; served calls pass the route they were admitted with and `media: false`. `F/agent/rust/temp.rs` reads `media` where it now asks whether the origin is `InApp`.
  - `Rpc` gains `fn presented(&self, raw: &rmpv::Value) -> Option<(&'static str, String)>`, by default `call_digest::digest_of_request`. `cli:tool` answers with `digest_of_tool_input(name, arguments)`. `Dispatcher::dispatch` (the wait for the plugin call) and `chat_routed` both ask it, so D6 has one digest rule.
- `ST/cli/mod.rs`: `Env::for_agent(app_data, spawner, app)`, which is `Env::for_chat` without a chat; `for_chat` is built from it. `app` is a `DirectLink` whose caller has `chat: None`.
- `ST/serve/host.rs`: keep one full `Dispatcher`, used by `app_link()` and by the `DirectLink` of served calls. The endpoint gets a second `Dispatcher` over the two rows and the same `ServeLinkHost`. Its `ServerHandle` lives in `ServeHostInner`. Open it in `start_features`, not in `run_host`: the test harness never calls the latter.

### Step 3: the child side

- `ST/cli/mod.rs`, `execute_invocation`: in a host's agent child, before the feature check and any validation, send `cli:line`. `ST/cli/mcp.rs`, `call_result`: send `cli:tool`. One function, `cli::served_by(spec, env) -> ServedBy { Child, Host, Refused }`, holds the table of section 4; both ask it, and nothing else does. It is built on `mcp::is_tool`.
- `ST/ipc/client.rs`: `call` takes the endpoint folder instead of deriving it from the data folder. For a host's child it comes from the snapshot's path. It keeps re-reading the token once after `unauthorized`, which covers an endpoint that was opened again.
- `ST/agent/shell_gate.rs`, `word_in_ipc`: also cover the `agent-ipc` folder. It looks only at `<data dir>/ipc` today.

### Step 4: OpenCode

- Delete `cut_off`, `CUT_OFF`, `Env::cut_off` and their uses in `ST/cli/mcp.rs`, `ST/cli/mod.rs`, `ST/cli/shell_gate.rs`, `ST/agent/session.rs`, and the push in `F/opencode/rust/servers.rs`.
- `F/opencode/rust/plugin_tools.rs`: `write_key` takes the `ChildFiles`.
- `ST/agent/mcp_wiring.rs`: on a host the server entry's own `environment` also names `WRITER_HOST` and `WRITER_HOST_SETTINGS`. Whether OpenCode passes its whole environment to a stdio server is not measured, so do not rely on it.

### Step 5: documents

The three specs named at the top, and the two `TODOS.md` items.

### Patterns to avoid

- A second list of "commands the host serves", a second digest rule, or a check in `cli_calls.rs` that a handler already makes.
- Registering `features::ipc_commands()` on the agents' endpoint.
- Any `if` on a backend's name.
- A local run after a failed send.
- Reading the host process's own environment for a served call.

### Tests

Through a real `ServeHost`, in `ST/serve/opencode_tests.rs` (the fake `opencode` script, whose assertions of the cut are inverted) and a new `ST/serve/agent_channel_tests.rs`. The hostile peer is a second real process started outside the fake backend's tree. Where the uid itself is the subject, use the shared guard `skip_unless_host_ids` and list the test in `TRANSITION_TESTS`. The socket path must stay under `endpoint::MAX_SOCKET_PATH` (100 bytes), and macOS temporary folders are long: give the harness a short root.

### Verification

- [ ] Step 0's test passes on Linux with the host ids.
- [ ] With the fake OpenCode on a `ServeHost`, the tool list has every chat-bound tool the desktop's has, and `temp_write` then `temp_read` round-trips through `writer tool`.
- [ ] `writer search` in the child gives the host's answer, and no index file appears in the child's own data folder.
- [ ] `writer git:log` in the agent's shell lists a version of the host's private repository.
- [ ] For one plain and one chat-bound tool, `cli:tool` gives the same JSON as `handle_in_band`.
- [ ] A process outside every backend's tree, with the right token, gets the common refusal for both commands.
- [ ] A chat's key is refused from another chat's tree and for another vault, and one plugin call is served once.
- [ ] A shell-key call reaches the handler with `ToolRoute::Shell`, and a standing approval does not cover it.
- [ ] `status`, `open`, `python:run_online`, `secrets.put` and `host.info` are unknown commands on this endpoint, and a test pins the registry to exactly two rows.
- [ ] A symlink, a plain file or a live socket at the socket path makes the open fail and stays untouched; the host still starts, and a call prints the line of section 5 with exit code 4.
- [ ] With the endpoint closed, `run_python` with a key, `git:sync` and `search` run nothing in the child.
- [ ] A verbatim parameter given as `-`, with text on standard input that starts with `@`, reaches the handler as that text.
- [ ] A vault folder swapped for a link to the host's data folder during a served read or write gives no byte of it and writes nothing there.
- [ ] While one served call waits on a card, a second call from the same tree is answered. Killing the waiting `writer` closes its card within 1 s.
- [ ] `temp_read` of an image through `cli:tool` answers with the text-only line.
- [ ] A command run with no chat that asks the app for a chat-bound action is refused.
- [ ] A host whose data folder is also a running desktop app's opens its endpoint, and a plain `writer status` in a terminal still reaches the desktop app.
- [ ] A peer that never reads its answer frees its slot within 6 s; with 16 such peers an in-band call still answers.
- [ ] An offline sandboxed run started from the agent's shell can neither read `ipc.token` nor complete a call.
- [ ] The shell gate refuses a command that names `<child_readable_root>/agent-ipc/ipc.token`.
- [ ] When the endpoint is closed and opened again under a live chat, the next call of its running `writer mcp` succeeds with the new token.
- [ ] A switched-off feature's tool is refused by the host with today's words.
- [ ] `grep -rn --include='*.rs' "cut_off\|CUT_OFF" apps/desktop/src-tauri/src apps/desktop/features` finds nothing.
- [ ] The desktop's `ipc` tests pass with no change to what they expect.

**Only the real image can prove** (add to `packaging/docker/verify-container.sh` where a script can, else by hand):

- [ ] The socket binds when `/data` is a mounted volume, and uid 1000 can connect to it, cannot create a file beside it, and cannot list `/data/writer`.
- [ ] The cross-user read of `/proc/<pid>/exe` works with the image's capabilities and `no_new_privs`.
- [ ] The real OpenCode passes the two variables to `writer mcp`, reads the key file, and completes one chat-bound call.
- [ ] A keyless `run_python` in OpenCode's shell finds Python and a sandbox as uid 1000.

## Considered Options

1. A two-command endpoint of the existing socket server, in a host-owned folder (chosen)
2. Keep the cut: OpenCode without chat-bound tools, children on their own state
3. The desktop's whole socket registry on the agents' endpoint
4. A stdio bridge per chat, started by the host
5. In-band only, for the backends that can
6. TCP on loopback

### 1. A two-command endpoint in a host-owned folder (chosen)

- Good: one protocol, one handler and one set of chat rules, with file permissions and a kernel-given peer identity.
- Good: the surface is two rows, and what they reach is what in-band chats already reach.
- Bad: a new boundary to keep, and a helper process for the cross-user read.

### 2. Keep the cut

- Good: no new boundary; it is built and tested.
- Bad: refused by the maintainer. OpenCode lacks tools Claude has on the same server, and a child's answers can differ from the host's.

### 3. The desktop's whole registry

- Good: the least new code: only the folder, the modes and the uid change.
- Bad: plain commands would still run in the child, on its own index, with every fallback handler still live. The second half of the problem stays.
- Bad: a wider surface (`open`, `active`, each feature's internal commands), each needing its own argument for uid 1000.

### 4. A stdio bridge per chat

- Good: no socket. A pipe is private to the processes that inherit it, with no token.
- Bad: one OpenCode server runs every chat, and it starts `writer mcp` and the plugin's `writer tool` itself, so the host has no pipe to give a chat. Handing one to the shared server gives every descendant the same access with no peer identity to check.
- Bad: nothing for `writer` in the shell.

### 5. In-band only

- Good: the strongest binding: the call arrives on the chat's own channel. It is what Claude uses.
- Bad: OpenCode's HTTP API has no such channel. This is option 2 for OpenCode, and leaves `writer` in every shell on the child's state.

### 6. TCP on loopback

- Good: works where a shared folder does not.
- Bad: no peer uid or pid, so checks 1, 4 and 5 are impossible. An online sandboxed Python run can reach localhost (`ST/pysandbox/policy.rs`), so can any user of the machine, and only a token readable by every agent process would be left. An abstract Unix socket has no file permissions either.

## For review

1. **The cross-user program check** (section 3). The chosen helper keeps every rule of the desktop and adds no privilege. The alternatives are to give the host `CAP_SYS_PTRACE`, which lets it read any agent process's memory, or to drop the program check on a host and rely on the tree, the key and D6.
2. **Plain commands are tied to a live chat's process tree, not to a chat key** (section 3), because OpenCode's shared server has none to give. The alternative, refusing plain commands without a key, would leave OpenCode's `writer mcp` and shell on the child's own state.

## More Information

- **2026-12-31, superseded in part, before it was built.** With [one user under s6-overlay](2026-12-31-run-the-server-image-under-s6-overlay-with-one-user.md) the desktop's own socket serves a server's agents: [all of Writer's tools](2026-12-31-give-every-agent-on-a-server-all-of-writers-tools-over-the-desktops-own-route.md). The goal, the caller checks of section 3 and the tests that are not about a second uid stand. The second endpoint, its two commands, the helper across users and "the child runs no handler" do not.
- Revisit when OpenCode gains a per-chat tool channel (then in-band replaces the plugin's route), or when each agent on a server gets a uid of its own (then keys become secrets between agents).
- The desktop rule that the chat's process tree and D6 decide, not the key alone, is explained in [deliver Writer's tools as each backend's own plugin](2026-12-02-deliver-writers-tools-as-each-backends-own-plugin-with-mcp-as-one-route.md). Claude's channel is in [serve Writer's tools to Claude in-process](2026-12-15-serve-writers-tools-to-claude-in-process-over-the-chats-stream-json-channel.md), and OpenCode's shared server in [add OpenCode as an agent backend](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md).
- **2027-01-01, what "the caller checks of section 3 stand" means.** They stand in the form the desktop's socket has them: every command needs the token and the same user (`ST/ipc/server.rs`, `admit`), and the chat, process tree, program and tool call are checked for a chat-bound command only (`ST/ipc/registry.rs`). A plain command is not tied to a live chat's process tree, as question 2 above proposed.
