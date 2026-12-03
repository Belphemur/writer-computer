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
