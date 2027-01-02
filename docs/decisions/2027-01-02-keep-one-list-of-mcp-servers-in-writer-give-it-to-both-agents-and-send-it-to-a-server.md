---
status: accepted
date: 2027-01-02
decision-makers: Writer maintainers
---

# Keep one list of MCP servers in Writer, give it to both agents and send it to a server

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §9.2 Phase 19. It is the whole of phase 19. Lane rules: [`phase-19-writer-mcp-list.md`](../../.agents/skills/writer-server-mode-campaign/references/phase-19-writer-mcp-list.md).

**Amends** [give a server the desktop's MCP servers](2026-12-31-give-a-server-the-desktops-mcp-servers-and-sign-in-to-them-from-the-desktop.md) (phase 18): its option 4, "a list Writer owns on the desktop too", was set aside there and is chosen here. A server now gets Writer's list, no longer what each agent has on the desktop (section 8). The list and the sign-in on a server, the control commands and the rule that no token passes through Writer stay. **Amends** [the MCP servers menu](2026-11-24-show-one-mcp-servers-menu-for-every-agent-backend-and-load-the-global-opencode-config-with-its-servers-off.md): for a server on Writer's list, the list says whether it is on, not the two switch settings (section 2). Its rule that Writer reads and writes no config file of an agent holds unchanged.

**This is not** [`SPECs/custom-mcp-spec.md`](../../SPECs/custom-mcp-spec.md). There Writer itself is an MCP client with a palette of tools, and the list is `~/.writer/mcp.json`. Here Writer calls no MCP tool: it keeps a list and hands it to the agents.

**What the maintainer decided (2027-01-02).** Asked: "Are we able to use writer to add mcp to the desktop adn then send that setting and secret to the server ?" The answer was no. They approved this shape:

- "One list in Writer: Settings > Agent > MCP servers, where you add a server once (name, URL or command, keys). Keys go in Writer's secret store."
- "Given to both agents: Writer hands the list to Claude and OpenCode at launch through its own file, as the server side already does. It never writes their config files."
- "Sent to the server as is: the same list and its secrets go over the existing mcp.set path. Because Writer holds the values, nothing has to be retyped; today Claude's hidden values must be typed once."
- "Sign-in from Writer: the existing 'Sign in' step would work for the desktop's own servers too."
- It should also fix the server's list going stale and the two agents having different servers.
- "Yes, new ADR and actually new phase of the same server mode, so update the skill and let's get that built"
- For servers the user already has in Claude Code or OpenCode: "yes import on request". One at a time into Writer's list; the rest stay read-only rows; nothing is imported silently.

Every other choice was made here and is marked **(decided in auto mode, review)** with its alternative. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`. "A server" alone is a Writer server (`writer serve`); "an MCP server" is a third-party one, never Writer's own tools. "The agents" are Claude Code and OpenCode.

## Context and Problem Statement

A user who wants one MCP server in both agents and on their Writer server sets it up three times: in Claude Code, in OpenCode, and in the server's "MCP servers…" step, where the keys that Claude hides are typed again. The copy on the server goes stale and nothing says so.

Phase 18 built nearly everything this needs, for a server only. What the code does today (read 2027-01-02):

| Fact                                                                                                                                                                                                                                               | Where                                                                                                        |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| `McpServerDef` holds names where a value belongs (`SecretRef`). `replace()` writes the values to the secret store, then the list, then drops old values. A value is stored under a hash of its destination, so a key never goes to another address | `ST/agent/mcp_servers.rs`                                                                                    |
| `Store::of(host)` works on any host: the list is `<app data>/mcp-servers.json`, the values are `features.mcp.*`                                                                                                                                    | `ST/agent/mcp_servers.rs`                                                                                    |
| The port that hands the list to an agent is installed on a server only; the desktop's default gives nothing                                                                                                                                        | `F/agent/rust/mod.rs` (`start_host_chats`), `F/agent/rust/host_ports.rs` (`McpServers`), `ST/agent/ports.rs` |
| OpenCode's half returns nothing unless the host is a server                                                                                                                                                                                        | `F/opencode/rust/servers.rs` (`given`)                                                                       |
| The list's on/off is copied into the two switch settings by a three-step plan (off before, list, on after)                                                                                                                                         | `ST/control/mcp.rs` (`SwitchPlan`)                                                                           |
| The sign-in attempts live in `AgentSessions`, which the desktop has too                                                                                                                                                                            | `ST/agent/mcp_auth.rs`, `ST/agent/session.rs` (`mcp_auth`)                                                   |
| A list change on a server is refused while a chat works                                                                                                                                                                                            | `ST/control/mcp.rs` (`set`)                                                                                  |
| Limits of the secret store: 2048 bytes for a value, 256 secrets, 64 KiB in all. It is one keychain item, read once per run, so more servers do not mean more keychain prompts                                                                      | `ST/plugin_secrets.rs`                                                                                       |
| `servers.json` refuses an unknown field, so a new field there makes the file unreadable to an older Writer                                                                                                                                         | `F/server/rust/store.rs` (`HostRecord`)                                                                      |
| The server image has `uv` and `uvx`, and no `node` or `npx`                                                                                                                                                                                        | `packaging/docker/Dockerfile`                                                                                |

Probed for this decision, 2027-01-02, in temporary homes with a local fake model and made-up MCP servers: the same name in the agent's own config and in Writer's file.

| Agent          | Case                                                                    | Result                                                                                           |
| -------------- | ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| Claude 2.1.358 | The name is in the user, local or project config, and in `--mcp-config` | Only Writer's entry starts. No header of the user's entry reaches it                             |
| Claude 2.1.358 | `my-srv.a` in the user's config, `my-srv_a` in Writer's                 | **Both start.** Claude gives both the same tool prefix, so one rule covers both                  |
| OpenCode 2.7.0 | The name is in the global config and in `OPENCODE_CONFIG`               | Writer's entry replaces the other whole: no header, variable or `disabled` of the user's is kept |

**An organization's policy can block a server of `--mcp-config`.** Seen on the maintainer's machine with Claude 2.1.346: "MCP server blocked by enterprise policy" ([2026-12-15](2026-12-15-serve-writers-tools-to-claude-in-process-over-the-chats-stream-json-channel.md)). The local servers of the probe above were not blocked there on 2027-01-02.

Not covered by these probes: Writer's real OpenCode policies (the probe ran with none), an entry of Writer's that is off, SSE servers, and real sign-ins. Lane A records what it needs as fixtures.

How does a user set an MCP server up once, for both agents and for their server, without Writer touching the agents' own setup?

## Decision Drivers

- The maintainer's shape above.
- UX first, security second; every conflict is recorded with the safer option.
- One model and one path for the desktop and the server, and for both agents (DRY > SOLID > KISS).
- The user's keys are in no plain file, log, event or page.
- Writer reads and writes no config or credential file of an agent.
- No new dependency.

## Considered Options

1. **Writer's list on the desktop, in the format and through the code a server already uses; given to both agents; sent to a server (chosen).**
2. Keep phase 18: read each agent's list, send each to its twin, and add a "changed" hint.
3. Writer writes the list into the agents' own configs (`claude mcp add`, `opencode.json`).
4. Writer runs the MCP servers and offers their tools through its own server (a proxy, near `custom-mcp-spec.md`).
5. A list per vault, in the vault (`.writer/mcp.json`).

## Decision Outcome

Chosen: option 1. The server half exists, so the desktop becomes one more host of the same code, and that removes code (`SwitchPlan`, the typed-value drafts) rather than adding a second path.

- Option 2 keeps the retyping and the two agents apart, which is what the maintainer asked to end.
- Option 3 breaks a standing rule, and Claude would show the keys in its own plain file.
- Option 4 keeps the keys away from the agents, the safest option of all. It is rejected for now: Writer would own every server's life, sign-in and protocol, and would need an MCP client. It is what would reduce the accepted risk of section 9.
- Option 5 would put commands that run on the user's computer, and the names of private services, into a folder that syncs and can come from someone else.

### 1. The list and its values

- **The list** is `<app data>/mcp-servers.json` on the desktop, mode 0600, written atomically, by `ST/agent/mcp_servers.rs` only. It is per user, for every vault.
- **Both agents share one list (decided in auto mode, review).** The desktop's file has one slot, `writer`; a server's keeps one slot per agent, because `mcp.set` names one. One function, `slot_of(host kind, backend)`, decides which slot is read; no caller builds a slot name. Alternative: a tick per agent on each server.
- **No switch per vault (decided in auto mode, review).** Alternative: a vault can turn a server off. Left out until somebody needs it: a server that is off everywhere or on everywhere is one fact.
- **The values** are in Writer's secret store as `features.mcp.writer.<server>.<destination>.<name>`. What is a value does not change from phase 18: a header, a variable, all arguments, an address's path and query, an OAuth client secret. As `features.*` secrets they are in no secrets export, so a new computer needs them typed again **(decided in auto mode, review)**; alternative: let an export have them, which would open the rule that keeps a server's tokens from travelling.
- **Revisions.** The file gets two optional parts, absent on a server: `revisions` (a number per server that grows with every change of its definition, its switch or one of its values) and `sent` (section 8). They are never part of `McpServerDef`, so the wire does not change.
- **Nobody but the user changes the list.** No agent tool, no `writer` command, no room and no paired server can. A server never sends a list back **(decided in auto mode, review)**; alternative: a `writer mcp:add` command, which an agent could run too.
- **The list is sealed (decided in auto mode, review).** The desktop's secret store keeps a digest of the list (SHA-256 over its canonical text, with a crate the app already has), under a `features.mcp.writer.` name of its own, written by `mcp_edit.rs` with every change. At every launch of an agent and every read for the page or a send, the file is checked against it. A file that does not match is not given to any agent and is not sent: the page says "The list was changed outside Writer." with **Review…**, which shows every command line and host in the native dialog; a yes seals the file as it is, a no keeps the agents without it. A first list (no digest yet, no file) needs none. Why: every new command is confirmed in a native dialog (section 5), and the writer-cards rule keeps what the user approved out of files an agent can write; without a seal an agent that writes the file adds a command with no question. Alternative: no seal, as an agent that may write outside the vault can change its own config too. A server's file is not sealed: it is a protected file there, which agents cannot write.
- **Every change goes through one module**, `ST/agent/mcp_edit.rs` (new, Tauri-free): put, remove, switch, value, and replace for a server. It owns the lock, the revision and what happens to running chats. `control/mcp.rs` and the desktop's commands both call it.

### 2. On and off

- **One switch for a server, for both agents (decided in auto mode, review).** `enabled` in the list is the truth. `Switches` (`ST/agent/mcp_menu.rs`) is given the list: a name on it is answered by the list, whatever `agent.claude.disabled-mcp-servers` or `agent.opencode.enabled-mcp-servers` say. Those two settings go on for the servers that are only in an agent, with their switches as they are. Alternative: write both settings from the list, as phase 18 does on a server. Rejected: two more copies of one fact, which part when one agent is switched off.
- The same rule holds on a server, so `SwitchPlan` goes. What a phase 18 server stored agrees with its list already, so nothing is migrated.
- A name whose switch would cover another's by prefix (`tools` and `tools__files`) is refused when it is saved, as `mcp.set` does today.

### 3. The same name in an agent

**Writer's entry wins, by exact name (decided in auto mode, review).** Import makes this case on purpose: the original stays in the agent. Alternative: refuse a name an agent has; then nothing could be imported.

| Writer's entry        | The agent has the name too | Claude                                                                         | OpenCode                                   |
| --------------------- | -------------------------- | ------------------------------------------------------------------------------ | ------------------------------------------ |
| On, and can run       | yes or no                  | Writer's entry only                                                            | Writer's entry only                        |
| Off, or it cannot run | no                         | Nothing starts                                                                 | Nothing starts                             |
| Off, or it cannot run | yes                        | The agent's own starts, its tools are withheld (`--disallowedTools`, as today) | Nothing starts (the placeholder, as today) |
| None                  | yes                        | As today, by the setting                                                       | As today, by the setting                   |

- Writer never falls back to the agent's entry: a server the user switched off in Writer has no tools in either agent.
- Claude starts a switched-off server of its own all the same, as it does today. It costs its start, and no tool of it can be called. Accepted **(decided in auto mode, review)**; alternative: a stub entry under that name, which would show as failed.
- **A name that differs only in spelling** (`my-srv.a` and `my-srv_a`) is refused when it is saved, if the agent's list that is known has it: "Claude Code has my-srv.a. Use that name, or another." If it turns up later, the row says "Also in Claude Code as my-srv.a"; both run until one is renamed **(decided in auto mode, review)**; alternative: say nothing, and one rule then covers two servers.

### 4. How each agent gets it on the desktop

- **Claude:** the existing `agent-mcp-claude.json` (0600, app data) with `--mcp-config`, `${NAME}` in it, the values in that child's environment. Never `--strict-mcp-config` for a chat: the user's other servers stay. **With an empty list the arguments and the files are what they are today, byte for byte.**
- **A policy that blocks a server in Claude is obeyed.** The row says "Claude: blocked by your organization", read from Claude's own line on its error stream, and Writer never serves that server to Claude another way. OpenCode gets the list all the same, as it has no such policy **(decided in auto mode, review)**; alternative: keep a server that Claude's policy blocks from OpenCode too.
- **OpenCode:** `mcp.servers.*` of Writer's own `OPENCODE_CONFIG`, with `{env:NAME}`, over the user's global config. Its start gate (2026-11-24, point 5) expects the servers of Writer's list that are on.
- The `McpServers` port is installed on both hosts, and the "server only" guard in `F/opencode/rust/servers.rs` goes. Everything `given()` does on a server holds: the variables of the others are emptied for a `stdio` server, OpenCode's shell wrapper unsets the values, and title, model and version calls get none.
- **A definition must suit both agents (decided in auto mode, review).** Saving refuses what either agent's adapter refuses: a reference mark, a control character, a name of Writer's own. Alternative: allow it for one agent. With OpenCode's feature off its rules are not known; then its start leaves that server out and the row says why.
- **A change while a chat works (decided in auto mode, review).** On the desktop a change is always saved. A working chat finishes with what it has. An idle Claude chat restarts under `agent.auto-reload`. OpenCode runs one process for a window and vault, and its environment cannot change: every one that has no turn running is ended now, the others when their turn is over; the next message starts it again. The page says "Applies when the agent is idle." Alternative: refuse the change, as a server does. Rejected on the desktop, where the user looks at the page while an agent works in the next window. A server goes on refusing.
- A file that cannot be written, or a list that cannot be read: the chat starts without these servers, the log says so without a name or an address, and the rows say it.

### 5. Settings > Agent > MCP servers

One page for both agents, in place of the menu under each **(decided in auto mode, review)**; alternative: keep a menu under each agent and put Writer's list above them. Short labels, no prose.

**Writer's list, first.** A row has: the name; the host, or the command; a state for each agent that is on ("Claude: connected · OpenCode: needs sign-in"); the switch. Its actions: **Edit…**, **Remove**, **Enter `<name>`…** for each missing value, **Sign in to Claude** / **Sign in to OpenCode** where it is needed. Above it **Add server…**, **Import…** and **Check**. Empty: "No MCP servers." Writer's own tools stay the locked row they are.

**Then a group per agent, "In Claude Code" and "In OpenCode"**: what that agent has and Writer's list has not. Name and state, the switch of today (it writes that agent's setting), and **Import**. No Edit, no Remove, no Sign in: that is done in the agent. A server whose name is on Writer's list is not shown a second time.

**Add and Edit** are one form in the shared modal shell: name; "URL" or "Command"; the address, or the command and its arguments one per line; names of headers or variables; an OAuth client id, under "Advanced". SSE is a choice under "Advanced" too. What follows the host in an address, and the arguments, go to the store when it is saved and never come back to the page: Edit shows "3 arguments" with **Replace…**. The value of a header or a variable is never typed here: each name has "Enter…", which opens the secret window with a new purpose, `Purpose::McpValue`, and that writes straight to the store.

- **A new or changed address or command is confirmed in a native dialog (decided in auto mode, review).** The page also runs community plugins, and a command runs on the computer as the user. The dialog shows the whole command line, its arguments too, or the host: a person must see what will run, and a plugin cannot read a native dialog. Turning a server on or off, or removing one, asks nothing in a native dialog. One dialog at a time for a name, and the entry is checked again after the answer (`writer-dialogs`).
- **Editing the address drops its keys**, by the destination hash. The row then says "Enter …" for each. The form says so before it is saved.
- **Removing** deletes the values. It does not sign out: the sign-in is the agent's, and the user signs out there **(decided in auto mode, review)**; alternative: ask the agent to sign out, which only Claude's terminal command offers.
- Limits are said as they are: a value over 2048 bytes, or a full store, is refused with the store's own sentence, and nothing is half saved.
- Pasting a JSON snippet of a server's documentation is a good later addition; it is not in this phase.

### 6. Import

- **Import…** lists what the agents have, read as phase 18 reads it (`BackendOps::mcp_definitions`: `claude mcp list` and `get`, OpenCode's `GET /api/config`), never from their files. Each row has its own **Import**; there is no "Import all" **(decided in auto mode, review)**.
- The entry keeps its exact name, so Writer's wins from then on. **Nothing is changed in the agent**; the row says nothing more about it.
- The dialog of section 5 is the one question of an import.
- **A value that Claude hides** is missing in the new entry: "Enter Authorization…", typed once, and never again for either agent or any server. OpenCode's values come in clear from its API and go straight to the store.
- **Arguments that Claude prints joined by spaces** are a guess when there is more than one. Such a server is saved, but no agent gets it until the user has looked: its row says **Check arguments…**, which opens the secret window with them, as phase 18 does before a send **(decided in auto mode, review)**; alternative: trust the guess.
- A name that is on the list already: "Already in Writer." The other agent's entry of that name is not compared **(decided in auto mode, review)**.
- An imported server starts switched on when it was on in that agent. It is then on for both **(decided in auto mode, review)**; alternative: import everything switched off.
- What cannot be imported shows its reason, as today: a claude.ai connector, a plugin's server, an unapproved project server. They stay in the agent and work there.

### 7. Sign-in on the desktop

The desktop is its own host. `mcp_edit.rs` has the neutral halves of `auth_start` and `auth_finish` (from `control/mcp.rs`), and the flow in the browser (open the page, catch the answer, the paste field) is one piece of code with two transports: a call in this process, or the control channel.

- **The tokens stay in each agent's own store**, as for a server. Writer never sees one.
- **One sign-in for each agent.** The two programs do not share tokens, and Writer copies none.
- **It needs an open vault**, as the agent's program runs in one. With none: "Open a vault to sign in." **(decided in auto mode, review)**; alternative: run it in an empty folder of Writer's.
- **Claude:** its dedicated process (`claude_signin.rs`) with a loopback port of Writer. **OpenCode:** the process of the window that asked. It listens on the redirect's port itself, on this same computer, so Writer must not bind it (recording C17: a start fails with "Is port … in use?" when something has it). Writer opens the page and asks OpenCode how it went until the attempt ends.
- Afterwards every running Claude chat connects again (`mcp_signed_in`). An OpenCode process of another window learns it at its next start, and is ended when idle, as in section 4.
- **Claude erases the sign-in it has when it is asked for a new one.** On the desktop that can be one the user made in Claude Code itself, if name, address and headers are the same. The rule of phase 18 holds: it is asked only for a server that says it needs a sign-in; for a connected one only after the native question ("Any sign-in it has is lost now"); in any other state not at all.
- A server that is only in an agent is signed in to there. Importing it is the way to do it from Writer **(decided in auto mode, review)**; alternative: run the flow on a definition read from the agent.

### 8. Sending it to a server

- **The step sends Writer's list, and only that.** One list with a tick each (a server that is on is ticked), one **Send**, one native question, then one `mcp.set` for each agent the server has **(decided in auto mode, review)**; alternative: a list and a Send for each agent, as in phase 18. No new control command and no new field: a server of phase 18 takes it.
- **What an agent has and Writer has not is no longer sent (decided in auto mode, review).** The step links to **Import…** for it. Alternative: go on sending both. Rejected: two sources for one list is what makes it stale. The reading of phase 18 stays for the rows and the import.
- **Nothing is retyped**: the values are read from the store at the moment of the send. `Purpose::Held` and the values in the drafts go.
- **If one agent's half fails**, the other's stands. The step names the agent that has not got it, and Send sends again **(decided in auto mode, review)**; alternative: take the first half back. A missing value blocks the send of that server alone: its row says "Enter …" and it cannot be ticked.
- **"MCP servers changed."** After a send that worked, `sent` in the desktop's file has, for that server and agent, the revision of each name that went and the names left out. When the list now differs, the server's row says "MCP servers changed" and **Send…** opens the step. It is one pure function over one file. A server left out on purpose does not count until it changes. A server that was never sent to with this list says nothing, one of phase 18 included **(decided in auto mode, review)**; alternative: say "not sent". It lives in this file and not in `servers.json`, so an older Writer can still read its servers **(decided in auto mode, review)**. Forgetting a server removes its part.
- **No live sync (decided in auto mode, review).** Sending is the user's act: it hands keys to another machine and can lose a sign-in there. Alternative: send by itself when the list changes.
- **A server that is set up already** keeps what it has until the next send. What is only there is shown as "not in Writer", and the question names what will go: "Removed there: …". **With an empty list, Send is off, and "Remove all from the server" is a separate action**, so an upgrade never offers to wipe a server by default **(decided in auto mode, review)**.
- **A command the image has not** is "Not on this server" and stays off, as today. `uvx` is there. **`npx` is not**, so most published `stdio` servers do not run on a server. Writer installs nothing; adding Node to the image is an open question below.
- **The line in the Matrix room is in this phase (decided in auto mode, review).** Phase 18 left it out. When a server that is on comes to need a sign-in, each control room is told once, until it is connected again: "`<name>` needs a sign-in. Open Writer on your computer." The point `agent.mcp-attention` carries it, as `git.sync-attention` does for Git. It has the name and the agent, no address and no reason. A restart can say it once more. A server lane of its own, as nothing else of the phase touches the gateway.

### 9. UX and security conflicts

| Conflict                                                                                                                                                                                                       | Chosen                                                     | The safer option                                                        | The risk accepted, and what would reduce it                                                                                                                                                                        |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- | ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| The keys are in the agent's environment. Claude's shell can print them; OpenCode's has them unset                                                                                                              | As on a server                                             | Writer runs the MCP servers (option 4)                                  | An agent that is talked into it can read them and a transcript can show them. It is no worse than Claude's own setup, whose plain file the agent can read. Option 4, or a wrapper for Claude's shell, would end it |
| A `stdio` server that is only in an agent's own config inherits that agent's environment (recordings K8, K10 and C16), so it sees the keys of Writer's list. Writer empties them only in the entries it writes | Accepted                                                   | Give Writer's list only when the agent has no `stdio` server of its own | Such a program runs as the user already and can read what the user can. Importing it ends it for that server; option 4 ends it for all                                                                             |
| The address and the arguments are typed in a page that community plugins share, and can hold a key                                                                                                             | Typed there; moved to the store at once; never sent back   | Typed in the secret window                                              | A malicious plugin could read them while they are typed. Keys in headers and variables are not exposed. Moving the whole form to the secret window would end it                                                    |
| An agent on the desktop can write Writer's app data, this list included. It could add a command, or point a server at another address                                                                          | The safer option: a digest in the secret store (section 1) | The same                                                                | None from the file. An agent that may write outside the vault unasked can still change its own agent's config, which Writer does not own. The user meets one more question when they edit the file by hand         |
| A start from Writer can sign Claude Code out of the same server                                                                                                                                                | The question of section 7                                  | No sign-in from Writer                                                  | The user is told first. A request of Claude's that keeps the old sign-in until the new one is there would end it                                                                                                   |
| A send gives a server the keys of both agents' servers                                                                                                                                                         | One question, which counts them                            | One question for each agent or each server                              | More keys leave at once than before. Each server can be unticked                                                                                                                                                   |
| A policy that blocks an MCP server in Claude does not stop OpenCode                                                                                                                                            | Each program's own rules hold for it                       | Block it for both                                                       | The user could add it to OpenCode by hand today. A list of blocked servers that Writer reads would be needed to do more                                                                                            |
| A Matrix room learns the name of an MCP server                                                                                                                                                                 | Name only                                                  | No line                                                                 | Control rooms are encrypted and only hold paired people                                                                                                                                                            |

Telemetry: none.

### 10. What the user sees when something fails

| What                                                | Shown                                                                                                                                   |
| --------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| The keychain is locked or refuses                   | Rows: "Its secrets could not be read". The chat starts without those servers                                                            |
| The list is damaged                                 | "The list is damaged." with **Start again** (asked first). Nothing overwrites it until then. Chats start without it                     |
| The list does not match its seal                    | "The list was changed outside Writer." with **Review…** (native dialog, every command line and host). Chats start without it until then |
| A value is missing                                  | "Enter `<name>`…". The server is left out of chats and of a send                                                                        |
| A command is not on this computer                   | "Not on this computer"                                                                                                                  |
| An organization's policy blocks it in Claude        | "Claude: blocked by your organization"                                                                                                  |
| An agent is off or not installed                    | Its state is not shown; the list still works for the other                                                                              |
| An agent does not answer a check                    | The last state stays, with "Could not check Claude" and Check                                                                           |
| The port of a sign-in is taken, or no browser opens | For Claude the address and the paste field, as on a server. For OpenCode its own error: it owns the port                                |
| The server works on a chat while the list is sent   | "A chat on the server is working: try again when it is done", as today                                                                  |

### Consequences

- Good: an MCP server is set up once, and both agents and every Writer server have it.
- Good: a key that Claude hides is typed once for good.
- Good: one list, one switch rule and one sign-in flow; the `SwitchPlan`, the typed drafts and `Purpose::Held` go.
- Good: the user is told when a server's list is behind.
- Bad: three places can now define an MCP server on the desktop. An imported one is in two of them, and a later change in Claude Code does not reach Writer.
- Bad: turning a server on turns it on for both agents.
- Bad: keys reach the environment of desktop agents (section 9).
- Bad: what was sent from an agent's own list before must be imported once, or the next send drops it. The question names it.
- Bad: an edit restarts OpenCode's process, so its next message is slower.
- Neutral: both agents still read their own config. Writer's list adds to it.

## Implementation Plan

Phase branch `feat/phase-19-writer-mcp-list`, one stacked pull request for each lane, one pull request to the default branch at the end. **Dependencies: none added.** No new setting; the help text of the two switch settings says which servers they are for. Order:

1. **A** and **E** beside each other. A first pins the types and the command names (its first commit), so B and D can be written against them.
2. **B** and **D** beside each other, after A.
3. **C**, after B and D.
4. The container proof and the documents.

| File                                                               | Touched by | Who goes first                                                                                           |
| ------------------------------------------------------------------ | ---------- | -------------------------------------------------------------------------------------------------------- |
| `ST/secret_confirm.rs`, `ST/secret_entry/transfer_tests.rs`        | A, B, D    | A moves the `replace(` pin to `agent/mcp_edit.rs`; B adds its own function; D changes `send_mcp_servers` |
| `ST/secret_entry.rs`                                               | B, D       | B adds `McpValue`; D removes `Held`. Different arms: the second to land merges                           |
| `F/agent/web/bindings.ts`, `F/server/web/bindings.ts`              | B, C, D    | Generated. Regenerate after each merge, never merge by hand                                              |
| `F/agent/web/` MCP page, `F/server/web/components/mcp-sign-in.tsx` | B, D, C    | C comes last and puts the one sign-in component in both                                                  |
| `F/server/rust/mcp_signin.rs`, `loopback.rs`                       | C          | D does not touch them                                                                                    |
| `ST/agent/session.rs`                                              | A, E       | E adds one call where a state is observed                                                                |

**Gates of every lane.** `pnpm exec vp check` and `vp test`; `cargo fmt --check` and `cargo clippy`; the tests of its modules; **and every test that scans the sources**: `host_env::`, `path_inventory`, `test_script::` (with `no_fake_polls_with_sleep`), `agent::boundary_tests`, `features::core_names_no_feature_tests`, `features::contract_tests`, `features::escape_hatch_tests`, `opencode::import_graph_tests`, `secret_entry::transfer_tests`, `commands::tests` (the sync allowlist), `control::tests` (the command table and its vectors), the features' `bindings` tests and `golden`. On the web: `modal-inventory`, `dialog-inventory`, `agent-tool-boundary` and the startup graph. Find others by what they do (they reach `CARGO_MANIFEST_DIR` and read `.rs`), not by name.

**Patterns to avoid in every lane:** reading or writing a file of an agent; naming OpenCode in `ST/agent/` or `F/agent/`; a value or an address with its path in a log, an event, a `Debug`, an error or a page; a second caller of `mcp_servers::replace`; a branch on "desktop or server" outside `slot_of` and the refusal while a chat works; a native dialog from anything but a click.

### Lane A: one list for both agents (Rust core)

- **Scope.** The list and every change to it, one switch rule, and both agents started with it on the desktop. No page, no sign-in on the desktop, no change for a server but the simpler code.
- **First step, fixtures.** Record in the repo, with the tools' own helpers: `ST/agent/fixtures/tools/k12_mcp_same_name.py` (the table of section 3 for Claude: each scope, off with `--disallowedTools`, the other spelling) and `F/opencode/fixtures/tools/s53_mcp_same_name.py` (the same with Writer's real policies and placeholders, and an SSE server; listed in `run.py` and the README). If a result differs from section 3, stop and report.
- **Files.** `ST/agent/mcp_servers.rs` (`slot_of`, `revisions`, `sent`, `changed_since`, the canonical text for the seal), `ST/agent/mcp_edit.rs` (new; the seal: written with every change, checked at every read on the desktop; from `ST/control/mcp.rs`: the change, the list with its states, `auth_start`, `auth_finish`, with an error type of its own), `ST/control/mcp.rs` (thin: wire types, error codes, revocation), `ST/agent/mcp_menu.rs` with `apps/desktop/shared/agent-mcp/` and `apps/desktop/src/lib/switches.ts` (the list over the setting), `ST/agent/session.rs`, `ST/agent/runner.rs`, `ST/agent/ports.rs`, `F/agent/rust/mod.rs`, `F/agent/rust/host_ports.rs`, `F/opencode/rust/{servers,config,driver}.rs`.
- **Removes.** `SwitchPlan`, `write_switches`, the `HostKind::Host` guard of `given()`.
- **Follow.** `replace()` (values, list, old values); `mcp_replaced` and `mcp_switched` for what runs; `told_once.rs`.
- **Tests.** The table of section 3: entry (on, off, unavailable, none) × the agent has the name × stored switch × agent, asserting what starts and what the model is offered. With an empty list: arguments, files and goldens unchanged for both agents. A change while a chat works: saved, that chat untouched, OpenCode's process ended once its turn is over, in each window. A damaged list. The policy line of Claude (a fake program prints it) is a state of its own, for that server only. Two changes at once. A changed address gets no old key. A `stdio` server of the agent's own config beside one of Writer's: what it sees of the values, written down as the accepted case of section 9. A phase 18 file on a server loads and its switches mean the same. Marker test: no value in the file, a log, an event or `mcp.list`. The seal: a file changed behind Writer's back (a new command, another address, a switch) is given to no agent and to no send, and says so; a yes in the native question seals it, a no changes nothing; a first list needs no seal; a server's file is not checked; no new crate.

### Lane B: the page, the form and the import

- **Scope.** Settings > Agent > MCP servers and the commands behind it. A row that needs a sign-in says so; the button comes with lane C.
- **Files.** `F/agent/rust/commands/mcp.rs` (`agent_mcp_list`, `_save`, `_remove`, `_switch`, `_enter`, `_importable`, `_import`, `_check`; in `F/agent/feature.json` and the bindings), `F/agent/web/agent-mcp.tsx` split into `F/agent/web/mcp/` (the page, a row, the form, the import), `F/agent/web/agent-section.tsx`, `ST/secret_entry.rs` (`Purpose::McpValue`), `ST/secret_confirm.rs` (`add_mcp_server`), `F/agent/settings.schema.json` (help text), `apps/desktop/src/lib/mcp-state.ts`.
- **Removes.** The menu under each agent, and its second copy of Refresh. `agent_mcp_servers` and `agent_mcp_apply` stay, for the servers that are only in an agent.
- **Follow.** `F/server/rust/mcp_setup.rs` for reading definitions and opening the secret window; `F/server/web/components/mcp-step.tsx` for one job at a time and the newest answer; `ModalShell`; `commands::blocking`.
- **Avoid.** Keeping a read value of OpenCode's outside the one function that stores it; sending the address's path or the arguments back to the page.
- **Tests.** `F/agent/tests/agent-mcp.test.tsx`: both groups, no double row, a state for each agent, the switch writes the list for Writer's rows and the setting for the others, every failure of section 10. Rust: a declined dialog writes nothing; a second click opens no second dialog; the entry changed while the dialog was open; a full store; an import of a hidden value, of several arguments (no agent gets it before the check), of a name that exists, of another spelling; the original is untouched (the fake program sees only `list` and `get`).

### Lane C: the sign-in on the desktop

- **Scope.** One sign-in flow for the desktop's list and for a server's, in both pages.
- **First step.** Check against the real OpenCode in a temporary home, with the page opened by a request, that it catches the answer itself and ends `connected` with nothing sent by Writer. Recording C17 shows that it binds the port, not that. If it does not, stop and report.
- **Files.** `F/server/rust/loopback.rs` moves to `ST/agent/mcp_loopback.rs`; the flow of `F/server/rust/mcp_signin.rs` moves to `ST/agent/mcp_signin_flow.rs`, Tauri-free, over a `SignInHost` trait (start, finish, cancel, state) with two implementations: the control client (`F/server/rust/mcp_signin.rs`, thin) and this process (`F/agent/rust/commands/mcp_signin.rs`). `F/server/web/components/mcp-sign-in.tsx` moves to `apps/desktop/src/components/mcp-sign-in.tsx`, used by both pages; the event becomes one for each owner. `ST/agent/mcp_auth.rs` and `F/opencode/rust/mcp_signin.rs`: an offer says whether the agent listens itself (`Listens::Agent`), and then Writer binds nothing and asks for the state. `F/agent/web/components/skills-chip.tsx`: "Sign in…" of a local chat opens the page.
- **Follow.** writer-dialogs: one for each server and agent, Cancel never waits, each pending state ends on every path.
- **Test support.** No fake OAuth provider is in the repo: phase 18's was a scratch script. This lane adds one, `apps/desktop/shared/capture/fake_mcp_oauth.py` (standard library, 127.0.0.1 only: an MCP server behind OAuth with PKCE, dynamic registration, a renewal that can be refused, and a second MCP server that checks a header key). The container proof uses it. Rust tests go on with fake programs, as in phase 18.
- **Tests.** The existing loopback and sign-in tests move with the code and pass unchanged for a server. New: both agents on the desktop rig end `connected`; OpenCode's port is never bound by Writer; the `conflict` question and its no; the window closes in the middle; another window's chats connect; no vault; no code, state or address in any log or event.

### Lane D: sending, and "changed"

- **Scope.** The server step sends Writer's list to each agent of a server, and the server's row knows when the list is ahead.
- **Files.** `F/server/rust/mcp_setup.rs` (one list, values read at the send, one call for each agent, `sent` written through `mcp_edit.rs`), `F/server/rust/store.rs` and `commands.rs` (forgetting a server forgets its `sent`), `ST/secret_confirm.rs` (`send_mcp_servers`: both agents, what goes away), `F/server/web/components/mcp-step.tsx`, `server-section.tsx`, the bindings.
- **Removes.** `Purpose::Held`, the values in `Drafts`, `server_mcp_enter`, the reading of an agent's definitions in this feature.
- **Follow.** An answer to "what would be sent" comes from Rust with a revision, as today.
- **Avoid.** A change of `mcp.set` or `mcp.list`; a field in `servers.json`; a look at the server to find out whether the list changed.
- **Tests.** `F/server/tests/mcp-step.test.tsx` and `F/server/rust/mcp_setup_tests.rs`: one click, two calls; one of the two fails; a missing value; **an empty list never sends, and "Remove all from the server" is asked**; the names that go away are in the question; "changed" for an edit, a switch, a value, a new server, a removed one, one left out; not for a server never sent to; a server of phase 18 (recorded replies) takes the call.

### Lane E: the line in the Matrix room

- **Scope.** One line in the control rooms when an MCP server of a server needs a sign-in. Host only.
- **Files.** `ST/agent/api.rs` (the point `agent.mcp-attention`), `ST/agent/mcp_menu.rs` or `session.rs` (where a state is observed; on a host only), `F/gateway/rust/mod.rs`, `F/gateway/rust/attention_tests.rs`.
- **Follow.** `git.sync-attention`: `ST/git/api.rs`, `ToldOnce` in `F/git/rust/runtime.rs`, `attention_line`.
- **Tests.** Told once until connected again, in each control room; the same MCP server in both agents is one line; a server that is off says nothing; what was not said yet and is settled is not said; no address and no reason in it; a name with a line break or markup is plain text.

### Verification

- [ ] `node scripts/check-adr.cjs --dir docs/decisions` passes, and this record is in the index.
- [ ] With an empty list, the goldens and the argument tests of both agents are unchanged.
- [ ] The table of section 3 is a test, and the two fixtures are in the repo.
- [ ] One server added in Writer is `connected` in a chat of each agent, with the real programs in temporary homes and a fake MCP server that checks the key.
- [ ] After every operation of this phase, no file under the temporary `~/.claude`, `~/.claude.json` or `~/.config/opencode` has changed by Writer's hand (the agents' own writes at a sign-in are listed and expected).
- [ ] A marker value of a header, a variable and a client secret is in the secret store and in no file, log, event, page or dialog. One in an argument or an address's path is in the store, and elsewhere only in the form while it is typed and in the native question.
- [ ] An import of a server with a hidden header asks for it once; the send to a server then asks for nothing.
- [ ] A native dialog comes before a new or changed address or command, and a no writes nothing.
- [ ] A list file changed outside Writer reaches no agent and no server until it was reviewed in the native dialog.
- [ ] `mcp_servers::replace(` has one caller, `slot_of` is the one place that names a slot, and `SwitchPlan` and `Purpose::Held` are gone (source tests).
- [ ] **Container proof.** In the image, a server set up from a desktop whose Writer list has one MCP server with a key and one with OAuth against the fake provider: after one Send both are there for Claude and for OpenCode; the key server is `connected`; the other is `connected` after a sign-in for each agent; the keys are in no plain file of the data folder. **"The desktop" is its Rust half in a test, with a store in memory, the native answer given by the test and the browser played by a request**: no window and no real browser.
- [ ] In the same proof, a switch or an edit makes "changed" true, and a second Send makes it false.
- [ ] In the same proof, when the fake provider refuses a renewal: `needs-auth` on the server, one line in the (fake) control room, and a sign-in makes it `connected`.
- [ ] A list sent by phase 18 survives the update of the server, and an empty Writer list does not remove it.

**Cannot be proven unattended, for the maintainer:** the page, the form and the dialogs in a real window; the real keychain; a sign-in with a real provider in a real browser; whether Claude Code keeps or loses its own sign-in to an imported server (it needs the real home); a model that calls the MCP tool in a chat of each agent; a real organization policy that blocks one; the line in a real Matrix room.

## Pros and Cons of the Options

### 1. Writer's list, given to both agents and sent

- Good: one setup; the values are at hand; the code exists and is tested on a server.
- Bad: a third place that defines MCP servers, and keys in the agents' environment.

### 2. Phase 18 with a "changed" hint

- Good: nothing new on the desktop; the agents stay the one source.
- Bad: what Claude hides is typed for each server; the two agents stay apart; "changed" would need a slow read of both programs.

### 3. Write the agents' configs

- Good: the servers work in the terminal too.
- Bad: it breaks a standing rule, puts keys in plain files, and a later change there has two owners.

### 4. Writer runs the MCP servers

- Good: no key reaches an agent, one sign-in serves both, one place for approvals.
- Bad: an MCP client, process care, OAuth and renewal in Writer, and every result passes through it. Far larger than the need.

### 5. A list in the vault

- Good: it comes along to another computer.
- Bad: a vault could bring commands that run on the user's machine, and the list of services would sync to everyone with the vault.

## More Information

**Open question for the maintainer.** It stops no lane.

1. **Node in the server image.** Without `npx`, MCP servers published on npm do not run on a server; only remote ones and `uvx` ones do. Adding Node makes the image larger and is a new runtime to keep patched. The plan is without it.

**"Review:" lines for `TODOS.md`** (the lead adds them):

- Review: phase 19, one list (decided in auto mode, [ADR](2027-01-02-keep-one-list-of-mcp-servers-in-writer-give-it-to-both-agents-and-send-it-to-a-server.md)): one list and one switch for both agents, per user with no switch per vault; the alternatives are a tick per agent and a switch per vault.
- Review: phase 19, same name (decided in auto mode): Writer's entry wins over the agent's and never falls back to it; when Writer's is off, Claude still starts its own entry with its tools withheld; a name that differs only in spelling is refused.
- Review: phase 19, desktop changes (decided in auto mode): a change is saved while a chat works and applies when the agent is idle; a definition must suit both agents; a server that an organization's policy blocks in Claude is still given to OpenCode.
- Review: phase 19, questions (decided in auto mode): a native dialog for each new or changed address or command and each import, with the whole command line in it; no "Import all"; guessed arguments are checked before an agent gets the server; addresses and arguments are typed in the page that community plugins share.
- Review: phase 19, sign-in (decided in auto mode): only for servers on Writer's list and with a vault open, one for each agent; Remove does not sign out; a new sign-in can sign Claude Code itself out of that server, asked first.
- Review: phase 19, sending (decided in auto mode): a server gets Writer's list only, what is only in an agent must be imported first; no live sync, only "MCP servers changed", and nothing for a server that never got this list; one Send for both agents, where one half can fail alone; "Remove all from the server" is its own action.
- Review: phase 19, risks accepted (decided in auto mode): MCP keys are in the environment of desktop agents, where a `stdio` server of the agent's own config sees them too; the keys are in no secrets export. The list file is sealed by a digest in the secret store, and a file changed outside Writer is reviewed in a native dialog before any agent gets it (the draft had no seal; the lead chose the safer option, as it costs the user nothing in normal use).
- Review: phase 19, the Matrix room (decided in auto mode): each control room is told once when an MCP server needs a sign-in, with its name.
- Question for you, phase 19: add Node (`npx`) to the server image, so that MCP servers from npm run there?

**When to look at this again:** when Claude shares a way to start a sign-in without dropping the old one; when an agent offers MCP servers a secret that its shell cannot see; when somebody needs a server in one vault or one agent only.

**Related:** [hand Writer's MCP server to every backend through its adapter](2026-11-19-hand-writers-mcp-server-to-every-agent-backend-through-its-adapter.md); [serve Writer's tools to Claude in-process](2026-12-15-serve-writers-tools-to-claude-in-process-over-the-chats-stream-json-channel.md) (Writer's own tools stay on that channel and are not on this list); [keep a server's secrets in `pass`](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md).
