---
status: accepted
date: 2026-12-15
decision-makers: Writer maintainers
---

# Serve Writer's tools to Claude in-process, over the chat's stream-json channel

Decided with the maintainer on 2026-12-15.

- Supersedes in part [Deliver Writer's tools as each backend's own plugin, with MCP as one route](2026-12-02-deliver-writers-tools-as-each-backends-own-plugin-with-mcp-as-one-route.md): point 7 ("Respect the policy") and point 6 (the administrator entry) for Claude, the stdio launch of point 1, the startup check of its 2026-12-04 addendum, and D1, D4 (1) and D5 for Claude's Agent route. Its shell route (point 2), the cards (D7, D8) and everything about OpenCode stay.
- Refines [Hand Writer's MCP server to every agent backend through its adapter](2026-11-19-hand-writers-mcp-server-to-every-agent-backend-through-its-adapter.md): `Launch` gets one more variant.
- Keeps [Serve the `writer` CLI as an MCP server to the agent](2026-11-19-serve-the-writer-cli-as-an-mcp-server-to-the-agent.md): `writer mcp` stays, for OpenCode and for agents Writer does not start.
- Spec: [`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md) "Tool routes".

## Context and Problem Statement

Writer hands Claude its tools as a stdio MCP server: Claude starts `writer mcp` as a child, and that child calls the app back over the local socket for anything that needs the app (cards, secrets, Python, skills). Three costs follow:

- **A policy can take every tool away.** An organization's MCP allowlist that does not name `writer` blocks the server, and the chat falls back to `writer …` commands in the shell: less structured arguments, a second rendering of every instruction, a route memory and a startup check.
- **The chat has to be proven.** The server is a separate process, so the app needs a chat key in a private config file (D1, D4) and a walk of the process tree (D5) to know which chat a call belongs to.
- **The protocol is fixed at one request, one text reply.** Progress, cancelling, a changed tool list and non-text results all need the app, which the child reaches only through the socket.

Claude Code's stream-json protocol has a second way to serve MCP tools: the host names a server in its `initialize` control request (`sdkMcpServers`), and the CLI then sends that server's JSON-RPC messages to the host as `control_request` lines of subtype `mcp_message` on the chat's own stdout, and reads the replies from stdin. This is how the Agent SDK serves in-process tools.

The maintainer, 2026-12-15: "We should build the sdk server, the blockage is only temporary, but sdk is the safer route for us, more extendable and more feature to build."

### What was probed (Claude Code 2.1.346, macOS, 2026-12-15)

Policy probe on the maintainer's machine, no model call (`-p`, stream-json, `--strict-mcp-config`, `--no-session-persistence`, `mcp_status`):

- a stdio server named `writer`: stderr "MCP server blocked by enterprise policy: writer", `mcp_status` lists nothing;
- an in-process server named `writer`: no warning, `mcp_status` gives `{"name":"writer","status":"connected","transport":"sdk","scope":"dynamic","source":"sdk","tools":[…]}`.

Protocol probes in a fresh temp `HOME` and `CLAUDE_CONFIG_DIR`, against the fake model (`shared/capture/fake_model.py`):

- **Naming the server in `initialize` is enough.** `{"subtype":"initialize","sdkMcpServers":["writer"]}` with no `--mcp-config` connects it. `system/init` lists `{"name":"writer","status":"connected","source":"sdk"}` and the tool `mcp__writer__ping`.
- **Order.** The CLI sends the server's MCP `initialize` as an `mcp_message` BEFORE it answers the control `initialize`; then `notifications/initialized` and `tools/list`.
- **Shapes.** Request: `{"type":"control_request","request_id":R,"request":{"subtype":"mcp_message","server_name":"writer","message":<JSON-RPC>}}`. Reply: `{"type":"control_response","response":{"subtype":"success","request_id":R,"response":{"mcp_response":<JSON-RPC reply>}}}`. A notification is answered too, with `{"jsonrpc":"2.0","result":{}}` and no `id` (a reply with `"id":null` left the server unlisted).
- **A call.** `tools/call` carries `_meta: {"claudecode/toolUseId": "<the tool_use id>", "progressToken": N}`. The reply's `content` reaches the model as the `tool_result`.
- **A slow call.** A call answered after 110 s still delivered its result; the CLI emits a `tool_progress` line every 30 s meanwhile.

Not probed: two calls in flight at once; a sub-agent (`--agents`) seeing the tools; whether a later Claude version applies the allowlist to this transport.

## Decision Drivers

- One registry of tools and one JSON-RPC handler, whatever the transport (DRY).
- A call's chat is known from where it arrives, not from a secret that has to be kept.
- Room for progress, cancel, a live tool list and richer results without a second process in the way.
- No new dependency: the protocol stays hand-written.
- Every chat has Writer's tools.

## Considered Options

- **A. The app serves the tools in-process**: the transport answers `mcp_message` with the one handler, and a tool runs inside the app.
- **B. Writer starts a `writer mcp` child itself and relays `mcp_message` to its pipes.** `serve` is untouched and a handler's failure stays out of the app. Rejected: it keeps a process per chat, the socket hop and a proof of the chat (the child's pid in place of the key), and progress or cancel would still cross two hops.
- **C. Keep the stdio server and wait for the allowlist.** Rejected by the maintainer: the tools depend on each organization's policy, and nothing gets simpler.

## Decision Outcome

Chosen option: **A**.

1. **Claude's route for Writer's tools is an in-process server named `writer`.** The Claude transport names it in `initialize` (`sdkMcpServers: ["writer"]`), answers its `mcp_message` requests, and no longer hands Claude a stdio entry: no `--mcp-config` for Writer's server, no key-bearing config file, no `agent-run/` file for it. The name and the tool names (`mcp__writer__<tool>`) do not change, so the prompt, the roles, the `--allowedTools` rules and the tool rows are as before. The user's own MCP servers are untouched (never `--strict-mcp-config` in a chat).
2. **Always served (the maintainer's decision; reverses point 7 of 2026-12-02).** Writer serves the in-process server whatever a policy says about a stdio server named `writer`, and runs no check of that policy. The server keeps the name `writer`: nothing is renamed to hide it. This is the position that ADR already takes for OpenCode's native plugin tools: the tools are the host app's own. Recorded plainly: with 2.1.346 an allowlist does not cover this transport; an administrator who meant to block Writer's tools is not obeyed; a later Claude version may cover it, and point 5 is what happens then. The rule that remains, pinned by a test: Writer registers one server, named `writer`, on one transport per chat, and never a second copy under another name or in a plugin's `.mcp.json`.
3. **One handler, two transports.** `cli::mcp` keeps the JSON-RPC handler (`handle`: `initialize`, `ping`, `tools/list`, `tools/call`, notifications). The stdio loop (`serve`) is one transport; the in-band one is a function of the same module that takes one message and returns the reply or nothing. No second tool list, schema or validation.
4. **A tool runs inside the app, and its chat is the chat whose pipe carried the call.**
   - The handler is given an `Env` built for that chat (vault root, chat id), never read from the process environment. `Env::from_vars` and `AgentCall::from_process` stay for the CLI.
   - **One seam for "ask the app".** Commands that reach the app today through `cli::cmd_app::send` (Python, skills, git, drawings, the core app commands) go through one port on `Env` (an `AppLink` trait object): the socket client in the `writer` binary, a direct dispatcher in the app. The direct dispatcher enters the same IPC command registry and `Host` the socket server dispatches to (`ipc/registry.rs`, `ipc/server.rs`), after the admission step, as route `ToolRoute::Agent` for that chat. No key, no peer pid: the call never left the app. No feature's command is named in core.
   - **Off the reader.** A call runs on the blocking pool (`commands::blocking` or the agent's own equivalent), never on the thread that reads Claude's stdout; a card wait is the existing async wait (D8). Replies are written through the transport's one stdin writer, so they interleave safely with user messages and permission answers. Several calls may be in flight; each reply names its `request_id`.
   - **Contained.** A panic in a handler is caught and answered as a tool error (`isError: true`, no detail of the note or arguments), and the app goes on. A call whose chat ended or whose process was replaced is dropped without a reply to a dead pipe.
   - **The tool-use id** from `_meta["claudecode/toolUseId"]` is kept with the call and offered to the dispatcher, so a card can be tied to its row without guessing. Absent, behaviour is today's.
5. **The shell route stays, as the fallback for a server that is not connected** (the maintainer's decision). Its trigger is unchanged: Writer's server in `system/init` (or `mcp_status` while `pending`) with any status but connected, or absent from a fully parsed list. The stderr policy line still only picks the wording. `WRITER_CHAT` and the shell key (`WRITER_CHAT_KEY` in Claude's environment), the shell gate's "one route at a time" rule, the route note, the "via shell" row and D4 (3), D4 (4), D5 for the Shell route and D7 all stay.
6. **What goes away for Claude.**
   - The Agent-route chat key and its 0600 config file (D1, D4 (1)); the Agent arm of the process-tree rule for Claude (D5). OpenCode's plugin route keeps its own rules (D5 with `agent_levels`, D6).
   - The startup check (`BackendOps::route_probe`, `claude_stream::probe_args`): it tested the stdio entry. The live chat's `init`, and the existing half-second `mcp_status` poll while `pending`, settle the route.
   - Settings > Agent's server entry with Copy (point 6 of 2026-12-02) and the stable-launcher wording around it. The stable launcher path itself stays: the shell route and OpenCode use it.
7. **The route memory starts over once.** `agent-route.json` gets a `transport` field per backend entry (`"in-process"` for Claude). An entry without it, or with another value, is ignored and overwritten at the next settle, so a remembered "blocked" from the stdio days never renders a chat for the shell. A first spawn with nothing remembered is rendered for MCP and does not wait for any check.
8. **OpenCode is unchanged**: its `writer mcp` stdio entry, plugin tools and skills view.

### Planned follow-ups, not part of this change

Each needs its own change; this ADR only makes them possible. Named by the maintainer on 2026-12-15:

- a live tool list (`notifications/tools/list_changed` when a feature is switched mid-chat);
- richer results (images, structured content);
- progress for long runs through the call's `progressToken`, and cancelling a call on Stop;
- removing the shell key and process check once the fallback has proved unnecessary.

### Consequences

- Good: Claude chats have Writer's tools whatever MCP allowlist is in force; no child process, socket hop or key file per chat on the main route.
- Good: the chat of a call is a fact of the transport.
- Bad: tool handlers now run in the app's process. A hang holds a blocking-pool thread, and a bug there is the app's bug. Containment and the pool are the answer.
- Bad: Writer no longer follows an organization's MCP allowlist for its own tools in Claude chats. Said in the spec and the changelog.
- Bad: the `sdkMcpServers` control shape is an Agent SDK protocol detail, not a documented CLI flag. It is pinned by fixtures recorded from the real CLI, and the fallback covers a version that drops it.
- Neutral: two routes and two prompt renderings stay for Claude.

## Non-goals

- Any change to the tools, their names, arguments, cards or approvals.
- Any change to OpenCode, to `writer mcp` as a command, or to the shell route's rules.
- The follow-ups above.
- A new dependency (no MCP or Agent SDK crate).
- Detecting or reporting an organization's policy.

## Implementation Plan

Two phases; the second starts after the first is validated and reviewed.

### Phase 1: the in-process route

- **Affected paths** (`apps/desktop/src-tauri/src/` unless said):
  - `agent/claude_stream.rs`: map `control_request` / `mcp_message` to a typed item on `MapOutput` (server name, request id, message) and no longer to `unsupported_control_request` (the test `unsupported_control_requests_are_reported_for_an_error_reply` moves to another unknown subtype); an `mcp_message` for a server Writer does not serve is still answered with the unsupported error; `encode_initialize_hooks` and `encode_initialize` carry `sdkMcpServers` when the chat has the server; the reply encoder (`mcp_response`); remove `probe_args`.
  - `agent/stdio_transport.rs`: answer `mcp_message` from the first line on, including before the control `initialize` is answered; run the handler off the reader; one stdin writer; drop a reply for a replaced process generation.
  - `agent/mcp_wiring.rs`: `Launch::InBand` (the server is served on the backend's own channel; nothing is added to argv, env or config), the `WriterServer` for a chat without `WRITER_CHAT_KEY`, and the per-chat tool `Env`; `McpWiring::materialize` writes no file for it.
  - `agent/claude_adapter.rs`: `ToolsAdapter::launch` returns `Launch::InBand`; `read_rules` unchanged.
  - `cli/mcp.rs`: the in-band entry over `handle`; `cli/mod.rs`: `Env`'s `AppLink` port and a constructor that takes the vault and chat as values; `cli/cmd_app.rs`: `send` goes through the port.
  - `ipc/server.rs`, `ipc/registry.rs`, `ipc/host.rs`: one function that dispatches an admitted call (the socket path and the direct path both end in it); `ipc/peer.rs`: the Agent arm no longer applies to Claude (`agent_levels` 0 or the backend's descriptor says the Agent route is in-band).
  - `agent/runner.rs`, `agent/session.rs`, `agent/backend.rs`, `agent/tool_keys.rs`: no Agent key for an in-band backend; route settling as today; remove the `route_probe` call sites and the wait for a running check; the route memory's `transport` field.
  - `features/agent/rust/`: remove the startup-check wiring.
  - Fixtures: `agent/fixtures/` gets a real `init` with the in-process server and the `mcp_message` lines of a session (recorded with a small Python tool beside `fixtures/tools/k_common.py`, fresh temp dir, fake model, scrubbed); the fake `claude` of `runner_tests.rs` learns to send `mcp_message` and to report the server's status.
- **Patterns to follow:** the registry as the one source; the adapter traits (no Claude format outside `claude_stream.rs` and `claude_adapter.rs`, `boundary_tests.rs`); golden fixtures from the real CLI; `commands::blocking`; fail closed.
- **Patterns to avoid:** a second JSON-RPC handler or tool list; a tool run on the reader thread; reading the process environment for the vault or chat in the app; a key or config file for the in-band route; the app connecting to its own socket; `--strict-mcp-config` in a chat; registering `writer` twice or under another name; an MCP or SDK dependency.
- **Pin it first** (real CLI, temp dir, fake model; record the result in this ADR's notes):
  - two `tools/call` in flight at once both return. If the CLI sends them one at a time, nothing changes; if replies must be ordered, serialize per chat and record it.
  - a sub-agent defined by `--agents` with `mcp__writer__*` tools can call them. If it cannot, sub-agents of an in-band chat hold the shell-route tools (`shellRoute` in `shared/agent-roles.json`) and this is recorded as a known limit for the maintainer.

### Phase 2: what the route makes unnecessary

- Remove Settings > Agent's server entry with Copy (`features/agent/web`, its command and binding, `WriterServerEntry` if nothing else reads it).
- Specs: `SPECs/native-agent-spec.md` "Tool routes", `SPECs/writer-cli-spec.md` "MCP server", `SPECs/agent-python-sandbox-spec.md` and `SPECs/agent-skills-spec.md` where they describe the route or the keys.
- The bundled skills only where their wording names the stdio server; then `BUNDLE_VERSION` and the fingerprint.
- `CLAUDE.md` / `AGENTS.md` architecture lines for `agent/` (the lead writes the CHANGELOG line).

## Verification

- [ ] The `initialize` Writer sends names `writer` in `sdkMcpServers` exactly when the chat has Writer's tools, and Claude's argv holds no `--mcp-config` for Writer's server; no file is written under `agent-run/` for it.
- [ ] A fake Claude that sends the MCP `initialize` before answering the control `initialize` gets its reply; `tools/list` equals the stdio server's list for the same features; a `tools/call` returns the handler's result; a notification gets `{"jsonrpc":"2.0","result":{}}` with no `id`.
- [ ] The golden of a real `init` with the in-process server parses as connected; a fake Claude reporting it failed or absent turns the shell route on, with the note and the line, as before.
- [ ] A chat-bound tool (`run_python` with secrets, `skill_run`, `ask_user_for_secret`) called in-band opens its card on the right chat with no key and no socket connection, waits (D8), and returns the result; a call from chat A never reaches chat B's card.
- [ ] Two calls in flight both return; a handler that panics answers a tool error and the chat goes on; a call for a replaced process writes nothing.
- [ ] The reader thread is never blocked by a tool (a slow fake tool does not delay the next stream line).
- [ ] An `agent-route.json` entry without `transport: "in-process"` is ignored; a first spawn renders for MCP without waiting.
- [ ] The shell route still works when the server is not connected: `writer run_python` from the agent's shell with `WRITER_CHAT` and the shell key, refused while the server is connected.
- [ ] One server named `writer`, one transport per chat, no other name and no plugin `.mcp.json` (the wiring test of point 7, rewritten).
- [ ] OpenCode's config, plugin tools and goldens are byte-identical.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check`, `node scripts/check-adr.cjs --dir docs/decisions` pass.
- [ ] Real window: a Claude chat on a machine whose policy blocks the stdio `writer` calls `mcp__writer__search`, runs Python with a secret card, and a sub-agent searches.
