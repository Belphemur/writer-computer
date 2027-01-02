---
status: accepted
date: 2026-12-31
decision-makers: Writer maintainers
---

# Give a server the desktop's MCP servers, and sign in to them from the desktop

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §9.2 Phase 18, and [`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md) (the MCP servers menu). It is the whole of phase 18.

**Amends** [show one MCP servers menu for every agent backend](2026-11-24-show-one-mcp-servers-menu-for-every-agent-backend-and-load-the-global-opencode-config-with-its-servers-off.md) in one point: Writer still reads no harness config file, but it now reads a server's whole definition, not only its name, through the harness's own command or API (section 1). **Amends** rule B16 of [run Writer headless as a self-hosted server](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md) ("use what the user already has, never a copy of it"): the list of MCP servers on a server is a copy of the desktop's, by the maintainer's ruling below; a sign-in is never copied (section 4). **Builds on** [the secrets export ADR](2026-12-31-export-and-import-secrets-in-one-encrypted-file-and-give-a-server-its-secrets-with-it.md) (`secrets.import`) and [the `pass` store ADR](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md).

**What the maintainer decided (2026-12-31):**

- "we should also be able using the desktop to forward any auth relating to MCP and be able to do the MCP authentication flow from the desktop for the server"
- "we need to have the same MCP as the desktop that is configuring the server same settings, for authentication we need to be sure we can tunnel to the server or other way that keep the URL intact but reach the server instead of the desktop, basically desktop does the flow for the server, it acts as proxy when renewal are needed, the first seeding is done when setting up the server. So first forwarded by the desktop. Needs to have this for both agents"

Every other choice was made here and is marked **(decided in auto mode, review)** with its alternative. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`, `G/` is `F/gateway/rust/`. "A server" is a Writer server (`writer serve`). "An MCP server" is a third-party one, never Writer's own tools.

## Context and Problem Statement

On the desktop an agent chat has the MCP servers the user set up in Claude or in OpenCode. A chat on a server has none of them, and a server has no browser to sign in with.

What the code and the two programs say today (read and probed 2026-12-31):

| Fact                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Where                                                                                         |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------- |
| Writer owns no list of MCP servers. It reads names and states from each harness and keeps switches: `agent.claude.disabled-mcp-servers`, `agent.opencode.enabled-mcp-servers`                                                                                                                                                                                                                                                                                      | `ST/agent/config_sync.rs:328-390`, `ST/agent/backend.rs:201-220`, `ST/agent/mcp_menu.rs`      |
| Writer starts no MCP sign-in. It shows "needs sign-in"                                                                                                                                                                                                                                                                                                                                                                                                             | `ST/agent/events.rs:617-662`, `F/agent/web/lib/mcp-status.ts:4-22`                            |
| On a server OpenCode's global config is not loaded; its config is Writer's own file, named by `OPENCODE_CONFIG`                                                                                                                                                                                                                                                                                                                                                    | `F/opencode/rust/server.rs:57-69`, `F/opencode/rust/config.rs:1-27`                           |
| A Claude chat's arguments carry no `--mcp-config`                                                                                                                                                                                                                                                                                                                                                                                                                  | `ST/agent/claude_stream.rs:3849`                                                              |
| The agents' own logins already go from the desktop to the server at setup, through each program's own command                                                                                                                                                                                                                                                                                                                                                      | `F/server/rust/commands.rs:1365-1438`, `ST/serve/agents.rs:560-607`                           |
| The control channel has typed commands, one stream topic (`follow`) and `Ask`; the spec forbids a generic tunnel: "every command below is a typed, minimal operation"                                                                                                                                                                                                                                                                                              | `ST/control/protocol.rs:784-796`, `SPECs/server-mode-spec.md:232`                             |
| OpenCode 2.7.0: `GET /api/config` returns every server's whole entry, **secrets in clear**. A sign-in is `POST /api/integration/{id}/connect/oauth`, which answers the authorization URL; the callback goes in by `POST …/{attempt}/complete` with the full redirect URL; the attempt lasts 600 s; the redirect is `http://127.0.0.1:<port>/callback`. Tokens are refreshed by OpenCode itself; a refused refresh gives `needs_auth`                               | probe with a local fake provider, `scratchpad/p18-probe`                                      |
| OpenCode's `auth export` carries MCP tokens too, but with single-use refresh tokens the server's first refresh signed the desktop out                                                                                                                                                                                                                                                                                                                              | same probe                                                                                    |
| Claude 2.1.358: `claude mcp get` prints a server's definition with secret values as `[REDACTED]`, no JSON form. A sign-in is `claude mcp login <name> --no-browser`, which prints the URL and takes the full redirect URL pasted back; the redirect is a loopback address on a random port unless `oauth.callbackPort` fixes it. `--mcp-config <file>` gives a chat servers from a file. Anthropic-hosted connectors (Gmail, Microsoft 365) refuse a local sign-in | Claude Code's documentation only: the probe stopped when the program reached for the keychain |

How does a server get the desktop's MCP servers, and how does the user sign in to them when the browser is on the desktop and the program that needs the answer is on the server?

## Decision Drivers

- The maintainer's ruling: the same servers and settings as the desktop; the desktop does the flow; the redirect URL is unchanged; the desktop is the proxy for a renewal; first given at setup; both agents.
- Never copy a sign-in out of another program's files (writer-decisions, "never decide alone").
- The control channel stays typed (spec §6).
- A secret is never in a plain file, a log or a room.
- One model and one path for both backends (DRY); no new dependency.

## Considered Options

1. **Copy each backend's server definitions through its own command or API; the server's own program signs in, with the browser on the desktop and the one callback relayed (chosen).**
2. Copy the tokens: `opencode auth export` to the server, and Claude's credentials file.
3. A generic port forward over the control channel, so the desktop's loopback port is the server's.
4. A list Writer owns on the desktop too (`~/.writer/mcp.json`, [custom MCP spec](../../SPECs/custom-mcp-spec.md)), given to both backends everywhere.

## Decision Outcome

Chosen: option 1.

- Option 2 is refused: the probe showed the two copies sign each other out, and Claude's tokens would have to be read from its files or the keychain.
- Option 3 is refused by the spec's rule, and is not needed: one request is relayed, not a port.
- Option 4 changes how the desktop works for every user to solve a server problem; it stays an idea.

### 1. What is copied, and how it is read

**One neutral definition**, `McpServerDef`, in `ST/agent/mcp_servers.rs` (Tauri-free): backend, name, transport (`http`, `sse` or `stdio`), URL or command with arguments, header names, environment names, the OAuth options that are not secret (client id, scopes, callback port, metadata URL), and whether the desktop has it switched on. **A secret value is never a field of it.** Each header or environment value is a `SecretRef`: the name of a secret in Writer's store.

**Read through the harness, never its files:** a new `BackendOps::mcp_definitions`.

- OpenCode: `GET /api/config`. The values it returns in clear are moved straight into `SecretRef`s; they are never logged, never kept in the definition and never sent in `mcp.set`.
- Claude: `claude mcp list`, then `claude mcp get <name>` for each, parsed by one function with a fixture of the real output. Its secret values come redacted, so the desktop has the name only: the user is asked for the value in the secret window, once per value, or leaves the server out.

**Each backend's list goes to the same backend on the server (decided in auto mode, review).** The alternative, giving both backends the union, would give an agent servers its desktop twin does not have.

**Only what can work is sent (decided in auto mode, review):**

- A server switched off on the desktop is sent switched off. It does not start (this is the "30 servers stalled the first prompt" lesson).
- A `stdio` server is sent, and the server checks that its command is on the agent's `PATH`. If not, it is listed as "Not on this server" and stays off.
- An Anthropic-hosted connector is not sent: it cannot be signed in to outside claude.ai. It is listed with that reason.

### 2. Where it lives on the server

- The list: `<data dir>/mcp-servers.json`, written atomically by the host, a protected file (on the protected list of the confinement ADR), never in the vault.
- The secret values: the server's secret store, under `features.mcp.<backend>.<server>.<name>`, sent through phase 16's `secrets.import` with the one-time password. They are not exported by a user's Export… (they are `features.` secrets).
- **Given to each backend by Writer's own file, never the harness's (decided in auto mode, review):**
  - Claude: a file in the agents' folder passed as `--mcp-config`, written at chat start, with `${NAME}` references; the values go in the chat's environment through the existing `Credentials` port.
  - OpenCode: `mcp.servers.*` in Writer's `OPENCODE_CONFIG` file, with `{env:NAME}` references, values in the server process's environment.
  - A value in an agent's environment is readable by that agent. That is already true of the agent's provider login; it is recorded as accepted.
- The existing switches (`agent.claude.disabled-mcp-servers`, `agent.opencode.enabled-mcp-servers`) are set on the server from the list, so the menu, the room's status and the pane show the same thing as on the desktop.

### 3. Control commands (typed, no tunnel)

| Command                               | Does                                                                                                                                       |
| ------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `mcp.list`                            | The server's list with each server's state (`connected`, `needs-auth`, `failed`, `off`, `unavailable`) and reason. No secret, no URL query |
| `mcp.set {servers}`                   | Replaces the list of one backend. Definitions only. Refused while a chat of that backend runs a turn                                       |
| `mcp.auth.start {backend, server}`    | Starts the sign-in **in the server's own program**. Answers `{attempt, url, redirect: {host, port, path}, expires}`                        |
| `mcp.auth.finish {attempt, callback}` | Hands over the full redirect URL the desktop received. Answers the state                                                                   |
| `mcp.auth.cancel {attempt}`           | Ends the attempt and closes the program's listener                                                                                         |

One attempt per server at a time; a second start answers the first attempt. Every command is checked like the other chat commands (paired, not revoked).

### 4. The sign-in, with the URL unchanged

1. The desktop calls `mcp.auth.start`. The server starts the flow in its own program:
   - OpenCode: `POST /api/integration/{id}/connect/oauth`.
   - Claude: `claude mcp login <name> --no-browser` as the agent, in a pseudo-terminal, the URL read from its output. (The same pseudo-terminal code the desktop uses for `claude setup-token`, `F/server/rust/login.rs`, moved to where the host can use it. No new dependency.)
2. The desktop opens the authorization URL in the user's browser, **unchanged**, and listens on the loopback host, port and path that the URL's `redirect_uri` names. The listener binds the loopback address only, takes one request, answers a small "You can close this tab" page, and closes. It lasts as long as the attempt (600 s at most).
3. The desktop sends the full URL of that one request with `mcp.auth.finish`. The server gives it to its program: OpenCode by `POST …/complete`; Claude by writing it to the pseudo-terminal.
4. The tokens are made by the server's program and stay in its own store on the server. **No token passes through Writer, and none is copied from the desktop.** The desktop's own sign-in is untouched.
5. If the port is taken on the desktop, the step shows the URL to open and a field to paste the address the browser ends on. (decided in auto mode, review: the alternative, asking the program for another port, is not possible once the URL is made.)

**Renewal.** Each program refreshes its tokens by itself on the server. When a refresh is refused the server's state becomes `needs-auth`; the server's row in Settings > Server and the pane's MCP menu show "Needs sign-in" with **Sign in**, which runs steps 1 to 4 again. The Matrix control room gets one line, once per server: "`<name>` needs sign-in: open Writer on your desktop." Nothing is signed in from a room.

**Claude is not proven.** Its half rests on the documentation. The first step of the lane is a probe in the Linux image, where there is no keychain: can `mcp login --no-browser` be driven in a pseudo-terminal, does a sign-in made by `mcp login` apply to the same server given by `--mcp-config`, where the tokens land. If it cannot be driven, the lane tries the SDK's `mcp_authenticate` control request, and if that fails too, Claude's servers that need a sign-in are listed as "Sign in on the server is not possible yet" and the phase says so. Servers with a key in a header work either way.

### 5. Where the user meets it

- **Server setup**, a step after the agents' logins: "MCP servers". One row per server of each backend: name, what it is (URL host or command), and its state. **Send** is on by default for servers that are on. A server with a secret the desktop cannot read shows "Enter `<NAME>`…". After the list is sent, each server that needs it has **Sign in**. The step can be skipped; nothing is sent then. This is the first seeding, forwarded by the desktop.
- **Afterwards**, on the server's row: "MCP servers…" opens the same step. Sending again replaces the list (no merge, no live sync: decided in auto mode, review).
- Texts are short, with no prose.

### Consequences

- Good: a server chat has the tools the desktop chat has; the user signs in where their browser is; no token is copied; the control channel stays typed.
- Good: OpenCode's half is proven with a fake provider.
- Bad: the list on the server is a copy and goes stale until the user sends it again.
- Bad: Claude's secret values must be typed once, because its own command hides them. OpenCode's are read in clear from its API, which a careless change could log: a source-scan test forbids logging in that function.
- Bad: an MCP server's key is in the agent's environment on the server, as its provider login is.
- Bad: a provider that allows one sign-in per client would sign the desktop out when the server signs in. Not seen in the probe (each program registers its own client); recorded.
- Neutral: the desktop must be reachable for a renewal; until then that server's tools are missing and the chat says so.

## Implementation Plan

Lanes, each a stacked pull request on `feat/phase-15-server-parity`, after phase 15 lane 1 (the store) and phase 16's server lane (`secrets.import`) are merged.

**Lane A, the list.**

- `ST/agent/mcp_servers.rs`: `McpServerDef`, `SecretRef`, the host's file (read, atomic write, protected), the per-backend rendering (`--mcp-config` file for Claude, `mcp.servers` for OpenCode's config), the availability check for `stdio`.
- `BackendOps::mcp_definitions` (`ST/agent/backend.rs`), answered by Claude (`ST/agent/claude_adapter.rs`, parser with a fixture in `ST/agent/fixtures/`) and by OpenCode (`F/opencode/rust/driver.rs`, from `GET /api/config`). `agent/` names no OpenCode; `boundary_tests.rs` holds.
- Control: `mcp.list`, `mcp.set` in `ST/control/commands.rs` and `protocol.rs`, vectors in `apps/desktop/shared/control-vectors.json`; host side in `F/agent/rust/` beside `host_ports.rs`.
- Desktop: `F/server/rust/mcp_setup.rs` (read the definitions, ask for hidden values in the secret window, send values with `secrets.import`, then `mcp.set`), the setup step and the row action in `F/server/web/`.
- Patterns to follow: the forwarding of logins (`server_forward_login`), the settings fragment pattern, `commands::blocking`. Patterns to avoid: reading or writing any harness config file; a secret value in a struct that derives `Serialize` for the wire; logging a definition.
- Tests: the parser's fixture; OpenCode's clear values never reach `mcp.set`, a log or `mcp.list` (marker test); a switched-off server is not started; a `stdio` command not on `PATH` is "Not on this server"; `mcp.set` refused during a turn; a revoked device is refused; the rendered Claude file and OpenCode config against goldens.

**Lane B, the sign-in.**

- First step: the Claude probe in the image (section 4), written up in the spec.
- Host: `ST/agent/mcp_auth.rs` (attempts: one per server, expiry, cancel), `BackendOps::mcp_auth_start / finish / cancel`; OpenCode through its integration routes (`F/opencode/rust/opencode_api.rs`, pinned to the contract); Claude through the pseudo-terminal.
- Control: `mcp.auth.start`, `mcp.auth.finish`, `mcp.auth.cancel`.
- Desktop: `F/server/rust/mcp_signin.rs`: the one-request loopback listener (std `TcpListener`, loopback only, one request, bounded read, closed on finish, cancel, expiry or window close), the browser open, the paste fallback; the Sign in buttons in the setup step, the row and the pane's menu (through the `agentRemoteChats` point, never by import).
- Gateway: the one control-room line on `needs-auth`, through a point as `git.sync-attention` does.
- Follow writer-dialogs: one sign-in per server, a second click focuses the first, Cancel never waits, the state is checked again when the answer comes.
- Tests: with a fake provider (the probe's `fake.py`, moved to test support): start, relay, `connected`, for OpenCode on the host rig; a callback for another attempt or with a wrong state is refused and the attempt survives; expiry; cancel closes both listeners; the listener refuses a second request and a non-loopback peer; a refused refresh gives `needs-auth`, one room line, and Sign in works again; no token, code or callback URL in any log, event or room message.

### Verification

- [ ] `node scripts/check-adr.cjs --dir docs/decisions` passes and this record is in the index.
- [ ] A server set up from a desktop with two OpenCode MCP servers (one with a header key, one with OAuth against the fake provider) lists both as `connected` after the step, in a real container.
- [ ] The same for Claude, or the plain statement of what the probe found.
- [ ] The secret values are in the server's store and in no plain file under the data folder (marker test, and in the container).
- [ ] After the fake provider refuses a refresh: `needs-auth` on the row, one line in the control room, Sign in from the desktop makes it `connected` again.
- [ ] The desktop's own sign-in to the same fake server still works after the server signed in.
- [ ] A chat on the server calls a tool of the MCP server. This needs a model login and cannot be run unattended: named as unproven if so.
- [ ] No control command carries a token or a secret value (wire vectors).

## More Information

Questions for the maintainer, all decided in auto mode above:

1. Each backend's list goes to the same backend only, not the union to both.
2. Sending again replaces; there is no live sync when the desktop's list changes.
3. `stdio` servers whose command is missing on the image are listed and left off; Writer installs nothing for them.
4. A hidden Claude value is typed once on the desktop; the alternative is to read `~/.claude.json`, which the 2026-11-24 ADR forbids.
5. MCP keys in the agent's environment on a server (as provider logins are).
6. Nothing can be signed in from a Matrix room.
7. Whether a desktop Settings page should also start a sign-in for the desktop's own servers (today the user does that in the harness): not in this phase.

- **2027-01-01, decided in auto mode, review: the secret values travel in `mcp.set`, not in `secrets.import`.** Section 2 and the plan of lane A said the header and environment values go to the server through phase 16's `secrets.import`. Phase 16's server lane, as built and reviewed (PR #140), refuses every `features.*` name in an import, in both directions and in a crafted file, because that rule is what keeps the paired-server tokens from ever travelling; opening it for `features.mcp.*` would weaken it for one caller. So `mcp.set` carries the values itself, in a typed field per value (`SecretWire`: backend, server, name, value), over the same pinned channel and from the same paired desktop. The host derives the store name `features.mcp.<backend>.<server>.<name>` itself, accepts only names that the definition in the same call declares, and writes through the existing `PluginSecrets::feature_set` in one commit with the definition. The desktop never sends a raw store key; `secrets.import` and `check_portable` stay closed to `features.*`; nothing else of this ADR changes (no value is a field of `McpServerDef`, none is logged, none is exported). Alternative not taken: an allowance for `features.mcp.` inside `secrets.import`, which would have made the import's refusal depend on who calls. Listed in `TODOS.md` for review.
- **2027-01-01, decided in auto mode, review: Claude's sign-in goes through the chat's control channel, not `mcp login` in a pseudo-terminal.** The probe that section 4 asked for was run before the sign-in lane started (Claude Code 2.1.358 and OpenCode 2.7.0, each sandboxed with a temporary home, against a local fake OAuth provider with PKCE, dynamic registration and a pre-registered client; no real provider, no container). What it showed, and what changes in section 4:
  1. `claude mcp login <name>` does not know a server given by `--mcp-config` ("No MCP server named…") and needs a terminal. The stream-json control requests do the whole sign-in with no user message and no model call: `mcp_status`, `mcp_authenticate {serverName, redirectUri?}` (answers `authUrl`, `state`, `callbackPort`), `mcp_oauth_callback_url {serverName, callbackUrl}`, `mcp_reconnect {serverName}`. So the host starts a dedicated Claude process with the same rendered `--mcp-config` and the same values as a chat, drives the sign-in there, and ends it. Nothing of `login.rs` moves. `mcp_oauth_callback_url` is not documented: it is pinned by a fixture, and when a Claude refuses it, the row says that this Claude cannot sign in from here.
  2. Step 2's "600 s at most" is per backend: Claude's attempt ends at about 300 s, OpenCode's at 600 s. `mcp.auth.start` answers the expiry.
  3. "Cancel ends the attempt" is not harmless for Claude: `mcp_authenticate` erases the server's stored sign-in when it starts, so giving up leaves it signed out. A sign-in is therefore started only for a server whose state is `needs-auth`, and the step says so before starting again on a server that works. For OpenCode an abandoned attempt keeps the old sign-in. Claude has no cancel request: cancel ends the dedicated process.
  4. Step 5's "asking for another port is not possible" is too strong for Claude: the desktop binds a free loopback port first and sends it, and the host passes `redirectUri=http://localhost:<port>/callback`; a definition's own `callbackPort` wins. OpenCode's port is known only after the start, so the paste field stays for a port that is taken on the desktop. For `localhost` the desktop listens on both 127.0.0.1 and ::1, takes the first request on the redirect's path and answers 404 to anything else.
  5. After a sign-in, running Claude chats do not notice: the host sends each `mcp_reconnect`. A refused renewal shows only at the next use, as `needs-auth` in `mcp_status` or in a tool's result, so that is where Claude's state and the room's line come from.
  6. Claude keys a stored sign-in by the server's name, its address and its resolved header values: replacing a header's secret with `mcp.set` loses the sign-in, and the step says so.
     Unchanged: no token is copied between the desktop and the server, the authorization URL and its redirect are never rewritten, both backends renew by themselves. Not shown by the probe and left for a container or a real provider: Claude's credential file under the agent's user on Linux, two chats renewing one single-use refresh token, whether a provider accepts a desktop-chosen redirect for a pre-registered client, SSE servers. Listed in `TODOS.md` for review.

- **2027-01-01, as built (lane A), what is a value (decided in auto mode, review).** The path and query of an address, the arguments, and an OAuth client secret are values (`path`, `args`, `client-secret`), not definition fields: keys are often in them. `mcp.set` names the backend once, not per value. A value is stored under its server and a hash of its destination (transport and address or command; for a client secret also the client id and metadata URL). A replace writes the new values in one store write (`PluginSecrets::feature_replace`), then the list, then removes the old values: a failed write never sends a new value to an old address.
- **2027-01-01, as built (lane A), files (decided in auto mode, review).** Rendering is in each backend's adapter (`ToolsAdapter::launch_servers`), Claude's reading in `agent/claude_mcp.rs`, the host's commands in `control/mcp.rs`.
- **2027-01-01, as built (lane A), what is sent (decided in auto mode, review).** A project-scope server that Claude has not approved is not sent. `claude mcp get` shows an address's query and the arguments in clear and joins the arguments with spaces: more than one argument is therefore checked by the user before the first send, and a client id Claude does not print is asked for. OpenCode's `cwd`, timeouts, protocol, pool, codemode and identity are not copied.
- **2027-01-01, as built (lane A), at the start of a server (decided in auto mode, review).** A `stdio` MCP server inherits its agent's environment, so each backend empties its private names there: injected logins, the chat's key, OpenCode's server variables. A name the server's own definition sets is kept. Servers are switched off before the list changes and on after it; a switch whose name covers others by prefix is refused. Recorded in K9 and K10 (Claude 2.1.358) and C16 (OpenCode 2.7.0): references are filled in every field Writer uses, and an unset one is empty.
- **2027-01-01, as built (lane B), a second start replaces the first (decided in auto mode, review).** Section 3 says "One attempt per server at a time; a second start answers the first attempt." A second start on the host now ends the first one and begins its own; on one desktop a second click does nothing. Who starts again has usually lost the page of the first, and for Claude the first one's page comes back to a port of the desktop that asked for it, which another desktop cannot use. Two limits: a start is refused ("the sign-in is being checked") while an answer of the first is with the agent's program, so a code is never dropped in the middle of its exchange; and the definition is checked before the first one is ended, so a start that cannot be (server off, no sign-in, not in the list) ends nothing. What this costs: with two paired desktops, a click on one ends the page that is open on the other, which reads "this sign-in is over: start again". Nothing can be stolen: an attempt's id is given to its caller alone.
- **2027-01-01, as built (lane B), when a start may give up a sign-in: a UX and security conflict (decided in auto mode, review).** Claude drops the sign-in a server has as it is asked for a new one. The safer option was taken: it is asked only when the server says `needs-auth` at that moment, or says `connected` and the person agreed in the native question (`mcp.auth.start` answers `conflict`, the desktop asks and repeats with `again`; the page cannot set it). In any other state (failed, disconnected, still connecting, unknown) the start is refused, also after a yes: the server may have a good sign-in, and a new one could not be made. **The dead end this leaves: a server that stays `failed` cannot be signed in again from the desktop.** It has to answer the agent again first. What would ease it later: a request of Claude's that starts a sign-in without dropping the stored one, or that says whether there is one. The agent's half says whether a start gave one up (`Begun::lost`, `NotBegun::lost`), and the host then records `needs-auth`, or `unknown` when none began. OpenCode's half never gives one up.
- **2027-01-01, as built (lane B), which page is opened: a UX and security conflict (decided in auto mode, review).** The safer option was taken: the sign-in page must be `https` and have no user name before its host. `http` is allowed only for an MCP server that is itself on `http` or on a loopback address, and the desktop takes that from its own list, never from the server, because a server that was broken into could otherwise open any page. **The dead end this leaves: an `http` sign-in page is refused for a server that is only on the paired server's list**, as for one that another desktop sent. What would ease it later: a native question that names the page's site, for that case alone.
- **2027-01-01, as built (lane B), "Sign in" in the pane (decided in auto mode, review).** Section 4 ("Renewal") asks for it in the pane's MCP menu. The pane shows it beside a server that needs a sign-in, and it opens the MCP step of the server that runs the chat (`agentRemoteChats` point, `signInToMcp`). The sign-in itself is made in that step, so there is one place for its question, its wait, its paste field and its errors. The line in the Matrix room for a server that needs a sign-in is **not built**.
- **2027-01-01, as built (lane B), three details of the wire (decided in auto mode, review).** A callback with another state is answered 404 and the sign-in waits on, where section 4 took the first request on the path. Claude's states on a server are asked for through a process with no chat (`mcp_status`), so Check works for both agents. `mcp.auth.cancel` is accepted without a revocation check, as it can only end an attempt whose random id the caller knows.
- **2027-01-02 (phase 19): option 4 is chosen after all, by the maintainer.** Writer keeps one list of MCP servers on the desktop too, gives it to both agents there, and a server gets that list. So these parts of this record are changed by [keep one list of MCP servers in Writer](2027-01-02-keep-one-list-of-mcp-servers-in-writer-give-it-to-both-agents-and-send-it-to-a-server.md): each agent's list goes to the same agent only (section 1, question 1); a value that Claude hides is typed for the send (section 1, question 4: it is now typed once, into Writer's list); the two switch settings of a server are set from the list (section 2); there is no sign-in for the desktop's own servers (question 7). The line in the Matrix control room, not built here, is a lane of that phase. Unchanged: no live sync, no token through Writer, the control commands, and that Writer reads and writes no config file of an agent. The code goes on as described here until that phase lands.
