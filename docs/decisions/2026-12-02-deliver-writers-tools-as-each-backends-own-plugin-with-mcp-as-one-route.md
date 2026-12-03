---
status: accepted
date: 2026-12-02
decision-makers: Writer maintainers
---

# Deliver Writer's tools as each backend's own plugin, with MCP as one route

Decided with the maintainer on 2026-12-02. It was first drafted in auto mode, then revised the same day after a gap analysis the maintainer approved: MCP first for Claude, with the fallback only on a detected failure, and native plugin tools for OpenCode's chat-bound tools only.

- Refines [Give agents Writer's own instructions and deny the shell commands a Writer tool replaces](2026-12-01-give-agents-writers-own-instructions-and-deny-the-shell-commands-a-writer-tool-replaces.md) and its "blocked MCP server" addendum.
- Uses the session bundle of [Give Writer's skills to every agent session](2026-12-01-give-writers-skills-to-every-agent-session-through-its-backend-adapter-and-migrate-the-vault-copies-out.md).
- Uses the hook of [Gate every agent shell call](2026-12-02-gate-every-agent-shell-call-through-one-writer-decision-before-it-runs.md).

## Context and Problem Statement

In an organization whose managed Claude policy keeps an **allowlist** of MCP servers that doesn't include `writer`, a chat had none of Writer's tools. Claude's stderr said "MCP server blocked by enterprise policy: writer", and Writer only logged `writer-server-blocked`. The agent:

- searched for `mcp__writer__run_python` and found nothing;
- found shell Python denied (the default);
- did not take the one-line fallback in the system prompt ("If a `writer` tool is missing, run the same command in the shell");
- gave up.

The new tools that are `mcp_only` (`ask_user_for_secret`, `list_secrets`, `skill_create`, `skill_update`, `skill_run`) have no shell route at all, so in such an organization secrets and skills don't work.

The maintainer, 2026-12-02: "That why the tool should be provided as proper claude and opencode plugin, not just MCP".

What each backend offers:

- **OpenCode plugins** are JS modules named in the config's `plugin` list. They can define real tools (`tool({ description, args, execute(args, ctx) })`), and each call's context carries `sessionID`. These are not MCP, so an MCP policy doesn't apply to them.
- **Claude Code plugins** (`--plugin-dir`) carry skills, commands, agents and hooks. Their only way to add a tool is an MCP server.

## Decision Drivers

- One registry of Writer's tools (`cli::registry` `CommandSpec`), whatever the route (DRY). The logic stays in Rust.
- Every backend gets every tool, whatever MCP policy is in force.
- **Respect the organization's policy.** Writer never re-registers its MCP server under another name, or in a plugin's `.mcp.json`, to get past a block. The routes Writer uses are its own CLI and the backend's native plugin tools, which the policy does not cover.
- The chat binding and the in-app approvals (secrets ADR, Skills ADR) hold on every route.

## Decision Outcome

1. **MCP stays the route wherever it works.** It gives the agent typed arguments, tool rows and the permission flow, without shell quoting. Each `CommandSpec` has exactly **one** route in a given session:
   - **Claude:** MCP while Writer's server is connected; the `writer` CLI in the shell only when Writer detects it is not (point 2).
   - **OpenCode:** MCP through codemode for every tool, except the **chat-bound** ones (point 3). Codemode stays for token economy.

   `mcp_only` becomes `agent_only`: the command is refused from a shell Writer did not start for a chat, and served on any route that carries the chat.

2. **Claude: detect, then fall back.**
   - **The trigger is the server's status in `system/init`.** Its `mcp_servers` list gives `writer` a status, and any status other than connected triggers the fallback, whatever the cause: an allowlist or denylist, a crash, a missing launcher, a timeout.
   - The stderr line "MCP server blocked by enterprise policy: writer" only picks the wording ("blocked by your organization's policy" or "failed to start"). Stderr text changes between Claude versions, so it never triggers anything alone.
   - Both cases are pinned by golden fixtures: a recorded real `init` with `writer` connected, and a fake Claude reporting it blocked.
   - **When the fallback is on**, Writer:
     - adds a note to the turn in progress, or to the next one if the first has already gone out. The system prompt is fixed at spawn, before `init` arrives, so the note can't go there. The note says: "Writer's tools are not available as tools in this session (<reason>). Use the same commands in the shell: `writer run_python code=- <<'EOF' … EOF`, `writer list_secrets`, `writer ask_user_for_secret name=… reason=…`, `writer skill_run skill=… script=…`". It is generated from the registry for the tools in force;
     - shows you one quiet line in the chat: "Writer's tools run through the `writer` command in this chat (<reason>)."
   - **`WRITER_CHAT=<chat id>`** is set in the Claude process's environment, alongside `WRITER_VAULT`, so the agent's shell inherits it and `writer` reads it as the call's chat. Like the chat argument, it isn't authentication: every process the agent starts can see it, and the in-app digest and card remain the guards.
   - **The server failing mid-session** may go unreported by Claude. The bundled skills (`writer-python`, `writer-skills`, `writer-cli`) always document both forms, the tool and the `writer …` command, so the agent can recover without the note.
   - **One route at a time.** While MCP is connected, the shell gate refuses `writer <agent-only tool>` in the shell, telling the agent to use the tool. It allows those commands only while the fallback is on. Until the shell gate lands, the same rule is a shell deny that is present only while MCP is connected.
3. **OpenCode: native plugin tools for the chat-bound tools only.**
   - The chat-bound tools are `ask_user_for_secret`, `list_secrets`, `skill_create`, `skill_update`, `skill_run`, and `run_python_online` with `secrets`. They need the chat, and a native plugin tool's context carries `sessionID`.
   - At each server start, Writer writes `writer-tools.js` into the per-server folder in the app data dir. It's generated from the registry (names, descriptions, argument schemas) and lists only those tools. Each `execute` calls the `writer` launcher with the arguments and the chat mapped from `ctx.sessionID`, and returns the output. The file holds no logic beyond that.
   - It's written atomically and rewritten at every start. Writer checks its hash right before the server starts, because the agent's shell can write to the app data dir. It's never written to the vault or `~/.config/opencode`.
   - These tools are removed from the MCP list for OpenCode, so each has one route. The rest stay on MCP through codemode.
   - Writer's OpenCode permission answers (`modes.rs`) and the tool kinds (`tool-kinds.ts`, the tool table) recognise the plugin tools by their names. Without that they would fall into "another tool: ask".
   - `route_shared` (the one running chat) is removed for these tools, since the session id names the chat.
   - **Pin it first:** a contract test against the pinned OpenCode version, plus a probe with the real `opencode` in the isolated launcher with free models. They show that a plugin loads from a path in the config, that its tools are listed, and that `execute` gets `sessionID`. If the version can't load a path plugin, keep those tools on MCP with `route_shared`, and record it.
4. **The UI for shell-route calls.**
   - A `writer <command>` shell call is shown as a "Writer (via shell)" tool row, with the command's kind and arguments parsed from the registry, not as a generic shell row.
   - The cards it opens (review, secret, run) sit under that row. When a card can't be tied to a row, it stands alone in the chat.
5. **Python guidance names the shell form too.** The `RUN` line in `features/python/rust/guidance.rs` adds "if the tool is missing, `writer run_python code=- <<'EOF' … EOF`". The shell deny of Python never matches `writer run_python`.
6. **A stable launcher path for admins.** Allowlists can match a server by its command, and the launcher's path changes between the dev bundle, `/Applications` and updates. So Settings > Agent shows the exact MCP server entry to send to an admin (name `writer`, command, arguments), with Copy. Writer keeps one stable launcher path that survives updates, the CLI install link the app already maintains, and uses it for the server's command.
7. **Respect the policy.** No code path registers Writer's MCP server under another name, or in a plugin's `.mcp.json`, to get past a block. That is pinned by a test over the wiring.

### Consequences

- Good: in an organization that doesn't allow Writer's server, secrets, skills and Python still work, through Writer's own CLI and without getting around the policy. Where MCP works, nothing changes for Claude.
- Good: OpenCode's chat-bound tools know their chat, so the ambiguity refusal goes away. Codemode's token economy stays for everything else.
- Bad: Claude's fallback uses shell commands, which means less structured arguments. The "via shell" row and its cards keep the UI readable.
- Bad: a note can only reach the agent from the first turn on, so a fast first reply may miss it. The skills' static shell form covers that.
- Neutral: one generated JS file per OpenCode server, in the app data dir.

## Implementation Plan

- **Order:** after the secrets-hardening and Skills-fix lanes land, together with or just before the shell gate. Point 2's "one route" rule needs the gate, or its stopgap deny.
- **Affected paths:**
  - `src-tauri/src/cli/{registry.rs, mcp.rs, mod.rs}` (`agent_only`, `WRITER_CHAT`)
  - `src-tauri/src/agent/{claude_stream.rs (init's mcp_servers status), stdio_transport.rs, runner.rs, writer_prompt.rs, env.rs, mcp_wiring.rs}`
  - `features/opencode/rust/{config.rs, servers.rs, transport.rs, modes.rs}` and a new generator, `plugin_tools.rs`
  - `features/agent/web` (the "via shell" row, standalone cards, the fallback line, Settings > Agent server entry with Copy)
  - `features/python/rust/guidance.rs`
  - the bundled skills (bump `BUNDLE_VERSION`)
  - specs: `native-agent-spec.md`, `opencode-backend-spec.md`, `agent-python-sandbox-spec.md`
- **Patterns to follow:** the registry as the one source; golden fixtures for `init`; atomic files in app data; the isolated OpenCode launcher for probes; scrubbed fixtures.
- **Patterns to avoid:**
  - triggering on stderr text alone;
  - two routes for one tool in a session;
  - renaming or re-wrapping the MCP server;
  - logic in the generated JS;
  - writing OpenCode's or Claude's own config;
  - a second argument schema written by hand.

## Verification

- [ ] An `init` with `writer` not connected turns the fallback on: the note reaches the agent in the turn in progress or the next one, and the line shows in the chat. With `writer` connected, there's no note and no shell route for agent-only tools.
- [ ] A fake Claude whose stderr has the policy line but whose `init` says connected doesn't fall back.
- [ ] `writer run_python`, `list_secrets`, `ask_user_for_secret` and `skill_*` work from a Writer-started shell with `WRITER_CHAT` while the fallback is on, and are refused without it, or while MCP is connected.
- [ ] OpenCode: the generated plugin lists exactly the chat-bound tools, and `execute` maps `sessionID` to the chat (probe and contract test). Those tools are missing from the MCP list, the rest stay on codemode, the hash is checked before start, and `modes.rs` answers them by name.
- [ ] A `writer …` shell call shows as a "Writer (via shell)" row with its cards.
- [ ] Settings > Agent shows the server entry, with Copy, using the stable launcher path.
- [ ] No code path registers Writer's MCP server under another name.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check` and `node scripts/check-adr.cjs --dir docs/decisions` pass.

## Notes from the first review (2026-12-02, decided in auto mode, review)

A review of the first implementation found a chat id with no authority behind it, an unstable server entry, a TypeScript shell parser, and a plugin folder that followed links. These notes record what was decided, in auto mode, for the maintainer to review. They refine the Decision Outcome above; they do not reopen it.

- **D1, a chat capability (decided in auto mode, review).** A chat id is written in the vault's chat files and shown in the pane, so a call that carries only an id proves nothing. Every process Writer starts for a chat gets a random key next to the id. Claude: two keys per process start, one in the environment of Claude itself (`WRITER_CHAT_KEY`, which its shell inherits) and one in the `env` of the chat's MCP server entry, which reaches Claude in a private config file and not in an argument (D4), so the app tells the route from the key and not from a flag the client sets (the shell's key opens the chat only while the MCP server is not connected). OpenCode: one key per server start, kept in a private file for the plugin (see D4) and held by the app for the sessions of that server. The key is never written into the vault or a log, and its Debug output is empty; where it is written to a file at all, D4 says how. The app serves a chat-bound call only when the id (or the session) AND the key match, compared in constant time; an id that is no chat, another chat's key and a missing key are refused with the same words. There is no "the chat whose turn is running" any more: a call naming no chat is refused. Residual: the same user's other processes can read an environment or an argument list, so the key defends against a chat id forged from the vault's content, not against a process that inspects another of the same user.
- **D2, a stable administrator entry (decided in auto mode, review).** The server's argv is exactly `[<app data>/bin/writer, "mcp"]`. The vault, chat, key and the native switch go through the entry's `env` (`WRITER_VAULT`, `WRITER_CHAT`, `WRITER_CHAT_KEY`, `WRITER_MCP_NATIVE`), which `writer mcp` reads; the server is never marked as the shell route. So the entry is the same for every vault and chat, and an allowlist that pins the exact command matches. Settings shows that one entry (name, command, args), with no vault path and no placeholder.
- **D3, Rust reads the shell command (decided in auto mode, review).** A `writer ...` shell call is classified once, in Rust, with the shell scanner behind `bash_rules::split` and `cli::args::parse`; the tool event carries it as `writer_command`. The web side only renders it, and its own tokenizer is deleted. Only a bare call counts: one segment, no expansion or redirection, no `VAR=` before it, the program exactly `writer` or the launcher's exact path, an optional heredoc for a `key=-` script. Anything else is a plain shell row.
- **Plugin folder (review finding).** The plugin's folder is looked at with `symlink_metadata`; a link or a file in its place is removed itself, never its target, and a real folder is made. Residual risk, recorded in the OpenCode spec: a process of the same user can still swap a link in between the check and the read; the folder is checked before the launch and once more before the server's first location-scoped call, and a start whose plugin changed in between is refused. The config's `options.hash` is renamed `reloadKey`: it only makes a changed plugin a changed config, it checks nothing.
- **A pending server is undecided.** `pending` in Claude's `init` (a slow start) changes nothing: no note, no line, no shell route. A later `init` or a re-check that lists Writer's server settles it, and a server that comes up after a failure closes the shell route again.
- **Probe correction.** OpenCode's v2 config key is `plugins` (not `plugin`), and a configured local plugin must be a directory.
- **D4, keys never sit in an argv or a command's reach (decided in auto mode, review; 2026-12-03).** A key in an argument list can be read by any process of the same user with `ps`, and a key in an environment the agent's shell inherits can be used to open an "Always allow" the person gave for the agent's own tool route. So: (1) Claude's `--mcp-config` JSON, which holds the server entry's `env` and so the chat key, goes to a file (`<app data>/agent-run/`, a 0700 folder, the file 0600), is passed to Claude by path and is deleted when `init` arrives (the folder is removed and made again at every start without being listed, and Writer deletes only the paths it recorded; a link planted in its place is removed as a link, never its target). No argv element holds a key. (2) OpenCode's key is not in the server's environment at all: it is written to a 0600 `tool-key` file in the plugin's own folder, which the plugin reads when it loads and hands to the `writer tool` it starts; `ensure` makes or repairs that folder as a plain folder (a folder that holds anything but the generated plugin, or is not a plain folder, is removed as a whole and made again, never by deleting paths joined under it, so a link inside it is never followed). The probe's environment holds no key either. (3) A call that reached the app by the shell route and uses secrets (`run_python_online`, a skill that names secrets) always shows its card: "Always allow" never covers the shell route, because the shell's key sits in an environment every process of the agent can read; a one-shot approval for exactly that call still counts. (4) A shell command that carries a script (`writer run_python code=- <<'EOF'`) is a bare Writer call only with a single-quoted heredoc tag: any other tag lets the shell expand the body, so the script shown would not be the script run. Residual, said plainly: an agent that has a shell can read the keys in its own environment. The keys defend against a chat id forged from the vault's content and against a process that never saw the environment, not against the agent's own shell; that is why the shell route is never covered by a standing approval.
- **D5, a call is bound to the process that made it (decided in auto mode, review; 2026-12-03).** Keys are a secret a same-user process can still read (a file, an environment, `ps -E`). So the socket also reads the peer's pid (`LOCAL_PEERPID` on macOS, `SO_PEERCRED` on Linux, both through the stream's peer credentials) and walks its ancestry with libc only (`proc_pidinfo` and `proc_pidpath` on macOS, `/proc/<pid>/stat` and `/proc/<pid>/exe` on Linux, at most 32 levels). The Agent route (Writer's MCP server, OpenCode's plugin tool) is served only to a process whose parent is the chat's own backend process (the `claude` pid the session holds, or OpenCode's server pid) and whose executable is Writer's launcher. The Shell route is served only to a descendant of that backend pid; a direct launcher child is also allowed for it, because a shell may run its single command by `exec`, so for that one case the key alone tells the server from the command, and the key is what the Agent route cannot be reached with from the shell. The keys stay a second factor: a call needs the right process AND the right key. A call from chat A's tree carrying B's id and keys is refused with the same words as a wrong key. If anything cannot be read (no pid, no launcher known, a process gone, a table that errors, a loop, a chain over the cap) the call is refused: it fails closed. One function, `ipc::peer::allowed`, holds the rule over a `Processes` port, tested on a fake process table; the real table is `SystemProcesses`. While the agent's MCP server is still starting, a shell call is told "Writer's tools are still starting; try again in a moment." What remains, said plainly: a same-user process outside every chat's process tree can still read files and the keys wherever they sit, but it can no longer act as a chat; inside a chat's own tree the agent's shell can still read that chat's keys and use the Shell route, which no standing approval covers (D4). What the real trees show (probe 2026-12-03, Claude Code 2.1.334 on macOS, a fresh temp HOME, a fake local Messages API, a synthetic key; scrubbed in `src-tauri/src/ipc/fixtures/claude-tree.json`, read by a test): the MCP server given in `--mcp-config` is a direct child of the `claude` process; a Bash tool command runs under the user's shell, which is itself a direct child of `claude` (no wrapper, helper or sandbox level), and an `exec`'d command is a direct child; the whole tree is three levels deep (claude, shell, command). So the rule holds for Claude as written. OpenCode's tree was NOT probed (the run of the real server against its hosted free model was not permitted in this session): the rule takes one more input, `agent_levels` (1 for Claude, 3 for OpenCode, unmeasured), so the plugin host's possible extra levels cannot refuse every tool call; for OpenCode the process tree only gates, and D6 decides. A process start fingerprint is taken at accept (macOS `pbi_start_tvsec/usec`, Linux field 22 of `/proc/<pid>/stat`) and compared in the walk, so a pid reused between the two is refused. The Shell route is open to any descendant on purpose (it needs the shell key and every card still shows, D4).
- **D6, an OpenCode plugin call is bound to a running tool part (decided in auto mode, review; 2026-12-03).** OpenCode runs one server for every chat, its shell may `exec` one command as a launcher child of the server, and the plugin's key file can be read with `cat`, so neither the process tree nor the key tells the plugin's `writer tool` from a `writer` command in the agent's shell. What does: the plugin runs inside a tool call. The plugin passes the call id (`context.id`, the `id` of the tool part in the server's `session.tool.*` events and the `source.id` of its permission request) as `writer tool call=<id>`. The call is also bound to what it IS, and the app decides that itself: it recomputes the tool and a digest from the socket request's own command and arguments (`ipc::call_digest::digest_of_request`, over the `tools` binding each chat-bound `IpcCommand` carries in its own feature's declaration (the tool, the selector when a command serves two, the arguments it forwards, the normalisation of the secret names or the trimmed name, the same on both sides; core names no feature's command and reads the bindings through the registry; canonical JSON with sorted keys, prefixed by the tool name, SHA-256, pinned by tests, and a test that walks the registry: every chat-bound tool has a binding, its command is registered, its keys are parameters), and from the stream's part (`digest_of_input`). Nothing the client claims about the tool or its input is read. The app serves the call only when its own OpenCode event stream showed, for that session, a running `writer_*` tool part with exactly that id, whose name and input (`session.tool.called`, or `input.ended`) give the same tool and digest, whose permission (if the stream showed one asked) was answered `allow`, `once` or `always` (a pending or refused one is not served), and that was not served yet (`opencode/rust/plugin_calls.rs`, fed from the stream in `server.rs`), and spends it: one use per call id. A shell has no such part, so it is refused with the words of a wrong key; a part of another session does not authorise this one; a refusal for another reason (the process, the vault) spends nothing; a part the stream has not delivered yet is waited for up to one second, a spent one is refused at once. Fail closed: a part the stream missed (a gap in it) is not served, the tool fails and the model can call it again. The key file stays, but is now defence in depth: the call id decides. A refused plugin call gets its own words ("Writer could not match this call to a running tool call; try again") and one `opencode` warning without ids, so a stream gap or a wrong assumption shows instead of looking like a wrong key. The wait for a part the stream has not delivered yet is asynchronous (a `Notify` signalled by the stream, one second at most), never a blocked thread. Residuals, said plainly: who receives the output of a served call is not bound, so a shell that wins the race against the plugin's own call with the exact input runs the same tool the model asked for and gets the output (the plugin's own call is then refused and the model can retry); in particular a shell polling the socket can race the plugin right after the `permission.replied` that approved a call and get that call's approved output, and the plugin's own call then fails visibly with the "could not match" message; and a shell command that runs while one of the session's plugin calls runs could present that call's id, but it must learn the id and the exact input from the server's API, which needs the server password its shell does not have. For OpenCode the process tree (D5, three levels, unmeasured) is only a coarse filter and D6 is the real gate. Not verified without a real window: that `context.id` is the part's call id (the permission request's `source.id` is, in the recorded events), that the part starts before the plugin runs, and that the input the plugin receives is the input the stream shows (a host that fills defaults would change the digest and refuse the call with the visible message above).

## Addendum (2026-12-03, decided with the maintainer): a skill's script runs with skill_run on both routes

**Trigger.** In a chat where the organization blocks Writer's MCP server, the agent ran a vault skill (`/jira-api`, written for outside Writer, its SKILL.md says `uv run --with requests scripts/jira.py`) as inline Python, so every call asked for approval and the skill's "Always allow" never applied. Three gaps let that happen:

- the skills line of the system prompt said "Run a skill's script with skill_run, never from the shell", which reads as a contradiction on the shell route, where `skill_run` is `writer skill_run` in the shell;
- the route note (point 2) listed commands but did not say how a skill's script runs;
- nothing said that Writer's rule beats a skill's own run instructions.

**Decision.**

1. **One rule, true on both routes.** The skills guidance (`features/skills/rust/guidance.rs`, `ALWAYS`) says a skill's script runs only with `skill_run`, never by running its file with `uv`, `python` or `bash`, even when the skill's own text says to. It names no shell form. That form is written only where it is gated: the launcher-gated `CLI_FALLBACK` line and the route note. OpenCode has no shell route, and the form would be a dead end there.
2. **The route note names it, from the registry and the feature.**
   - The note's command forms are generated from the registry. Only one parameter per command, the one that carries program or long text, takes stdin (`key=- <<'EOF'`); the others are `key=…`. That way every listed form works: before, `skill_run`, `skill_create` and `skill_update` were listed with two stdin parameters.
   - The skills sentence is contributed by the Skills feature through its guidance (a route hint collected under the same switch as its tools), never written in core. Core's `tool_route` names no feature command and matches no text.
3. **The note reaches the first turn that can carry it.** The system prompt is fixed at spawn and `init` can arrive after the first message has gone out. The note then rides the next message, as point 2 already says. A runner test pins that a note held back from a turn that went out before `init` is sent with the next one, and only once per chat.
4. **The bundled skills keep the same words.** `writer-skills` and `writer-cli` already document the shell form. They change only where they contradict the rule, and then `BUNDLE_VERSION` is bumped.

**Non-goals.**

- Rewriting a skill's own text: the "Migrate N skills" button (skills ADR, addendum "skills written for outside Writer") does that, through `skill_update` and its card.
- Catching a shell command that runs a skill's script directly. The shell gate's rewrite to `skill_run` (shell-gate ADR addendum) does that.
- Putting the route in the system prompt: it isn't known at spawn.

**Implementation plan.**

- **Affected paths:**
  - `features/skills/rust/guidance.rs`
  - `src-tauri/src/agent/tool_route.rs` (`note`, `shell_forms`)
  - `src-tauri/src/agent/runner.rs` (`route_note`), `runner_tests.rs`
  - the bundled skills, only if needed
  - `SPECs/native-agent-spec.md` "Tool routes", `SPECs/agent-skills-spec.md`
- **Patterns:** the registry is the one source of what the note names; the prompt stays within the length budget that `writer_prompt.rs`'s worst-case test pins.

**Verification.**

- [ ] The skills guidance names `skill_run` and no shell form, and no longer says "never from the shell".
- [ ] Every form in the route note, from the real `shell_forms`, has at most one stdin parameter. `skill_run`'s form is `writer skill_run skill=… script=…`.
- [ ] The skills route hint is in the note only with Skills on, and `agent/tool_route.rs` names no feature command.
- [ ] A note whose turn went out before `init` goes with the next message, once per chat.
- [ ] A budget test renders the worst-case prompt with the real guidance of every feature, and it fits.
