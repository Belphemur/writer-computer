---
status: accepted
date: 2026-12-31
decision-makers: Writer maintainers
---

# Give every agent on a server all of Writer's tools over the desktop's own route

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §2.3, §5.4, §6.7, §9.2 Phase 15; [`SPECs/opencode-backend-spec.md`](../../SPECs/opencode-backend-spec.md) (the server section); [`SPECs/agent-python-sandbox-spec.md`](../../SPECs/agent-python-sandbox-spec.md). Lane 2 of [phase 15](../../.agents/skills/writer-server-mode-campaign/references/phase-15-server-parity.md).

**Supersedes in part** [serve Writer's tools to agent children on a server through the host](2026-12-30-serve-writers-tools-to-agent-children-on-a-server-through-the-host.md), which was accepted and never built. Its goal stands (OpenCode has every tool, `cut_off` goes, the checks on who may call). Its means were made for two users and go: a second endpoint in a shared folder, two commands of its own, the helper that looks across users, the child that runs no handler. Needs [the image with one user](2026-12-31-run-the-server-image-under-s6-overlay-with-one-user.md).

**What the maintainer decided (2026-12-31):**

- "Opencode needs access to all tools this is a requirement."
- "We need all of this make a new phase with it", of a list that starts with "Python tool and skill scripts are refused on the image until results can be copied back safely between the two users".

How it is built was designed here and is marked **(decided in auto mode, review)**. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`.

## Context and Problem Statement

On the desktop OpenCode's plugin runs `writer tool …`, which asks the app over a local socket. A server opens no socket, so `cli::mcp::cut_off` hides and refuses OpenCode's chat-bound tools: Python, secrets, temp storage and skills. Python is also refused for Claude on the image, because the script's user and the host's differ. With one user both reasons are gone. What does it take to make a server behave as the desktop?

## Considered Options

1. **The desktop's socket, opened by the host (chosen).**
2. The two-command endpoint of the 2026-12-30 decision, kept with one user.
3. Leave the cut, and tell OpenCode's users to use Claude.

## Decision Outcome

Chosen option: 1. It has the least to build and the same rules in both places. Option 2 sends every `writer` command of the agent to the host because a child of another user could not open the host's index, repository or settings. One user can.

### 1. One socket, the same one

- `ServeHost` starts `ipc::server` in its data folder, as `commands/ipc.rs` does on the desktop: the same folder name, token, modes (0700, 0600), peer check (`geteuid`), protocol and limits. It already has the dispatcher (`app_link`, `ST/serve/host.rs`); only the listener is missing.
- **The commands are the desktop's registry.** What needs a window (`open`, `active`) answers that there is none. No `control.*` command is on it, as today. That was the one good reason for a registry of its own, and it holds without one.
- `peer::allowed` and `level_below` work as they are: the host may read `/proc/<pid>/exe` of its own user's processes, as long as those are dumpable. The `writer` a plugin starts must therefore not set the flag that `writer serve` sets.
- The checks stay: a chat-bound call needs the chat's key, Writer's own program below that chat's backend, the vault, and the tool call the host saw running (D6 of the [plugin decision](2026-12-02-deliver-writers-tools-as-each-backends-own-plugin-with-mcp-as-one-route.md)).
- A folder chosen for `--data-dir` that is also a running desktop app's: the socket there is live, so the host does not open it and stops with a line. Two programs on one data folder is refused already by `serve.lock` for two hosts.

### 2. Each piece made for two users

| Piece                                                                                             | Fate                                                                                                                                                                                                                                 |
| ------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `cli::mcp::cut_off`, `CUT_OFF`, `WRITER_MCP_NATIVE` on a host, `NoSkillRun`, `for_agent(cut_off)` | **Goes.** `WRITER_MCP_NATIVE` keeps its desktop meaning: chat-bound tools come from the plugin, not from the MCP server                                                                                                              |
| `/data/agents/shared` and `ChildFiles`                                                            | **Goes** in lane 1. OpenCode's config, plugin and launcher are in the data folder, as on a bare host. The gate refuses that folder to the agent's tools, not to the OpenCode program                                                 |
| The separate launcher path (`cli_launcher::dir_for`)                                              | **Shrinks** to the desktop's                                                                                                                                                                                                         |
| The settings snapshot (`settings_snapshot.rs`, `WRITER_HOST_SETTINGS`)                            | **Goes.** The child needs one fact, where the data folder is (its own XDG folders are the agents'), given in one variable. It then reads the settings, the index and the device id of the server, as `writer` in a desktop chat does |
| `pysandbox/on_host.rs`                                                                            | **Goes**, with `REFUSAL`, `no_scripts` and its eight callers. Its question, "is the script's user another one?", has one answer now                                                                                                  |
| The helper that asks about a program as the agent                                                 | **Goes** in lane 1                                                                                                                                                                                                                   |

### 3. Python on the image

One user makes the copy back of a run's results the desktop's. What is left is the sandbox, and there **Docker is in the way**.

| Probed 2026-12-31, uid 1500, Docker 29.9.2, kernel 6.18 (arm64)                                              | Result                                                                                                      |
| ------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------- |
| `bwrap` under Docker's defaults                                                                              | `No permissions to create a new namespace`                                                                  |
| Landlock under Docker's defaults                                                                             | Works: ABI 7, writes outside the allowed folders refused                                                    |
| `bwrap` with `--cap-add SYS_ADMIN`                                                                           | `pivot_root: Operation not permitted`                                                                       |
| `bwrap` with a seccomp profile that allows seven more calls                                                  | `Can't mount proc on /newroot/proc`                                                                         |
| **The same and `--security-opt systempaths=unconfined`**, with Writer's own options (`--unshare-all --proc`) | **Runs**, also with `no-new-privileges`. An overlay works on a volume and fails on the container's own disk |

So with nothing added, `pysandbox::policy::host` falls back to Landlock. It gives **offline runs only** ("online runs need bubblewrap on Linux"), no copy-on-write view of the vault, and no folder grant whose credential files must be hidden. That is less than the desktop has, and the ruling asks for parity. So:

- **The desktop adds two options to the `docker run` it makes (decided in auto mode, review):** `--security-opt seccomp=<file>`, Docker's default profile and `clone`, `clone3`, `unshare`, `setns`, `mount`, `umount2`, `pivot_root`; and `--security-opt systempaths=unconfined`. The file is Writer's, made from Docker's published one by a script and shipped with the app. The Docker client reads it, so it works for another machine too.
- **A `docker run` written by hand** needs the same two. Without them Python still runs, offline. The server's documentation has the line and the file. `host.info` says which sandbox is in force, and the server's row says "Python: offline only" when it is Landlock.
- **What it costs.** Seven system calls that Docker normally keeps from a container, and the paths under `/proc` and `/sys` it normally hides. A user in the container can make namespaces, a part of the kernel with a history of holes. In exchange each script gets a sandbox of its own. The service has no capability either way.
- **A machine with AppArmor** (Ubuntu, Debian) may refuse the mounts under Docker's profile and need `apparmor=unconfined` as well. The probe's machine has no AppArmor: **not proven**. Lane 2 tries it on CI's Ubuntu and adds the option only if it is needed.
- Runs are staged under `/data`, which is a volume, so the overlay has the disk it needs.
- Only a real `run_python` in the image proves this. It is a check of `verify-container.sh`.

### 4. The shell gate judges OpenCode's shell, in auto mode too

Asked by the lead, read in the code: **yes, but not where one would look.** The plugin has two hooks. `permission.evaluate` handles two of OpenCode's own rules and never looks at a shell command. The gate is in `tool.execute.before` (`F/opencode/rust/plugin_tools.rs`): each call of the shell tool, a Code Mode script's inner ones included, asks `writer shell_gate`, and a refusal throws, whatever the mode. When OpenCode then asks for permission, Writer answers from the same decision a second time (`permission_step`, `ShellGate::answer_ask`): a refusal is a reject before `auto` is looked at. Without an answer in 8 seconds the call is refused. `host_tests::the_gate_of_its_shell_answers_as_the_host_does` proves the gate's answer on a host. No test runs the plugin's hook in auto mode against a server: lane 2 adds it.

Three limits, all true for Claude as well:

1. **The gate sees the shell only.** File tools are the gap that lane 1 closes ([image decision](2026-12-31-run-the-server-image-under-s6-overlay-with-one-user.md), section 5).
2. **It reads text.** A script file, or a word built at run time, passes.
3. **The plugin file is in a folder the agent's user can write.** It is checked before OpenCode starts and not after. A changed file counts at the next start, where it is put right first.

**What a shell command needs in auto mode on a server (decided in auto mode, review).** Today every shell command of a server's chat is refused, or is a card when `gateway.command-approvals` is on, in every mode (`ShellPolicy::Gateway`). The ruling on cards says that in auto mode only changed skills and Python with secrets ask. So in auto mode a command the gate does not refuse runs with no card, as on the desktop; the setting goes on to decide for the other modes. This takes away the one thing that would show the user a command that gets past the gate.

### Non-goals

- No new command for the agent, no new protocol, no TCP.
- No Docker socket, no privileged container.
- No image rendering on a server (`chart:preview`, `excalidraw:export`): it needs a window.

### Consequences

- Good, because OpenCode and Claude have the same tools on a server and on the desktop, with one route to keep.
- Good, because about six mechanisms made for the second user are removed.
- Bad, because the socket has the desktop's whole registry, more than the two rows planned.
- Bad, because full Python needs two options that loosen the container.
- Neutral, because the agent's `writer` again opens the index in its own process, as on the desktop.

## Implementation Plan

- **Affected paths**
  - `ST/serve/host.rs`, `ST/ipc/server.rs`: the listener, started after the settings and before the features, closed first. `ST/commands/ipc.rs` and the host share the start.
  - `ST/cli/{mcp,mod,shell_gate}.rs`, `ST/agent/{session,shell_gate,gate_source,env}.rs`, `ST/features/guidance.rs`, `ST/settings_snapshot.rs`, `ST/config.rs`: the removals.
  - `ST/pysandbox/{on_host,app_run,mod}.rs`, `F/python/rust/{guidance,mod}.rs`, `F/skills/rust/{guidance,write}.rs`.
  - `F/opencode/rust/{servers,server,plugin_tools,host_tests,transport_tests}.rs`.
  - `F/server/rust/commands.rs` (`docker_run_args`), the profile and its script in `packaging/docker/`, `ST/control/commands.rs` (`host.info`).
- **Dependencies**: none.
- **Patterns to follow**: the tests of the 2026-12-30 decision that are not about a second uid; the fake `opencode`.
- **Patterns to avoid**: a list of tools for a server; a branch on the backend's name; a whole seccomp profile kept by hand.

### Verification

- [ ] `grep -rn "cut_off\|CUT_OFF\|on_host\|WRITER_HOST_SETTINGS"` finds nothing in the Rust code.
- [ ] On a real `ServeHost` with the fake OpenCode: its tool list equals the desktop's for the same switches, compared as sets, and each chat-bound tool answers once.
- [ ] A process outside the backend's tree with the right token is refused for a chat-bound call, and a key of another chat is refused.
- [ ] `open` over a host's socket says that there is no window, and `secrets.put` is unknown.
- [ ] The plugin's hook in auto mode on a host: `secret-tool lookup …`, `cat /data/writer/config.json` and `pass show x`, direct and from a Code Mode script, do not run; `ls` does, with no card.
- [ ] In the image, started with the desktop's own arguments: `run_python` offline, online, with a secret, with a dependency through `uv`, writing a note and reading it back; `skill_run`; the sandbox named by `host.info` is `bwrap`.
- [ ] The same image with plain `docker run`: offline runs, online says why not, and `host.info` says Landlock.
- [ ] In the image, the real OpenCode completes one call of every Writer tool (the maintainer's login, or a run with a local provider).
- [ ] A Python run in the image cannot read `/data/writer`, `/data/pass` or the bus.

## Pros and Cons of the Options

### 1. The desktop's socket (chosen)

- Good, because every rule is tested on the desktop already.
- Bad, because it leans on one user: a second one would bring all of it back.

### 2. The two-command endpoint

- Good, because a caller reaches two commands only, and the host alone holds the index.
- Bad, because it is a second way for `writer` to run, with its own failures, made for a boundary that is gone.

### 3. Leave the cut

- Good, because nothing is built.
- Bad, because the maintainer calls the tools a requirement.

## More Information

- The profile in the probe was Docker's published default (the `moby/profiles` repository, read on 2026-12-31) with one more rule.
- For the maintainer to look at: the two Docker options, and shell commands without a card in auto mode on a server.
- Revisit if Docker allows user namespaces by default, or if a run no longer needs its own `/proc`: then one option is enough or none.
- **2026-12-31, as built (phase 15 lane 2; decided in auto mode, review).** The socket is in the agents' shared folder, not the data folder. The settings snapshot and `/data/agents/shared` stay, read-only for the agents, where section 2 said they go. The container also gets `apparmor=unconfined`, as Docker's profile denies every mount. Where the sandbox runs offline only, an online run or an online skill is refused with the reason and opens no card. With only the network setting off, an online skill still opens its card with the "Online runs are off" line, as on the desktop.
- **2026-12-31, as built, after the review (decided in auto mode, review).** On a server Writer names the interpreter to `uv`, and a script without packages runs on it directly, so a `python3` that an agent installed is never the one that runs. Packages are not installed where the kernel has no Landlock scope and the server has a secret bus; on such a kernel a script can still signal the server. OpenCode's saved shell rules never answer for Writer: its plugin turns an allowed shell action into an ask (`ASKS_SHELL`), which Writer answers with the chat's mode at that moment. The cost is that a shell call in a session that no Writer chat owns is refused. Only a live second Writer stops a start; any other failure of the socket is a warning.
- **2026-12-31, section 4's "as on the desktop" is not exact (decided in auto mode, review).** When Claude's own auto mode is unsure and asks, the desktop shows a card; a server answers yes. In auto on a server only these ask: a created or changed skill, a Python run with secrets, and the other cards that the desktop opens itself. The safer option is to open Claude's question as a card in the room. Risk accepted: an action Claude itself was unsure about goes on with no person looking, held by the shell gate and, where the machine allows one, the agents' confinement.
- **2027-01-01, section 1's "the checks stay", exactly.** The tool call the host saw running (D6) is asked for where a backend's plugin makes the call, which carries a session (`ST/ipc/registry.rs`). A chat-bound call from the chat's own shell has no such tool call: there the chat's key and its process tree decide, as on the desktop (`ST/ipc/peer.rs`).
