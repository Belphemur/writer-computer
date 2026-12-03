---
status: accepted
date: 2026-12-02
decision-makers: Writer maintainers
---

# Deliver Writer's tools as each backend's own plugin, with MCP as one route

Decided in auto mode by the lead, from the maintainer's words (2026-12-02); for review.

- Refines [Give agents Writer's own instructions and deny the shell commands a Writer tool replaces](2026-12-01-give-agents-writers-own-instructions-and-deny-the-shell-commands-a-writer-tool-replaces.md) and its "blocked MCP server" addendum.
- Uses the session bundle of [Give Writer's skills to every agent session](2026-12-01-give-writers-skills-to-every-agent-session-through-its-backend-adapter-and-migrate-the-vault-copies-out.md).
- Uses the hook of [Gate every agent shell call](2026-12-02-gate-every-agent-shell-call-through-one-writer-decision-before-it-runs.md).

## Context and Problem Statement

In an organization whose managed Claude policy blocks the MCP server `writer`, a chat had none of Writer's tools. Claude's stderr said "MCP server blocked by enterprise policy: writer", and Writer only logged `writer-server-blocked`. The agent:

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

1. **One registry, three routes.** Each `CommandSpec` is served through:
   - **MCP**, where it is allowed (as today);
   - **an OpenCode plugin tool**;
   - **the `writer` CLI in the shell** for Claude when MCP is blocked.

   `mcp_only` becomes `agent_only`: the command is refused from a shell that Writer did not start for a chat. It is served on any route that carries the chat.

2. **OpenCode: Writer's own plugin.**
   - At start, Writer writes `writer-tools.js` into the per-server folder in the app data dir, which already holds the session config.
   - It's generated from the registry: names, descriptions, argument schemas, kinds.
   - Each tool's `execute` calls the `writer` launcher (the same binary as the MCP server) with the arguments and `chat=<ctx.sessionID mapped to the Writer chat>`, and returns its output.
   - The file holds no logic beyond that mapping. It's listed in the config's `plugin` list and written atomically, never into the vault or `~/.config/opencode`.
   - When the plugin is in force, the MCP server is not wired for OpenCode, so each tool has one route.
   - `route_shared` (the single running chat) is no longer needed for these tools; the session id names the chat.
   - Pin it first: a contract test against the pinned OpenCode version, plus a probe with the real `opencode` in the isolated launcher with free models. Together they show that the plugin loads from a path in the config, that a tool is listed, and that `execute` gets `sessionID`. If the version can't load a path plugin, keep MCP for OpenCode and say so.
3. **Claude: the shell route, made first class.**
   - Writer sets `WRITER_CHAT=<chat id>` in the environment of the Claude process it starts, alongside the existing `WRITER_VAULT`, so the shell the agent runs inherits it. `writer` reads it as the call's chat. Like the chat argument, it isn't authentication: the digest and the in-app card are the guards.
   - When Writer reads `writer-server-blocked` (at spawn, from stderr), it:
     - gives the agent a one-time note at the head of the turn: "Writer's tools are blocked by your organization's Claude policy. Use them in the shell: `writer run_python code=- <<'EOF' … EOF`, `writer list_secrets`, `writer ask_user_for_secret name=… reason=…`, `writer skill_run skill=… script=…`". The note is generated from the registry for the tools in force;
     - shows the user a quiet line in the chat: "Your organization blocks Writer's tools for Claude; the agent uses the `writer` command instead."
   - The bundled skills (`writer-python`, `writer-skills`, `writer-cli`) always document both forms: the tool, and the `writer …` command.
   - The shell gate lets `writer <agent tool>` through, and it keeps refusing shell Python.
   - Cards opened by a shell call appear in the chat as their own card (no tool row). The same in-app ticket and approval apply.
4. **Python guidance names the shell form too.** The `RUN` line in `features/python/rust/guidance.rs` adds: "if the tool is missing, `writer run_python code=- <<'EOF' … EOF`". The shell deny of Python never matches `writer run_python`.

### Consequences

- Good: secrets, skills and Python work in an organization that blocks Writer's MCP server, without getting around its policy.
- Good: OpenCode gets real tools with the chat in each call, so the ambiguity refusal goes away.
- Bad: for Claude in a blocked organization the tools are shell commands. That means less structured arguments, and a card shown in the chat rather than under a tool row.
- Neutral: a generated JS file per OpenCode server, in app data.

## Implementation Plan

- **Order:** after the secrets-hardening and Skills-fix lanes land; together with, or just before, the shell gate.
- **Affected paths:**
  - `src-tauri/src/cli/{registry.rs, mcp.rs, mod.rs}` (`agent_only`, `WRITER_CHAT`);
  - `src-tauri/src/agent/{stdio_transport.rs, runner.rs, writer_prompt.rs, env.rs, mcp_wiring.rs}`;
  - `features/opencode/rust/{config.rs, servers.rs, transport.rs}` plus a new generator `plugin_tools.rs`;
  - `features/python/rust/guidance.rs`;
  - the bundled skills (bump `BUNDLE_VERSION`);
  - `features/agent/web` (a card without a tool row, the policy line);
  - specs `native-agent-spec.md`, `opencode-backend-spec.md`, `agent-python-sandbox-spec.md`.
- **Patterns to follow:** the registry as the one source; atomic files in app data; the isolated OpenCode launcher for probes; fixtures scrubbed.
- **Patterns to avoid:**
  - renaming or re-wrapping the MCP server to pass a policy;
  - logic in the generated JS;
  - writing OpenCode's or Claude's own config;
  - a second argument schema by hand.

## Verification

- [ ] With a fake Claude that prints the policy warning, the agent's first turn carries the note listing the shell forms, the chat shows the line, and `writer run_python` from that shell works with `WRITER_CHAT`.
- [ ] `ask_user_for_secret`, `list_secrets` and `skill_*` work from a Writer-started shell with `WRITER_CHAT`. Without it they're refused.
- [ ] OpenCode: the generated plugin lists every tool in force, `execute` maps `sessionID` to the chat (probe plus contract test), and no MCP server is wired then.
- [ ] No code path registers Writer's MCP server under another name.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check` and `node scripts/check-adr.cjs --dir docs/decisions` pass.
