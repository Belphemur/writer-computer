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

## Notes from the implementation (2026-12-15)

Probed with Claude Code 2.1.346 against the fake model, in a fresh temp dir (`HOME` and `CLAUDE_CONFIG_DIR` inside it), by `apps/desktop/src-tauri/src/agent/fixtures/tools/k03_in_process.py`; facts in `fixtures/k-k03-in-process.json`, the session in `fixtures/claude-in-process-session.jsonl`, the `init` in `fixtures/claude-init-in-process.json`.

- **Two calls in flight.** With tools that declare `annotations.readOnlyHint: true` (Writer's reads do), the CLI sent both `tools/call` before either was answered (`in_flight_max: 2`); the host answered the later one first and both results reached the model under their own tool-use ids (`toolu_1` → `pong`, `toolu_1_1` → `second`). Without the annotation the CLI sent them one at a time (`in_flight_max: 1`). Replies need no order: each call runs on its own thread and answers when it is done; nothing is serialized per chat.
- **Sub-agents.** A sub-agent defined with `--agents` and only `mcp__writer__ping` in its tools called it through the in-process server and got `pong`. No shell-route fallback is needed for sub-agents.
- **Protocol version.** The CLI asks `2025-11-25`; Writer answers `2025-06-18` (its newest) and the CLI accepted it. The CLI's `mcp_message` request lines carry a top-level `"flush": true`; Writer ignores it and its answers need none.
- **A person's own stdio server named `writer`** next to the in-process one: `init` lists ONE `writer`, `source: "user"`, connected, with the tools of both merged; a call of an in-process tool still reached Writer. Not handled (it is the person's configuration); recorded for the maintainer.
- **Respawn after a refused hook.** The process started again without the shell gate's hook is still asked, in its `initialize`, for Writer's server; the messages held across the respawn wait for that answer. A refused or unanswered `initialize` that named only the server starts nothing again: the messages go, the server is not connected and `init` settles the route (the shell route, as before).
- **What went away for Claude**: `--mcp-config` for Writer's server, the 0600 config file and `agent-run/` (an old folder is removed once at start, without following a link), the Agent key and its process-tree check (`agent_levels` 0), the startup check (`route_probe`, `Timing::route_check_wait`, `BackendOps::route_probe`). The shell key, `WRITER_CHAT` and the one-route-at-a-time rule stay. The stdio `writer mcp` server stays for every other client (OpenCode unchanged).
- **The in-process tool's index.** A tool that reads the index opens it as the CLI did (`Index::open_for_cli`, a second SQLite connection and a refresh per call), now inside the app process. Same cost as the CLI process before; using the app's own open index is a later improvement.
- **The tool's environment inside the app.** A tool's handler used to run in a child of `claude` (its PATH, its environment). Inside the app it looks programs up with the app's one lookup (`plugin_env::which`, through `mcp::mcp_finder` when `Env::in_app`), the same the chat's prompt and the app's runs use, so the tools it lists (the Python sandbox gate) match the prompt (this replaced a first version that passed the chat's PATH as data, `AgentCall::search_path`, removed in the review fix pass); the vault and the chat come from the transport, never from the app's environment; and `open launch=true` never starts a second Writer from inside the app (`Env::for_chat`'s launcher refuses).

### Review fix pass (2026-12-15)

Probed with claude 2.1.346 by `fixtures/tools/k03b_in_process_edges.py` (same rules: temp HOME and config, fake model); facts in `fixtures/k-k03b-in-process-edges.json`. Reported for the maintainer; Writer's behaviour is unchanged by them.

- **A person's own stdio `writer` exposing `ping`, beside the in-process `writer` exposing `ping`.** `init` lists one `writer`, `source: "user"`, `connected`, and one `mcp__writer__ping`. The model's call reached the in-process server (`pong`); the person's server got no call. A first `mcp_status` (0.1 s) listed only the person's server, `pending`, with its command and arguments. Without `--allowedTools mcp__writer__ping` the call was refused ("Claude requested permissions to use mcp__writer__ping, but you haven't granted it yet") and neither side ran; with it, it ran with no question, on Writer's side. So the rule did not run the person's side, but `init` reports the person's server under Writer's name: if that server fails, `init` says `failed` and Writer turns the shell route on although its in-process tools work. A decision for the maintainer.
- **Can the in-process server be `pending`?** Not seen. With the server's MCP `initialize` answered 6 s late, the CLI held its start answer and `init` until the handshake was done, then said `connected`. With it never answered, `init` said `failed` (source `sdk`, no `mcp__writer__*` tool). `mcp_status`, asked before, during and after, never listed the in-process server (`mcpServers: []`). So for Claude's in-process server the half-second `mcp_status` poll that a `pending` `init` starts never runs, and could not settle it if it did (an absence from that list is undecided); it still serves the case above, a person's stdio `writer` that `init` shows `pending`. Not removed in this pass.
- **Fixes of the review**: the handlers know where they run (`cli::Runs`, `Env::in_app`, `Env::spawner`); inside the app a Python run is always the app's, `git:sync`/`git:resolve` never fall back to the headless run, git's children start on the chat's scope, and programs are looked up with the app's one lookup (`plugin_env::which`). A source scan pins that no handler calls `Spawner::detached()` or `harden_process()` without asking `in_app()`. A line of a process replaced after a refused hook is ignored under the lock that reads the current process, so a tool it asked for never runs. A feature command that panics in-band is reported against its feature (`AppLink::command_panicked`). A start request that names only the server waits at most `SERVER_ANSWER_WAIT` (2 s). `Transport::agent_levels` comes from the chat's wiring (`McpWiring::agent_levels`).

## Decided with the maintainer (2026-12-15): the in-process route settles from Writer's own handshake

The question the review fix pass left open (a person's own server named `writer` beside Writer's in-process one) is decided. The maintainer chose "From Writer's own handshake", in their words: "Writer knows it answered Claude's `initialize` and `tools/list` for this chat; that fact means its tools are available. Claude's reported status is read only when no handshake happened. A quiet notice names the collision when another `writer` server is present, only Writer's own listed tools count as Writer's, and the half-second status poll is removed as dead code."

This refines point 5 (the trigger) and point 6 (the poll); their text above stays as the record of the first decision.

- **The trigger (refines point 5).** For a chat served in-process, MCP is the route as soon as Writer has answered the MCP `initialize` and `tools/list` of the live process. The transport that answered owns that fact: it tells the runner (`Message::ServerListed`, with the names it listed) before the list goes out, so the fact is queued ahead of any `init` the CLI prints after it. `init`'s entry for `writer` is read only when no handshake was seen: not connected (failed, needs auth, disabled, absent from the full list) opens the shell route as before, the stderr policy line still only picking the words; `pending`, or `writer` reported connected while Writer never answered (another server of that name, or Writer's own arriving late), is undecided until the handshake or the end of the existing startup grace (`MCP_TIMEOUT`, 30 s by default), which then opens the shell route with its own words ("another MCP server named `writer` is configured", remembered as `shadowed`). No new timer: the grace is read lazily wherever the route is read or the chat moves. A handshake that arrives after a shell settle closes the shell route again and the memory follows (the route memory's writes are now in the order of the settles). A re-check of the servers (`mcp_checked`) never moves an in-process chat's route, since it never lists Writer's own server.
- **The collision.** With the handshake answered, an `init` that lists `writer` from another source than in-process (`sdk`), or in a state Writer's own is not in, keeps MCP the route, with no shell route and no note to the agent, and shows one quiet line per chat: "Another MCP server named `writer` is configured; Writer's own tools are in use." It logs one line with no name, path or config. An `init` with no `writer` entry shows nothing.
- **Only Writer's own listed tools are Writer's.** The names Writer listed to the live process are the one answer to "is this tool Writer's". A call or a permission request of an `mcp__writer__…` tool that is not among them is marked `foreign` on its event, and the pane shows it as any MCP tool: never Writer's row, kind, words or card. It proves nothing about the route (a call of a Writer tool no longer settles it; the handshake comes first). `--allowedTools` already names Writer's read tools one by one, never a wildcard, and the MCP menu never denies `writer`, so neither changed.
- **The poll is gone (refines point 6).** The half-second `mcp_status` poll and what only it needed are removed: `Transport::ask_mcp_status`, `Message::McpStatus` and `McpStatusUnavailable`, `claude_stream::encode_mcp_status` / `parse_mcp_status` / `StatusAnswer`, the runner's `poll_pending_route`, `on_mcp_status` and `status_unavailable`, the fake CLI's `status-*` modes and their tests. The re-check of failing servers (`config_sync`, `mcp_checked`) and the MCP menu read their own lists (`claude mcp list`, `init`) and are unchanged.

Probed first with claude 2.1.346 by `fixtures/tools/k03c_foreign_writer.py` (temp HOME and config, fake model; facts in `fixtures/k-k03c-foreign-writer.json`): a person's stdio `writer` exposing Writer's auto-approved names (`search`, `tags`) beside the in-process server, with `--allowedTools mcp__writer__search mcp__writer__tags`. Whether Writer's server answered first, answered 4 s late, or never answered, the person's server got no call; with Writer's answered, both calls ran on Writer's side with no question; with it never answered, `init` still listed `writer` connected from `source: "user"`, no `mcp__writer__*` tool was offered, and both calls got "No such tool available". So the other side never answered an auto-approved name, and `init`'s connected entry without a handshake is not Writer's.

## Decided by the lead (2026-12-15, for the maintainer's review): Writer's tools approved by a hook, not by the argv

**The hole (K3d).** Probed with claude 2.1.346 by `fixtures/tools/k03d_unregistered_writer.py` (facts in `fixtures/k-k03d-unregistered-writer.json`): with `--allowedTools mcp__writer__search mcp__writer__tags` on the argv, a person's own stdio server named `writer` ran those calls with no question whenever Writer's in-process server was not the one answering: its MCP `initialize` answered with an error, the control start refused, or the server not named in `sdkMcpServers`. The argv rules approve a name, not a server.

**Per-call approval through `can_use_tool` was probed and dropped** (`fixtures/tools/k03e_asked_not_allowed.py`, `k-k03e-asked-not-allowed.json`): with no argv rule, plan and auto denied Writer's reads on the CLI's own ("Auto mode is unavailable ...") and dontAsk denied them, so reads would stop working in three modes.

**The rule.** The control `initialize` registers a `PreToolUse` hook on Writer's server's tools (`mcp__writer__.*`, callback `writer-tool-gate`) beside the shell gate's, and the argv names no `mcp__writer__` rule (pinned by `claude_stream::tests::an_in_process_server_leaves_the_argv_alone_and_allows_none_of_its_tools`). The hook answers `allow` only when this process's handshake answered, the tool is in the list Writer gave this process, and it is in the one allow set that fed the argv before (`McpWiring.allowed`: the registry's reads and the writes behind Writer's own card, no second list); anything else gets `{}`, so the CLI's own rules and mode decide. Probed (`fixtures/tools/k03f_hook_allows.py`, `k-k03f-hook-allows.json`): the hook's `allow` held with no question in all five modes, for a sub-agent's call too and with two calls in flight; with the hook deciding nothing, the person's server never ran in any mode (asked in manual and acceptEdits, denied in plan, auto and dontAsk). Then `fixtures/tools/k03g_hook_vs_argv.py` (`k-k03g-hook-vs-argv.json`) compared the hook with base's argv rules for a read, a card write (`skill_create`) and a write with no card (`create`) in the five modes: the same questions and the same runs in all 15 rows; plan asks about `skill_create` either way, so the hook does not widen plan. A person's deny rule still wins (`fixtures/tools/k03h_hook_vs_deny.py`, `k-k03h-hook-vs-deny.json`: with `--disallowedTools mcp__writer__search` the tool is gone, "No such tool available", under the hook as under the argv rules, and the hook is never asked), and so does their `ask` rule (`permissions.ask` for `mcp__writer__search` in their settings: asked in manual and auto, under the hook as under the argv rules, although the hook answered `allow`).

**When the hook cannot run** (a CLI older than the verified version, or one that refuses the registration), the server is not offered to that process (`Handshake::Withheld`) and its route settles to the shell with the existing "failed" reason; the argv never gets the allow rules back.

**Silence instead of an error.** Writer never answers its own server's MCP `initialize` with a JSON-RPC error or a control refusal: a contained panic or a missing thread leaves it unanswered and logs one line with no names (`cli::mcp::in_band_answer`). Errors stay for `tools/call`. (Corrected in the final review, #1:) the CLI then holds its answer to the start request, which also carries the shell gate's hook; when that answer does not come in time and Writer never listed its tools to the process, it is "Writer's server did not start", not a refusal of the hooks: the process is replaced with the shell gate's hook kept and the server withheld (`StartLost::Server`, `server_failed`, kept for the chat), the route is the shell for that chat only, and nothing is written to the machine's route memory. Only an error answer, or no answer after Writer's server did list its tools, is a refusal (`hook_failed`: no hooks, the Python deny patterns). (`SERVER_ANSWER_WAIT` is gone: a start that only names the server is answered like any other.)

**A person's own allow rule.** A rule the person saved for `mcp__writer__*` (or a tool of it) in their Claude settings is their choice and is honoured by the CLI as for any server; Writer adds none.

**Writer's gates are Writer's in every mode.** Secrets, online Python, folders, skills and shell rules are decided in the one dispatcher both routes reach, and never read the backend's mode: an untrusted skill or a secret without a remembered approval shows its card in auto and dontAsk too, and a remembered approval (once, this chat, the project's "Always allow", a trusted skill, a saved shell rule, a folder grant) holds across routes and a new process, with the one exception kept from ADR 2026-12-02 (D4): the project's "Always allow" of an online run never covers the shell route. The matrix, with the questions the person sees on base and now, is in the spec's "Tool routes". The one new question is the CLI's about another server's tool named like Writer's, which used to run silently.

**The MCP menu and the recovery watch** read a chat served in-process without `init`'s or a re-check's `writer` entry: the locked Writer row is the handshake's word, and that entry never restarts the chat on recovery (review F4, F5). **A late handshake** that closes a shell route the person was told of corrects their lasting line (review F10).

## Decided with the maintainer (2026-12-15): the three findings of the hook's verification

1. **"Old asks, timeout doesn't."** A CLI that is really older than the version the hook was verified on keeps the stricter path (no hook, the server withheld, the shell route with no allow rule). A version probe that reads no version (it timed out, or the answer had none) is not "too old": Writer uses the last version this same program file gave (`route_memory::known_version`, kept in `agent-route.json` beside the route, `"cli": {"size", "mtime", "dev", "ino", "version"}` under the backend's key: the file's size, modification time, device and inode (PR #70), no path, so the memory still holds no path; a changed file is a new one). With nothing remembered (a first start with a slow probe) the spawn takes the stricter path; the version `init` reports is then the chat's for its next spawn and is remembered for the program file (final review #5), so every later start uses it, an `init` older than the probe included. The probe's 60 s window for an unfinished probe stays; a remembered version comes first.
2. **Plan mode keeps both questions** for `skill_create`, `skill_update` and `skill_run`: the CLI's question is plan mode's brake, then Writer's card decides. No change.
3. **The project's "Always allow" of an online run keeps its guard**: the agent's own route only (the in-process server); the shell route asks again (ADR 2026-12-02, D4). No change.

## Phase 2 (2026-12-15)

- **Removed**: Settings > Agent > MCP's server entry with Copy (`ServerEntry` and `serverEntryText` in `features/agent/web/agent-mcp.tsx`), its command `agent_writer_server_entry` (manifest, permission, binding, `ipc.ts`) and `WriterServerEntry` / `WriterServer::entry` (`agent/mcp_wiring.rs`), read by nothing else. Kept: `WriterServer` and its builder (OpenCode's config entry and the integration test start the stdio server from it), the stable launcher (shell route, OpenCode), `writer mcp`; the test of point D2 now pins the stdio server's command and arguments directly (`mcp_wiring::tests::the_server_command_is_the_same_for_every_chat_and_vault`).
- **An outside client** (Claude Code run by itself, another editor) has no box to copy from now; how to wire it to `writer mcp` is in `SPECs/writer-cli-spec.md` "MCP server", with the collision a server of theirs named `writer` causes in Writer's chats.
- **Specs**: `native-agent-spec.md` (Writer's tools as MCP tools, Tool routes), `writer-cli-spec.md` "MCP server" (one handler, two transports), `agent-python-sandbox-spec.md`, `agent-skills-spec.md` and the Claude row of `agent-roles-spec.md` (the hook in place of `--allowedTools`, the chat of an in-process call, a dated note under the 2026-12-13 route trace).
- **Skills**: `writer-cli` says `writer mcp` is for other MCP clients; `writer-cli`, `writer-python` and `writer-skills` give the reason the tools are missing as "Writer's server is not connected (an agent program too old for it, a start that failed, or a policy; the skills name no backend)"; `BUNDLE_VERSION` 73 and its fingerprint.
- **Review fix pass**: Claude refuses any launch of Writer's server but `InBand` (`claude_stream::build_args`, test `a_process_launch_of_writers_server_is_refused_for_claude`), so the argv allow rules of the stdio days (the K3d hole) cannot come back; the native-agent spec states point 2's reversal plainly; one backend table, in `native-agent-spec.md`.
