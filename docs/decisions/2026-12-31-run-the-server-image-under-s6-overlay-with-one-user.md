---
status: accepted
date: 2026-12-31
decision-makers: Writer maintainers
---

# Run the server image under s6-overlay with one user

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §5.1, §5.4, §5.5, §8, §9.2 Phase 15. Lane 1 of [phase 15](../../.agents/skills/writer-server-mode-campaign/references/phase-15-server-parity.md).

**Supersedes in part** [run Writer headless as a self-hosted server](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md): its two-user model (host uid 1001, agent uid 1000, "the uid split is the boundary"), its "No s6-overlay / process supervisor in the image" (Distribution option 5) and its entrypoint. The rest of that decision stands. It also ends what phase 12 built on the two users: `/data/agents/shared`, the helper processes that act as the agent, and the refusal of Python on the image. Works with [keep a server's secrets in `pass`](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md), which says what protects the secrets now.

**What the maintainer decided (2026-12-31):**

- "We should use s6-overlay on the image and be sure there is only then one user used to run scripts etc and never pid 1, s6 overlay will take care of all we need there."
- "Server using a different user doesn't matter the docker container needs to be sure the user that own the file that are mounted are its user, hence why s6 overlay helps with that."

How it is built was designed here and is marked **(decided in auto mode, review)**. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`.

## Context and Problem Statement

The image runs two users: the host (uid 1001) with Writer's private data, and the agents (uid 1000). The kernel then keeps the agent out of `/data/writer`. The price was paid in features: Python runs are refused on the image because results cannot be copied back safely between two users, OpenCode has no chat-bound tool, and every file Writer hands to an agent needs a third place both can read.

The image now also needs more than one process: a D-Bus bus, a GPG agent and the Secret Service bridge (the secrets decision). The reason the 2026-12-22 ADR gave against a supervisor, "`writer serve` is one process", no longer holds.

How does the image start several services, own the mounted folders and run everything of Writer's as one ordinary user?

### What was probed (2026-12-31)

Throwaway containers on Docker 29.9.2, linux/arm64, kernel 6.18, `ubuntu:26.04` (the image's own base). The shipped image is amd64: these results are of the kernel and the scripts, not of that build.

| Question                                  | Result                                                                                                                                                    |
| ----------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Who is PID 1?                             | `s6-svscan`, uid 0. The service started with `PUID=1500 PGID=1600` runs as `uid=1500 gid=1600`                                                            |
| A mounted folder that belonged to 4242    | After the first step: `/data` and the file in it belong to 1500:1600                                                                                      |
| Where is a `docker run -e` variable kept? | `/run/s6/container_environment/<NAME>`: folder root 0755, **files root 0644. The service's user can read them** until they are deleted                    |
| Is it in a service's environment?         | No, when the service starts without `with-contenv`                                                                                                        |
| `/proc/1/environ` as that user            | `Permission denied`                                                                                                                                       |
| `docker exec -u 1500:1600`                | **The process gets every `-e` variable again**, and another process of that user can read it in `/proc/<pid>/environ`. `docker exec -e NAME=` empties it  |
| `--cap-drop ALL` and `no-new-privileges`  | Works with `CHOWN SETUID SETGID DAC_OVERRIDE FOWNER KILL` added back (which of the six could go was not tried). The service's own capability set is empty |
| `--read-only`                             | Does not work with `usermod` in the first step: `groupmod: cannot lock /etc/group`                                                                        |
| `docker stop`                             | Exit code 0                                                                                                                                               |

## Decision Drivers

- One user for Writer, the agents and every script, and never PID 1 (the ruling).
- A server that exists today is updated in place and loses nothing.
- What the desktop reads from Docker (the reason line, the health check, "it stopped") keeps working.
- One layout for the image and a bare host (DRY > SOLID > KISS).

## Considered Options

1. **s6-overlay as PID 1, one user (chosen).**
2. Keep the entrypoint and the two users, and solve each feature across them.
3. One user, with a shell script or `tini` that starts the extra processes.
4. `USER` in the Dockerfile, no root step.

## Decision Outcome

Chosen option: 1, by the maintainer's ruling. It is also the only one with supervision for four services and a root step before them.

### 1. s6-overlay

- **Version 3.2.3.2** (2026-07-16), pinned by version and by the SHA-256 of its two archives, which Docker checks (`ADD --checksum=sha256:…`). The project publishes a `.sha256` beside each archive and **no signature**, so the pin in the Dockerfile is the verification. Renovate moves both.
- Licence: ISC, for s6-overlay (`COPYING` at the tag) and for s6 (`COPYING`). Both texts go in the image.
- `ENTRYPOINT ["/init"]`, no `CMD`, no `USER`. `S6_BEHAVIOUR_IF_STAGE2_FAILS=2`: a first step that fails stops the container. The probe showed it: exit code 1.

### 2. The services (s6-rc)

| Name           | Kind    | Runs as     | Does                                                                           |
| -------------- | ------- | ----------- | ------------------------------------------------------------------------------ |
| `init-writer`  | oneshot | root        | The user, the folders, the migration, the passphrase. The one root step        |
| `gpg-agent`    | longrun | the user \* | Holds the unlocked key. \*Its `run` script is root's: see the secrets decision |
| `session-bus`  | longrun | the user    | `dbus-daemon` on a socket in a 0700 folder                                     |
| `secret-store` | longrun | the user    | The Secret Service bridge over `pass`                                          |
| `writer`       | longrun | the user    | `writer serve`, after the other three                                          |

- No service uses `with-contenv`. `writer` is given the variables it needs by name (`TZ`, `WRITER_LOG`, …); one list in one file.
- **A server that cannot start must stop the container (decided in auto mode, review).** s6 would start `writer` again for ever and Docker would show a running container, but the desktop's setup reads a stop as the failure and the last `writer-server: ` line as its reason (spec §5.2). So the service's `finish` script passes the exit code on and stops the container. Docker's own `unless-stopped` restarts it, as today.
- The stop order is the reverse: `writer` closes first, with the store still there to save to. Its limit is `CLOSE_TOTAL`, below the container's `--stop-timeout`.

### 3. The one user

- `PUID` and `PGID` choose it. **When they are not given, the server takes the owner of the vault folder, unless that is root; else 1000:1000 (decided in auto mode, review).** On a Linux machine the vault then keeps its owner with nothing to set.
- **The account keeps the names `writer-host` and `writer-agent`.** Every desktop released so far runs `docker exec --user writer-host:writer-agent` (`F/server/rust/commands.rs`, `docker_exec_args`); another name would break an older desktop against a new image. Only the numbers change.
- `init-writer` gives `/data`, `/data/vault` and the secrets' mount to that user, touching only what belongs to somebody else. A mount that refuses is a warning, unless the user cannot write there: then the container stops with today's line.
- **This changes what the vault promises.** Today Writer never changes the owner of a file in the vault, only its group. The ruling makes the files the container user's. With the default above that is no change for a vault with one owner; a vault with files of several owners, or `PUID` set to somebody else, does change on the user's disk. The setup dialog's line about the group is corrected.

### 4. What goes, what stays

| Built for two users                                                                                                                                 | Now                                                                                                                                                 |
| --------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `packaging/docker/entrypoint.sh`, `setpriv`, `libcap2-bin`                                                                                          | Goes: `init-writer`                                                                                                                                 |
| `spawn_identity.rs`: uid and gid of a child, clearing capabilities, `run_as_agent`, `send_signal` by a helper, the start-up demand for `CAP_SETUID` | Goes. The user has no capability to clear                                                                                                           |
| `spawn_identity.rs`: the agents' `HOME`, XDG folders, `CLAUDE_CONFIG_DIR`, `TMPDIR`, `PATH`, `no_new_privs`                                         | Stays, as "the agents' folders". It is no longer about an identity                                                                                  |
| `/data/agents/shared`, `child_readable_dir`, `ChildFiles` and its modes                                                                             | Goes. The bare host's layout, the data folder, is then the only one                                                                                 |
| `agent/program_file.rs` asking as the agent                                                                                                         | Goes: the host reads the agents' `HOME` itself                                                                                                      |
| `pysandbox/on_host.rs`                                                                                                                              | Goes, with its callers (the [tools decision](2026-12-31-give-every-agent-on-a-server-all-of-writers-tools-over-the-desktops-own-route.md))          |
| `open_folder.rs`, `path_inventory_tests.rs`, the hardened `git` child, the private repository                                                       | **Stays.** A vault still arrives by Git and holds other people's files. Links and repository config are not trusted because of where they come from |

### 5. What protects each thing now

Under two users the kernel refused the agent `/data/writer`. That is over, for all of it. "The gate" below is the shell gate (`ST/agent/shell_gate.rs`): it reads the text of a command. It is a policy, not a boundary. A program the agent writes to a file and runs is not read by it, nor is a path built at run time.

| What                                                              | Before                                                  | Now                                                                                                                                                                                                                                                                                               |
| ----------------------------------------------------------------- | ------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The private Git repository (`<data>/git/<vault id>`)              | uid                                                     | Nothing but the gate. The agent can rewrite its history. A remote keeps what was synced: Writer never force-pushes                                                                                                                                                                                |
| The `writer` launcher                                             | uid (a folder it could only read)                       | The program is root's, in `/usr/local/bin`. The link and the `PATH` are the agent's to change, as on the desktop                                                                                                                                                                                  |
| The settings and their snapshot                                   | uid                                                     | Nothing but the gate. The agent can write `config.json`, `gateway.command-approvals` and the permission mode included. The snapshot has no purpose left and goes                                                                                                                                  |
| Paired devices (`control/devices.json`), pairing                  | uid                                                     | Nothing but the gate. The tokens in it are SHA-256 hashes, so reading gives no login. **Writing one adds a device.**                                                                                                                                                                              |
| The control channel's TLS key                                     | uid                                                     | No file any more: in the secret store, read by `writer serve` alone                                                                                                                                                                                                                               |
| The Matrix session and store                                      | uid; the store's passphrase is a constant in the source | The session and a random passphrase are in the secret store. The files stay readable and are encrypted                                                                                                                                                                                            |
| Secrets, "Always allow", shell rules, folder choices, skill trust | uid                                                     | In the secret store: see the [secrets decision](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md), section 5                                                                                                                                                                |
| The memory and environment of `writer serve`                      | uid                                                     | `prctl(PR_SET_DUMPABLE, 0)` as its first act. Probed: another process of the user gets `Permission denied` for `/proc/<pid>/environ`, `mem` and `fd`. A child is dumpable again after `exec`, so a child's environment is readable: nothing secret but the agent's own login goes there, as today |

**The file tools are a gap today, and lane 1 closes it.** The gate judges the shell. An agent's own `Read`, `Grep` or `Edit` never reaches it: Claude's hook on the edit tools (`EDIT_GATE_CALLBACK`, `decide_edit`) asks only about the vault's configuration folders, and OpenCode in auto mode answers every file request yes (`F/opencode/rust/modes.rs`). The uid was the only thing that stopped `Read /data/writer/secrets.json`. The same rule, "not in the data folder, not in the secrets' mount", is put on every tool that names a path, for both backends, in every mode, with links resolved.

**This is a conflict with "the user's own secrets, keys and tokens stay protected"** (the rule of 2026-12-30). One user was decided for the experience. The rows above were worked out afterwards and the maintainer has not seen them one by one: the Git history, the settings and the paired devices are for them to confirm before a release. What softens it: secrets leave the readable files, the refusals above, and Git's remote.

### 6. A server that exists

The desktop's update stops the container, starts the new image over the same `/data` and goes back to the old image when the new one does not answer (`F/server/rust/update.rs`). So:

1. `init-writer` finds 1001:1000 and 1000:1000 files and gives them to the one user. It needs no version stamp: it changes what has the wrong owner, at every start.
2. What was in `/data/agents/shared` is written again elsewhere at the next start, and the folder is removed.
3. **Going back works for ownership:** the old entrypoint sets the owner of `/data/writer` and of each folder under `/data/agents` again at every start (read in `entrypoint.sh`, not run).
4. **Going back must work for secrets:** `secrets.json` is kept until the new server is known to work. See the secrets decision, section 6.
5. An older desktop updates to a new image with no mount for the secrets: they are then in the data volume, under `/data/pass`.

### Non-goals

- No arm64 image, no rootless Docker, no `--read-only`, no Kubernetes profile.
- No s6 on a bare host: `writer serve` there is started by whoever starts it.
- No sandbox around the agents. A user who needs a wall between the agent and the server's data puts the server on a machine of its own.

### Consequences

- Good, because Python, OpenCode's tools and skills need no path between two users any more.
- Good, because the image and a bare host have one layout, and about ten seams made for the second user go.
- Good, because the vault's files have one owner, chosen by the user.
- Bad, because the kernel no longer stands between the agent and Writer's state: section 5.
- Bad, because the image gets a second scripting layer and five service folders to keep.
- Neutral, because the container still starts as root. What is root's after the start is s6 and nothing of Writer's.

**Claims that become false and are corrected in lane 1:** spec §5.1 ("Two uids and the privilege mechanism"), §5.4 ("The uid split is the boundary"), §5.5 ("writer-host's 0700 folder"), §2.3 (Python refused), §8 (the uid and capability checks); `CHANGELOG.md`, the lines under Unreleased that say "in the server's own data folder, never in the vault, so the agent cannot change it" and "The image runs the agent as its own user that cannot read Writer's secrets"; the desktop's setup text about the vault's group; the website's server pages. The lead owns the changelog: those lines are reworded before they are released, or a new line says what changed if they were.

## Implementation Plan

- **Affected paths**
  - `packaging/docker/`: `Dockerfile`; `rootfs/etc/s6-overlay/s6-rc.d/{init-writer,gpg-agent,session-bus,secret-store,writer}`; `entrypoint.sh` removed; `verify-container.sh` and `verify-vault-group-write.sh` rewritten for one user; `.github/actions/build-server-image/action.yml`, `.github/workflows/ci.yml` (`server-image`), Renovate's config.
  - `ST/spawn_identity.rs` (shrinks and is renamed for what it is), `ST/features/scope.rs`, `ST/process_run.rs`, `ST/plugin_proc.rs`, `ST/agent/{program_file,cli_launcher,binary}.rs`, `ST/settings_snapshot.rs`, `ST/serve/{host,cli}.rs`, `ST/main.rs` (the dumpable flag, before anything else).
  - `ST/agent/shell_gate.rs`, `ST/agent/{claude_stream,stdio_transport}.rs`, `F/opencode/rust/{plugin_tools,modes}.rs`: the path rule for file tools. `apps/desktop/shared/shell-gate-vectors.json`.
  - `F/server/rust/commands.rs`: `docker_run_args`. `docker_exec_args` keeps its user.
- **Dependencies**: s6-overlay in the image. No crate, no npm package.
- **Patterns to follow**: `git/vouch.rs` already sets `PR_SET_DUMPABLE`; one helper for both. `test_script` for a test that starts a program.
- **Patterns to avoid**: `with-contenv` in a service; a passphrase in an argument; `chown -R` on a tree that is right already (a large vault at every start); a rule for a tool by its name outside the tool table.
- **Order**: (1) the image with s6 and one user, the Rust code still resolving an identity; (2) the Rust seams removed; (3) the file-tool rule. Step 3 must be in the same release as step 1.

### Verification

- [ ] In the container: PID 1 is `s6-svscan` as root; `writer serve`, an agent, a shell of the agent, a Python run and `git` have the uid and gid of `PUID`/`PGID`, no capability and `NoNewPrivs`.
- [ ] Without `PUID`, a vault folder of 1500:1600 gives a server of 1500:1600 and no file of it changes owner. An empty volume gives 1000:1000.
- [ ] A `/data` made by the last released image (from its tag, not made by hand) starts under the new one: the vault, chats, settings, paired desktop, Matrix session and Git history are there. The old image then starts over the same volume again.
- [ ] A desktop of the last release pairs with, checks and updates a server of the new image.
- [ ] `writer serve` that ends with an error stops the container, and the last `writer-server: ` line is the reason. `docker stop` during a turn saves the chat and exits with 0.
- [ ] `Read`, `Grep`, `Glob`, `Edit` and `Write` of a file under `/data/writer` and `/data/pass`, directly, by `..` and through a link in the vault, are refused on Claude and on OpenCode, in auto mode too; the same calls on a note are not. Table-driven from the tool table, so a new path tool without the rule fails.
- [ ] As another process of the user, `/proc/<writer serve>/environ`, `mem` and `fd` are refused.
- [ ] `grep` finds no `1001`, `writer-host` as a second identity, `child_readable_dir` or `run_as_agent` in the Rust code.

## Pros and Cons of the Options

### 1. s6-overlay, one user (chosen)

- Good, because root's work, the services and their order are declared, supervised and proven by others.
- Bad, because it gives up a boundary the kernel enforced.

### 2. Two users

- Good, because it is the strongest protection of Writer's own state.
- Bad, because each feature needs a design across the two. After one phase Python, OpenCode's tools and skills were still missing. The maintainer ruled it out.

### 3. One user and a script

- Good, because nothing new is downloaded.
- Bad, because a script that starts, orders, restarts and stops four services is a small s6 without its tests.

### 4. `USER`, no root step

- Good, because nothing runs as root at all.
- Bad, because the container cannot take over the owner of a mounted folder, which is what the ruling asks for.

## More Information

- **2026-12-31, as built (lane 1).**
  - **Section 5 is superseded where the kernel allows it.** The agents run in a [confinement](2026-12-31-confine-a-servers-agents-so-they-cannot-reach-the-secret-store-or-the-protected-folders.md) that keeps them from every folder of that table. "Nothing but the gate" is true only for a server that says "not confined".
  - **Section 4, `/data/agents/shared` stays**, and so do the skills folder and the settings copy: an agent that is kept from the data folder needs a place it can read. They are read-only in its confinement. Section 6, point 2 falls with it.
  - **`pysandbox/on_host.rs` stays** until lane 2 has proven Python in the image. It no longer asks about users.
  - **The base stays Ubuntu 26.04 LTS** (the maintainer: "alpine latest based or ubuntu latest lts based so 26.04 anyway (which ever is easier to work with for our needs)"). Writer's Linux binary is built on Ubuntu 26.04 against glibc 2.43 (`glibcFloor`, [releasing](../releasing.md)) and links WebKitGTK. Alpine's C library is musl, so that binary does not start there: it would need a second Linux build of Writer and everything it links. On Ubuntu each piece is a package (`pass`, `gnupg`, `dbus`, `bubblewrap`) or a pinned file (s6-overlay, the bridge, uv), and all of them were run. Nothing was run on Alpine. The base is pinned by digest and moved by Renovate.
  - The version of s6-overlay is pinned for amd64 and, for a build on a Mac only, arm64. Its checksums are moved by Renovate, which never merges them by itself; the licence lines are moved by hand, and a test fails until they are.
  - A start step that fails ends with one `writer-server: ` line, for each step (`F/server/rust/tests.rs`, run against the real script). A folder whose owner cannot be read is an error, not user 1000.
  - The `PATH` of `writer serve`, and so of the `git` and `ssh` it starts, is fixed in the image to root's folders, whatever `docker run -e PATH` says. Its home is `/data/writer`, not the account's, which is the agents'.
- The environment of a container also shows in `docker inspect` on the Docker machine, whatever happens inside.
- Not verified: the shipped binary in the container (amd64 or arm64), an update from a released image, the stop order under load, and a vault on NFS or SMB. The scripts were run on arm64 with a stand-in for `writer`: a server that ends stops the container with its reason.
- For the maintainer to look at: the rows of section 5 with nothing but the gate, the default of the user (the vault's owner), and that a server's files may change owner on the disk.
- Revisit when a server is shared by people who do not trust each other: one user is then the wrong shape.

**Note, 2026-12-31 (lane 1 review).** `verify-vault-group-write.sh` was not rewritten: `verify-vault-owner.sh` replaces it and the old script is removed. A changed `PGID` alone does not change files that already belong to the server's user.
