---
status: accepted
date: 2026-12-31
decision-makers: Writer maintainers
---

# Confine a server's agents so they cannot reach the secret store or the protected folders

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §5.4. Lane 1 of [phase 15](../../.agents/skills/writer-server-mode-campaign/references/phase-15-server-parity.md).

**Supersedes in part** [one user](2026-12-31-run-the-server-image-under-s6-overlay-with-one-user.md), section 5 ("Nothing but the gate") and its non-goal "No sandbox around the agents", and [secrets in `pass`](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md), section 5 ("the gate's refusals are the only guard"). Both hold only where no confinement is possible.

**What the maintainer decided (2026-12-31):**

- "I approved new crate now for keeping the socket out of the agent."
- "We can install bubblewrap also on the image if it's cleaner and easier to use. Landlock was a fallback no?"

How it is built was designed here and is marked **(decided in auto mode, review)**. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`.

## Context and Problem Statement

With one user on the server image, file modes no longer keep an agent from the server's data, and the Secret Service answers every process of that user. An agent could read the secrets, and write its own "Always allow". The shell gate reads the text of a command: a script written to a file and run passes it.

What keeps an agent child, and everything it starts, from the secret store and the server's folders?

### What was probed (2026-12-31)

A native arm64 container, kernel 6.18, Landlock ABI 7, an ordinary user with `no_new_privs`. "Options" are `--security-opt seccomp=packaging/docker/seccomp.json` and `--security-opt systempaths=unconfined`.

| From inside the confinement                                       | Landlock (Docker's defaults)                                                            | bubblewrap (with the options)                                        |
| ----------------------------------------------------------------- | --------------------------------------------------------------------------------------- | -------------------------------------------------------------------- |
| Does it start?                                                    | Yes, 0.45 ms for 30 rules                                                               | Yes. Without the options: `No permissions to create a new namespace` |
| `secret-tool`, `gdbus` on an abstract bus                         | `Could not connect: Operation not permitted`. **Without the scope (ABI < 6): connects** | **Connects**: the network namespace is shared                        |
| `secret-tool`, `gdbus` on a bus that is a socket file             | **Connects**: Landlock does not cover socket files                                      | `Could not connect: No such file or directory`                       |
| A hand-made client, abstract socket                               | `PermissionError: [Errno 1]`                                                            | Connects                                                             |
| A hand-made client, socket file in a covered folder               | Connects                                                                                | `FileNotFoundError`                                                  |
| `cat` of a protected file, by path, link, `..`, `/proc/self/root` | `Permission denied`                                                                     | `No such file or directory`                                          |
| Write, rename, hard link into a protected folder                  | Denied; `Invalid cross-device link`                                                     | `Read-only file system`; `Device or resource busy`                   |
| `/proc/<server>/environ`, `fd`, `root`                            | `Permission denied`                                                                     | Not there: its own process list                                      |
| Can a child take it off?                                          | No: a grandchild in a session of its own has it, a second ruleset lifts nothing         | No: `umount` refused, also in a namespace inside                     |
| `node`, `git`, `ssh`, `uv`, a network install                     | Work                                                                                    | `node`, `git`, `uv` work                                             |

- The name of an abstract socket shows in `/proc/net/unix`; the connection is refused all the same.
- `gpg-agent`'s socket is a file, so under Landlock an agent can talk to it. It can list and ask, but not decrypt a file it cannot read, and `EXPORT_KEY` answers an error.
- A `run_python` is started by `writer serve`, outside the agent's confinement, and gets its own bubblewrap or Landlock: no sandbox is nested. A nested bubblewrap works too.
- Landlock rules for files **around** bubblewrap make it fail (`Failed to make / slave`), so the two are not stacked.
- Under emulation (amd64 on this machine) Landlock is not there: `Function not implemented`. Kernels 6.2 to 6.11 were not available.
- Not probed: a Docker host with AppArmor. Its default profile has `deny mount` (read in [moby/profiles](https://github.com/moby/profiles)), so Debian and Ubuntu also need `--security-opt apparmor=unconfined` for bubblewrap.

## Decision Drivers

- The agent gets the secrets only through Writer.
- A server starts on every machine, and says what it could not do.
- One detector for "which sandbox does this host have", one list of what is protected (DRY > SOLID > KISS).
- The agents keep the network, the vault, their home and their tools.

## Considered Options

1. **bubblewrap, else Landlock, else the gate alone with a visible line (chosen).**
2. Landlock only.
3. Seal the keychain document with a key only `writer serve` has.
4. Two users again.

## Decision Outcome

Chosen option: 1, the order the Python sandbox already has. No new crate: `landlock` 0.4.8 was a dependency and has the scopes.

1. **One detector.** `pysandbox::host` answers for scripts and for agents (`ST/agent_confinement.rs`, `Confinement::detect`).
2. **The bus follows the confinement (decided in auto mode, review).** No address is safe under both: a socket file in a protected folder (`/run/writer/bus`) under bubblewrap, a random abstract name under Landlock. The image asks Writer (`writer serve bus-address`).
3. **One list**, `SpawnIdentity::rule.protected`: the data dir and every `--protect`. Landlock only allows, so its rule is what is left of the machine without the list. The same list is the shell gate's and the backends' deny rules', which give the agent a reason it can read.
4. **One seam.** `SpawnIdentity::command` and `apply`; a source scan (`ST/host_env.rs`) fails for an agent program that is started another way. The skills bundle, the launcher and the rules of a launch stay in `/data/agents/{skills,shared}`, read-only inside the confinement (the one-user decision had `shared` go).
5. **Always said.** `host.info` answers `confined (bubblewrap)`, `confined (Landlock)`, `confined (Landlock, secret store reachable: kernel older than 6.12)` or `not confined`; the server's row shows it, and the log says once why there is none.
6. **A bare host** has it with `--agents-dir <dir>` only. Without it the agents are the user's own programs with the user's own home, as on a desktop.

### Non-goals

- No confinement on the desktop, and none on macOS.
- No limit on the agent's network, on the vault or on its own login, which its shells can read.
- No sealed keychain document. It stays the answer for kernels where the bus is reachable, if the maintainer wants one.

### Consequences

- Good, because the kernel stands between the agent and the secrets again, with one user.
- Good, because an agent that builds a path or a socket at run time is refused like any other.
- Bad, because a kernel older than 6.12 with Docker's defaults leaves the bus to the shell gate, and one older than 6.2 leaves everything to it. (The Python sandbox needs Landlock ABI 3, and one detector decides for both.)
- Bad, because the options for bubblewrap loosen Docker's own wall: seven more system calls, all of `/proc`, and no AppArmor profile where there is one.
- Neutral, because OpenCode compares the paths of its own rules as text: a link inside the vault that leads to a protected folder is stopped by the confinement, not by its rule.

## Implementation Plan

- **Affected paths**: `ST/agent_confinement.rs`, `ST/spawn_identity.rs`, `ST/pysandbox/{landlock_sandbox,policy,mod}.rs`, `ST/features/scope.rs`, `ST/plugin_proc.rs`, `ST/host_env.rs`, `ST/agent/{shell_gate,gate_source,claude_adapter,claude_stream,tool_table,env}.rs`, `F/opencode/rust/{config,modes,transport,servers}.rs`, `ST/serve/cli.rs`, `ST/control/commands.rs`, `F/server/web/`, `packaging/docker/`.
- **Dependencies**: none new.
- **Patterns to follow**: a rule as data first (`Rule`), then what applies it; `test_script` for a child a test starts.
- **Patterns to avoid**: a second detector; a protected path named in two places; `--die-with-parent` (it follows the thread that started the child).

### Verification

- [x] The rule as data: the protected folders are not in what is allowed, everything beside them is (`agent_confinement.rs`).
- [ ] On Linux, a real child in the confinement of that machine reads neither a protected file nor the bus, directly, through a link and from a session of its own (the same file; it prints why when the machine has none).
- [x] An agent program started without the seam fails the source scan.
- [ ] In a container of the shipped image, an agent probe finds the folders and the bus closed exactly as far as `host.info` says (`packaging/docker/verify-container.sh`), with Docker's defaults and with the options. (Docker's defaults: seen on arm64, 2026-12-31; the options: not yet.)
- [ ] On a Docker host with AppArmor: which of the three lines of `compose.yaml` are needed.
- [ ] On a kernel from 6.2 to 6.11: the label says that the secret store is reachable.

## Pros and Cons of the Options

### 1. bubblewrap, else Landlock (chosen)

- Good, because it uses what the image and the Python sandbox have.
- Bad, because there are two mechanisms, each with its own address for the bus.

### 2. Landlock only

- Good, because there is one mechanism and Docker's defaults are enough.
- Bad, because before 6.12 it cannot keep an agent from the bus, and a user who gives the options would gain nothing.

### 3. A sealed document

- Good, because it works on every kernel.
- Bad, because it protects the document and nothing else (Git history, settings, paired devices), and needs a cipher crate.

### 4. Two users

- Ruled out by the maintainer: [one user](2026-12-31-run-the-server-image-under-s6-overlay-with-one-user.md).

## More Information

- Revisit when Landlock covers socket files (then one address serves both), or when Docker's default profile lets an ordinary user make a namespace.

**Note, 2026-12-31 (lane 1 review, consequences).** Landlock does not cover socket files, so under it an agent can still reach gpg-agent's socket. It can make gpg-agent forget the key, and the secrets are then unavailable until the container restarts. It can also ask gpg-agent to use the key, but the encrypted files stay closed to it, so nothing is disclosed. bubblewrap hides the socket. Where nothing confines the agent, the shell gate is not a complete guard: a script that builds a path at run time passes it.

**Note, 2027-01-01 (ruled by the maintainer): the key agent under Landlock.** "Keep Landlock as a fallback with a warning, as today, and accept the gpg-agent reach there. It's okay this way." bubblewrap is the default: Writer's own `docker run`, its updates and `compose.yaml` give its options. Landlock stays for a container with Docker's own options, and its label now names what stays open: `confined (Landlock, the secret store's key agent is reachable)`.

**Note, 2027-01-01 (ruled by the maintainer): the supported kernel.** "Kernel support start from latest LTS for linux 6.18." What happens on an older one was not said; decided in auto mode (review): the server runs, `host.info`'s `warning` says "Linux 6.12 is older than the supported 6.18.", and nothing is refused (`platform::KERNEL_FLOOR`). The code that degrades on older kernels stays. The verification on a kernel from 6.2 to 6.11 is dropped: those are not supported, and no sealed document is planned for them.
