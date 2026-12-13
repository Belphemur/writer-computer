---
status: accepted
date: 2026-11-30
decision-makers: Writer maintainers, the user
---

# Run the agent's Python in a sandbox through Writer's MCP server

## Context and Problem Statement

The maintainer (2026-11-30): "python is the way to go these days, we should provide, through uv or python if uv is not installed, a nice tool for doing any sandboxed code, this should actually be given to any agent". A follow-up rule: agents should use such a tool for HTTP and data work instead of shell `curl`.

Today an agent that wants to compute something runs `python3` through its shell tool: unsandboxed (it can read `~/.ssh`, the whole vault, reach the network) and asks a permission prompt each time. Writer already hands one MCP server to every backend ([ADR 2026-11-19](2026-11-19-hand-writers-mcp-server-to-every-agent-backend-through-its-adapter.md)), whose tools are the CLI command registry. How do we give every agent a Python tool that is safe enough to run without asking, with dependencies, on macOS and Linux?

## Decision Drivers

- Written once for Claude, OpenCode and later backends; no per-backend code.
- Privacy and care for the vault ([soul](../soul.md)): narrowest access that works; nothing writes a note; no secret in the script's environment.
- Fail closed ([writer-decisions](../../.agents/skills/writer-decisions/SKILL.md)): no sandbox, no run. Never install anything unasked.
- Use what the user has (uv, python3, Homebrew), a path override in settings.
- DRY: reuse the command registry, the bounded process runner, vault confinement.
- No new dependency without the maintainer's go.

## Considered Options

Tool surface:

- T1. A new MCP server or hand-written tool in `mcp.rs`. Rejected: a second tool list.
- T2. A registry command in a built-in feature, served by `writer mcp` (chosen). One declaration; kill switch, skill and CLI come with it.

Sandbox:

- S1. macOS `sandbox-exec` (SBPL) + Linux `bwrap` (chosen).
- S2. Linux Landlock as a fallback when `bwrap` is missing or cannot start (chosen, after the maintainer approved the `landlock` crate 0.4.8 on 2026-11-30). Unprivileged `bwrap` can fail where user namespaces are restricted (Ubuntu 24.04 AppArmor); Landlock would cover that and not need a helper binary, but gives no pid, mount or network namespace (network needs Landlock ABI 4, kernel 6.7+).
- S3. A container or VM (Docker, Apple `container`). Rejected: a daemon the user may not have, seconds of startup.
- S4. `python -I` plus an `audithook`. Rejected: not a boundary; native code walks around it.
- S5. WebAssembly Python (Pyodide). Rejected: no native wheels, a heavy runtime to ship.

When there is no sandbox: refuse (chosen), or run with a setting. Refuse: a setting that turns the sandbox off would make the tool's "no prompt" promise false.

Network: off always; on by a setting; or a per-run request gated by the permission layer (chosen, after the maintainer's follow-up).

Vault access: the whole vault read-only; or only listed files (chosen).

## Decision Outcome

**1. One feature, two tools, one engine.** The built-in feature `python` (`features/python/`, kill switch `features.python.enabled`, default on) contributes two CLI commands, which `writer mcp` serves as tools `run_python` and `run_python_online`, plus the managed skill `writer-python`. The engine is the Tauri-free `src-tauri/src/pysandbox/`.
Input (all strings, since the MCP schema is derived from the registry): `code`, `dependencies` (one requirement per line; a PEP 723 `# /// script` block works too), `files` (vault-relative files or folders, one per line), `timeout` (seconds, default 30, max 300). Output: `exit N (1.2 s)`, then stdout and stderr, each capped to its first and last 32 KiB with a note of the bytes cut. A non-zero exit or a timeout is an error result carrying the whole report.
The class in `shared/agent-tools/writer-mcp.json` is kind `execute` ("Ran Python"). Produced files are not returned in v1 (no `outputs` list); the agent prints what it needs. A follow-up can add `outputs` copied into the vault only on an explicit write tool.

**2. Runtime.** `agent.python.binary` if set (named `uv` or `python*`), else `uv` on the login-shell PATH (`plugin_env::which`), else `python3`. With uv, a virtual environment per requirement set is built once and kept in `<app data>/python/envs/<hash>` (at most 8 of them and 2 GiB, least recently used first, trimmed after each build; a hit touches `.ready`; one whose interpreter went away is renamed aside, deleted and rebuilt; `UV_LINK_MODE=clone`, which uv falls back from to a copy) and uv's cache is `<app data>/python/uv-cache` (never the user's project or cache): `uv venv --python-preference system`, then `uv pip install --no-build --link-mode copy -r requirements.txt`, `UV_NO_CONFIG=1`, `UV_PYTHON_DOWNLOADS=never`. An interpreter whose folder would contain the home folder, the vault or Writer's data (a `python3` dropped into a home folder) is refused, since the run reads its whole prefix. `--no-build` means wheels only: no package code (a `setup.py`, a build backend) runs while installing. This deviates from the literal `uv run --no-project --script`, because that resolves, installs and runs in one process; the two-phase split below needs the install separate from the run. Without uv: `python3`, standard library only; dependencies requested then give a clear error. With neither: an error that says how to install uv (`brew install uv`, or the installer) or Python 3. Nothing is installed by Writer. `requires-python` and `[tool.*]` in an inline block are ignored in v1. Requirements are plain `name[extras]` with version specifiers (no options, URLs, paths or markers), so the list is safe to hand to uv.

**3. Sandbox, per OS.**

- macOS: `/usr/bin/sandbox-exec` (absolute path, not PATH) with a generated profile: `(deny default)`, `bsd.sb` for what any process needs, file reads only from system folders, the interpreter's prefix and the environment, writes only to the run's folder, the network only when allowed, and then only the internet: `network-outbound (remote ip)`, localhost denied, no unix socket (the user's SSH and password-manager agents and Writer's own socket are unix sockets), the resolver's socket allowed. Metadata (`stat`) is limited to the allowed paths and the folders above them. Reads cover the system, the command line tools and the Homebrew `Cellar`, `opt`, `lib`, `Frameworks`, `share` and `bin` (not `var` or `etc`). Paths are `-D` parameters, never spliced into the profile.
- Linux: `bwrap --unshare-all --die-with-parent --new-session --cap-drop ALL`, the system and the interpreter read-only, the run's folder writable, `--share-net` only when allowed, `/tmp` a tmpfs.
- Linux fallback: when `bwrap` is missing or cannot start, Landlock, applied by the child to itself before `exec` (`pre_exec`, the ruleset built in the parent). Reads: the system, the interpreter, the environment (and the whole disk read-only in the install phase); read-write: the run's folder and `/dev/null`; nothing else. The ruleset handles every file system right of ABI 3 and must come back `FullyEnforced` (Linux 6.2 or newer; partial or no enforcement stops the spawn). The network is not Landlock's: it restricts TCP only (ABI 4) and not UDP, abstract unix sockets or localhost, so an offline run installs a seccomp filter instead, written with `libc` alone (no crate): `socket()` fails with EPERM for every domain (no TCP, UDP or unix socket, whatever the kernel's ABI), as do `io_uring_setup`, `io_uring_enter` and `io_uring_register` (a ring can open sockets), every x32-ABI call on x86_64 (numbers from `0x40000000`, where `socket` is not 41), and a call made with another architecture's numbers. The filter is built for x86_64 and aarch64; on another architecture an offline run is refused. This was the smaller correct change next to refusing every offline run under Landlock-only. Gaps against `bwrap`: no pid, mount or ipc namespace, so a script can signal the user's other processes (Landlock scopes signals only from ABI 6, Linux 6.12).
- A script with the network is not available on Linux, under `bwrap` or Landlock. `--share-net` gives the script localhost and the host's abstract unix sockets, and Landlock cannot tell them from the internet; a user-space network stack (`pasta`, `slirp4netns`) would, and is a later phase. The install phase (`uv`, never a script) keeps its network on Linux. `run_python_online` is hidden and refuses on Linux until then.
- None of the three works: the tool refuses with each reason. There is no setting to run unsandboxed.

Two phases. Phase 1 (only with uv, only when the requirement set is not already built) runs `uv` alone with network, read-only view of the disk (uv has to find the interpreter wherever the person put it) and writes only to the cache, the environment being built and the run's folder. Phase 2 runs the script with `python -I -B -u` under the minimal read set, no network, writes only to its folder. So the network never coexists with a script's code, unless the person asks for it (below), and an install runs no package code.

Limits: wall-clock timeout (phase 2: the request's; phase 1: 180 s) kills the whole process group (`process_run`, one runner for the app); output caps as above; `RLIMIT_FSIZE` 256 MiB and no core dumps; `RLIMIT_AS` 4 GiB on Linux (macOS does not enforce it, stated here as a known gap); at most 32 requirements, 32 MiB and 500 staged files. The process group is killed when the script exits too, so a background process (`sleep 60 &`) does not outlive the run (`process_run`'s `kill_group_on_exit`, `waitid` with `WNOWAIT` before the reap). A process that starts its own session (`setsid`) escapes the group on macOS: a known gap (bwrap's pid namespace has none). A run killed with its parent on macOS could outlive it until its own timeout; run folders and leftover environment builds are swept after an hour and the install timeout.

Environment: `agent::env::child_env` (secrets stripped), then narrowed to the locale and time zone; `HOME`, `TMPDIR` and every cache point at the run's folder; `PATH` is the interpreter's folder and `/usr/bin:/bin`. Phase 1 adds only proxy and certificate variables, never an index URL (it can hold a password). Note to route through `host_env` once issue #4 lands.

**4. The vault.** Only the listed files or folders, as read-only copies under `vault/` in the script's working directory, confined by `vault_ops::confine` (no `..`, no link leaving the vault, no `.obsidian` or `.git`), the vault's own visibility rules (`code_files::rel_is_visible`: hidden folders, the ignored list, `node_modules`) and secret names refused, links followed only when they stay in the vault (`fs_entry::resolve_entry`). Copies, not mounts: the script never sees the vault's path or a sibling file, a link swapped after the check cannot reach out, and macOS cannot remap a path the way `bwrap` can. The whole vault read-only was rejected: a prompt-injected note could make the agent hand a script every note, and the agent already has read tools for a few. Writes land only in the run's folder, deleted afterwards.

**5. Permissions.** The permission layers decide by tool name, never by argument, so what needs a consent is a tool of its own.

- `run_python` (no network) is registered as a read: it is in the backends' read rules (`ToolsAdapter::read_rules`: Claude's `--allowedTools`, OpenCode's allow rules), so it runs without a prompt in every mode, including plan, which forbids edits and shell but not computing. It can read only what the agent could read with its own tools, and change nothing.
- `run_python_online` is registered as a write (and marked open-world in its MCP annotations): every backend asks on each call, in every mode but the CLI's "don't ask". macOS only for now. A script that can read listed files and reach the network can send them out, so the user's yes per call is the control. It is also hidden and refused until `agent.python.network` ("Python online runs", default off) is on: the user who wants it turns it on once, and each call still asks. Both tool descriptions and the skill say to prefer them to shell `curl` for HTTP and data work.
- The setting `agent.python.binary` ("Python tool", blank is automatic) lives with the agent settings, namespace `agent.python`.

**6. Logging.** `log::info!` per run: sandbox name, toolchain (`uv` or `python`), counts of requirements and files, exit, timeout flag, milliseconds. Never the code, its output, a path or a package name (`SPECs/local-logging-spec.md`).

### Consequences

- Good: every backend gets the tool with no wiring; computing needs no prompt; the vault and secrets are out of reach; the same engine runs from `writer run_python`.
- Good: no new dependency.
- Bad: two phases and a kept environment cache (`<app data>/python/envs`, safe to delete) are more moving parts than `uv run --script`.
- Bad: `sandbox-exec` is deprecated by Apple though it ships and works; if it goes, macOS gets no tool until a replacement (fail closed).
- Bad: no memory cap on macOS; a script can use memory until the timeout.
- Bad (known gap, accepted): on macOS an online script reaches the Mac's own LAN address and the LAN (`remote ip` is every address but loopback), so a service bound to all interfaces or a router page is reachable; only localhost and local sockets are denied.
- Bad: the Landlock fallback needs Linux 6.2 or newer and has no pid, mount or ipc namespace; online runs do not exist on Linux yet.
- Bad (known gap, accepted): in plan mode `run_python` runs without a prompt, and a script's package names are a one-way channel to PyPI during the install phase (`dependencies` can spell data out); the vault stays unreachable, but a prompt-injected agent could leak a few bytes through names. Plan mode keeps it a read: computing is not an edit.
- Bad: wheels only: a package with no wheel for the platform cannot be installed.

### Dependency

`landlock` 0.4.8 (MIT or Apache-2.0), Linux only (`[target.'cfg(target_os = "linux")'.dependencies]`, exact pin), named only in `src-tauri/src/pysandbox/landlock_sandbox.rs`. Approved by the maintainer 2026-11-30. It adds `landlock` to `Cargo.lock`; its dependencies (`enumflags2`, `libc`, `thiserror` 2) were already locked.

## More Information

Spec: [agent-python-sandbox-spec.md](../../SPECs/agent-python-sandbox-spec.md). Verified on macOS with `sandbox-exec`, uv 0.12 and Python 3.14 (writes outside the folder, reads outside it and the network are denied; see the spec's test list). The `bwrap` argument list and the Landlock rules are unit-tested; the Linux-only enforcement test skips where Landlock is missing. Run both once in a real Linux session.

## Review notes (2026-11-30, decided in auto mode, review)

- Linux online runs are refused (see decision 3): `--share-net` exposes localhost and abstract sockets, and the online tool is hidden there until a user-space network stack (`pasta` or `slirp4netns`) is considered in a later phase.
- Landlock without UDP (reviewed: seccomp also denies io_uring and x32): fail closed with a seccomp `socket()` filter through `libc` (no new crate) for offline runs, and no online runs under Landlock. Refusing every offline run under Landlock-only was the alternative; the filter is about forty lines and removes the gap.
- Environment cache: bounded by count (8) and size (2 GiB), least recently used first, trimmed after each build; stale and interrupted builds are swept.
- macOS online no longer opens `network*`: it reached every unix socket the user owns (password-manager and SSH agents, Writer's `ipc.sock`) and listened on localhost; now only `network-outbound (remote ip)` with localhost denied.

## Addendum (2026-12-03, decided with the maintainer): one `run_python` tool

The maintainer, 2026-12-03: "we should avoid having two different command, just one and check the setting if online mode is enabled to simplify agent UX and clear refusal if online is disabled."

- **One tool, `run_python`**, on every route: MCP, OpenCode's plugin tool, and `writer run_python` in the shell. `run_python_online` is removed, with no alias. The bundled skills, the guidance (`features/python/rust/guidance.rs`), the tool tables, the permission answers and OpenCode's plugin list change with it, and `BUNDLE_VERSION` is bumped.
- **A run asks for the network per call:** `online=true`. `secrets=...` implies it.
- **The setting decides** (`agent.python.network`, and Linux, where online runs stay refused). The tool is always listed, and its description says whether the network is available. A call that asks for the network while it is off is refused with one clear line, and nothing runs: "Network is off for Python: turn it on in Settings > Agent > Python, or run without online=true."
- **Approval follows the call, not the tool name:**
  - an offline run is a read and asks nothing;
  - an online run asks every call, as `run_python_online` did. Writer's permission answer reads the input;
  - a run with secrets opens Writer's own card.
  - The rule lives in one place, shared by Rust and the web tool table. The tool table has no per-name special case.
- **One route per session** (ADR 2026-12-02 "Deliver Writer's tools as each backend's own plugin"). Because the tool can carry secrets, it is chat-bound: on OpenCode, `run_python` is the plugin's tool and leaves the MCP list. On Claude it stays on MCP, with the shell fallback.
- **Decided by the lead, 2026-12-03, review: the app approves, no backend mode is consulted.** `run_python` stays in Claude's allowed tools and OpenCode answers it itself, so no mode (`dontAsk`, plan, auto, default) denies or prompts for it. A call that sets `online` or `secrets` is run by the app, which asks on Writer's own card: an online run with no secret offers Allow once, Always allow (for the project, the agent's own route only) and Deny; a run with secrets keeps the secret card with no Always allow. An offline call goes through. `CommandSpec::asks_when` stays the one source of which arguments ask; `approves_in_app` says the app, not the backend, asks (for a command without it, the backend asks, as for `create overwrite`).
- A read-only role may ask for an online or secret run (decided by the lead, 2026-12-03, review): it holds `run_python` among its reads, and the app's card gates the call; a test pins it (`roles.rs`).
- Decided during the work: (1) the permission rule is a registry field (`asks_when`), not a field of the shared tool-table JSON, because the web decides no permission; (2) on Linux the refusal reads "Network is not available for Python on Linux yet: run without online=true."; (3) `online` is a boolean flag (`writer run_python online code=...` in a shell; `online=true` and `online=false` work too, one grammar rule for every flag).

## Addendum (2026-12-03, decided with the maintainer): always uv, and `requests` always available

The maintainer, 2026-12-03: "Also requests should be supported and we should under the hood always use uv".

- **Every run goes through uv**, `run_python`, `skill_run` and the shell rewrites alike. Writer uses uv's own managed Python, so the system or Homebrew Python never matters. `agent.python.binary` is removed.
- **What a run's environment holds:** a small default set, which starts with `requests`, plus the call's `dependencies`, plus the script's PEP 723 header (`skill_run`, Skills ADR addendum of the same day). The environment cache (count- and size-bounded, LRU) is keyed by the resolved set. The default set lives in one list in `pysandbox`. Adding to it is a change to this ADR.
- **The network is used to install packages only, outside the sandbox,** as today. An offline run stays offline.
- **If uv is missing**, the run is refused with one line: "Writer runs Python with uv, which isn't installed: brew install uv (or see docs.astral.sh/uv)." Bundling uv inside the app would be a new dependency. It is the maintainer's decision, listed in TODOS.
- The spec (`SPECs/agent-python-sandbox-spec.md`) and the bundled `writer-python` skill say this. The skill drops its advice to avoid third-party packages.

## Addendum (2026-12-12): online runs on Linux under bubblewrap

A skill that declares `network=online` (and any `run_python online=true` call) was refused on Linux with "Network is not available for Python on Linux yet", so such skills could not run there at all. Superseding that part of decision 2 above and the 2026-12-03 addendum's Linux refusal:

- **Bubblewrap: online script runs are allowed.** The run keeps `--share-net` (the host network namespace) and gets the seccomp filter that refuses `socket(AF_UNIX)` (`io_uring` too) even when it has no folder granted - previously that filter came only with grants. Filesystem and abstract unix sockets (the SSH agent's, Docker's, Writer's own) stay closed; a folder with sockets allowed lifts the filter for the whole run, as before, mix rule included. The real-sandbox test pins both halves (internet reachable when the machine is online, unix sockets refused).
- **Known limit, accepted:** localhost TCP stays reachable under bubblewrap on Linux, unlike macOS where the profile denies it. `--share-net` cannot separate loopback from the internet, and seccomp cannot inspect a `connect()` address. The controls are the ones every online run already has: the setting is off by default, and every online call asks on Writer's card (a run with secrets never has Always allow). A user-space network stack (`pasta`/`slirp4netns`) remains the way to close this properly; neither is assumed present, so none is required.
- **Landlock alone: still refused**, now naming the way out: "online runs need bubblewrap on Linux (install it): Landlock cannot keep a script from localhost and the host's local sockets while the network is on; run without online=true". Landlock has no network-namespace or socket filter of its own to lift, so it cannot offer the bubblewrap bargain above.
- The one gate is the setting again (`agent.python.network`): the tool description, the agent guidance, the shell gate and a skill card's blocked note all read it on every OS. The install phase is unchanged.
