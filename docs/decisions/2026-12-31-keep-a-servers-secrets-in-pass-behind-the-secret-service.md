---
status: accepted
date: 2026-12-31
decision-makers: Writer maintainers
---

# Keep a server's secrets in `pass`, behind the Secret Service, on a mount of the user's own

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §5.1, §5.4, §9.2 Phase 15. Lane 1 of [phase 15](../../.agents/skills/writer-server-mode-campaign/references/phase-15-server-parity.md).

**Supersedes in part** [run Writer headless as a self-hosted server](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md): on the image, the plain file `secrets.json` as the secret store. A bare host keeps it. Needs [run the server image under s6-overlay with one user](2026-12-31-run-the-server-image-under-s6-overlay-with-one-user.md), which starts the services named here.

**What the maintainer decided (2026-12-31):**

- "We should have pass installed and configured on the docker image for management of secrets so the secret module of writer works out of the box and we don't need to do all this. Also we should let the user define own mount for the configuration folder / secrets of pass like we do for data. It's the user responsibility to put this in a safe manner. This should fix all the needs for 2 users and keep things gated by the secrets feature."
- "We need to have s6 take care of generating the passkey for pass OR part of our setup this is sent in docker as an environment var that is removed from the context of the writer serve."
- On the way in, after "pass provided the freedesktop secret socket no? we do support that natively already on linux": "use the rust one in the image", the Rust bridge between `pass` and the Secret Service.

How it is built was designed here and is marked **(decided in auto mode, review)**. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`.

## Context and Problem Statement

A container has no keychain, so a server keeps its secrets in one plain file (`ST/serve/secrets.rs`, `FileBackend`). Two users kept the agent from it. With one user that file is one `cat` away. On a Linux desktop Writer already uses the Secret Service, a D-Bus interface that KDE and GNOME answer, through the `keyring` crate.

How does a server get the same, with nobody there to type a password?

### What was probed (2026-12-31)

The same containers as the image decision (arm64). The test program was built with `keyring = "4"` (4.2.0, `secret-service` 5.2.0), the crate and version Writer uses.

| Question                                                    | Result                                                                                                                                                                               |
| ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Does the crate work with the bridge?                        | Yes: read of nothing gives `NoEntry`; write, read, overwrite and delete work; 65,510 bytes come back whole                                                                           |
| Which collection does the crate need?                       | The alias `default`. The bridge makes a collection `Default` with that alias at its first start                                                                                      |
| How long?                                                   | A read 205 to 365 ms (GPG), a write 7 to 14 ms. Writer reads **once per process**, so this is one read at the start, not one per secret                                              |
| What must the key be?                                       | Unlocked in `gpg-agent` with nobody asked. A key **with** a passphrase works when root presets it (`gpg-preset-passphrase`, `allow-preset-passphrase`, a long `max-cache-ttl`)       |
| Does it last?                                               | Yes, over a restart of the container and when the user's own process kills `gpg-agent`: s6 starts it again and root presets again (reads fail for a few seconds)                     |
| A wrong passphrase                                          | `gpg-preset-passphrase` accepts it without a word. A test decryption in the start script catches it, and the container stops                                                         |
| `gpg-agent` gone and started by `gpg` itself                | Reads fail with an error, **writes still work** (they need only the public key). `no-autostart` in `common.conf` stops the unprepared one from appearing                             |
| Bridge or bus down                                          | `Entry::new` fails with `NoDefaultStore`. Never an empty answer                                                                                                                      |
| **Can another process of the same user read it?**           | **Yes**: `secret-tool lookup`, `gdbus`, `busctl` and plain `pass show` all gave the value or the item                                                                                |
| **Can it write it?**                                        | **Yes**: `secret-tool store` with the same attributes replaced the document, and the `keyring` crate then read `{"doc":"FORGED"}`                                                    |
| Can D-Bus let in one process only?                          | No. A 0700 folder for the socket and D-Bus's policy rules tell users apart, not two processes of one user (D-Bus's documented rules; the 0700 socket was open to the second process) |
| `pass` with a passphrase given on a descriptor and no cache | `pass show` works for the process that has it (0.26 s) and fails for another (`No pinentry`). With `gpg-agent`'s **default** cache the other one succeeds too, right after           |

## Decision Drivers

- Writer's secret module works on a server as it does on a Linux desktop, with no second store to keep.
- The secrets are encrypted at rest, in a place the user chooses.
- Nobody is there to type.
- Fail closed: a store that cannot be read is never taken for an empty one.

## Considered Options

1. **The Secret Service over `pass`, through the bridge (chosen).** Writer's `keyring` backend is unchanged.
2. A `pass` backend of Writer's own, with the passphrase in the memory of `writer serve` only.
3. The plain file, as today.

## Decision Outcome

Chosen option: 1, by the maintainer's ruling.

**The two routes, plainly.** Option 1 needs no new backend and is what a Linux desktop has: there too any process of the user can ask the Secret Service. Its protection from the agent is the shell gate and nothing else. Option 2 is stronger: an agent's own `pass show` fails, because only `writer serve` has the passphrase. It costs one new backend. It is **rejected now and kept as the later hardening step**.

### 1. The bridge

- [`grimsteel/pass-secret-service`](https://github.com/grimsteel/pass-secret-service) **0.7.2** (2026-12-10), in Rust. Maintained: three releases in 2026, not archived, seven open issues and pull requests, almost all of it by one person (75 of the 84 commits GitHub counts). Its open issue 25 ("Enumeration Attack on Secret Service") is about what section 5 says.
- Licence GPL-3.0, as Writer's own. It runs as its own program. Its licence text and a link to the source of that version go in the image.
- The release's binary for x86_64 is pinned by version and SHA-256 (`098ea280438adc187a8c0b3d44b5229a7d3a9554dce3dbd530657f8a53c16163`). There is no signature and it is not on crates.io. The arm64 one was run in the probe; the x86_64 one was not.
- It stores each item as one `.gpg` file under `store/secret-service/`. **The names are not encrypted**: service, account and label are in a plain database beside it. For Writer that is one item per service, so what shows is that Writer has secrets.

### 2. The mount

`/data/pass`, declared as a volume like `/data/vault`: `gnupg/` (the key), `store/` (`pass`), and `passphrase` when Writer made one.

- The user mounts what they want there. Without a mount it is in the data volume, so an old server that is updated works with nothing to do.
- **Where it is safe is the user's to decide**, as ruled. Setup says one line: who has this folder and the passphrase has the secrets.

### 3. The passphrase, and how ruling 4 is met

`init-writer` runs as root before any service. It takes the first of:

1. `WRITER_PASS_PASSPHRASE_FILE`, a file the user mounts (a Docker secret). Probed with a root-only file on a read-only mount.
2. `WRITER_PASS_PASSPHRASE`, a variable of `docker run`.
3. `/data/pass/passphrase`. On the first start with an empty mount it makes one: 32 random bytes, root's, 0600. Probed: the user gets `Permission denied`.

Then:

- **There is always a passphrase.** A key without one would make a copy of the mount enough. With source 3 the two lie side by side, so a copy of the whole mount is still enough; a user who wants more uses source 1 from elsewhere. The documentation says this.
- On an empty mount s6 makes the key (`gpg --quick-gen-key`, the passphrase on standard input) and the store (`pass init`). On a mount that has them it uses them. A store with no key, or a key with no store, stops the server with one line: it never makes a second key over the first.
- The passphrase goes to a root-only file in `/run` and the root script of the `gpg-agent` service gives it to `gpg-agent`, which runs as the user, on standard input. That file stays, so the service can be started again. `/run` in a container is on disk unless it is a tmpfs: the desktop adds `--tmpfs /run:exec` (that one mount was not probed alone).
- **It never reaches `writer serve` or a child.** The variable's file is deleted from `/run/s6/container_environment` before any service starts (it is readable by all until then), and no service uses `with-contenv`. Not in an argument either.
- **`docker exec` brings the variable back**, so the desktop's calls pass `-e WRITER_PASS_PASSPHRASE=`, and the health check drops it before it becomes the user. For this reason the desktop's own setup uses source 3 or a file, never the variable. A `docker exec` typed by hand on a server with source 2 shows it to the agent for as long as it runs. The variable is also in `docker inspect`.

### 4. Everything secret moves in

| What                                                     | Today                                                                     | Now                                                                                                                                                                                                     |
| -------------------------------------------------------- | ------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Writer's secrets and the logins of the agents' providers | One JSON document in `<data>/secrets.json`                                | The same document, one item in the store, through `os_backend`                                                                                                                                          |
| Git's token                                              | In that document (`features.git.token`)                                   | With it                                                                                                                                                                                                 |
| The SSH deploy key                                       | Not built; planned as a file                                              | In the document. Handed to `ssh` through a private `ssh-agent`: see the note of 2026-12-31 in the [SSH decision](2026-12-30-sync-a-servers-vault-over-ssh-with-a-deploy-key-set-up-from-the-desktop.md) |
| The control channel's TLS key                            | `<data>/control/tls/key.pem`, plain                                       | In the document. `writer serve pair` loads it today without needing it (`pair_line` calls `load_or_create`); it gets a read of the certificate and the id only, because a `docker exec` has no bus      |
| The Matrix session                                       | `<data>/gateway/matrix/session.json`, plain                               | In the document                                                                                                                                                                                         |
| The Matrix store's passphrase                            | `STORE_PASSPHRASE`, a constant in `matrix_transport.rs`: no secret at all | Random, in the document, for every new login. A store that exists keeps the constant until the next login: whether `matrix-sdk` can change the passphrase of a store was not checked                    |

- **2027-01-01:** the "private `ssh-agent`" in the row "The SSH deploy key" is superseded by [hand a server's deploy key to Git in memory, with no ssh-agent](2027-01-01-hand-a-servers-deploy-key-to-git-in-memory-with-no-ssh-agent.md).
- **Limits.** One secret is at most 2,048 bytes and the document 64 KiB. An Ed25519 key fits. A mounted RSA-4096 key would not (about 3.3 KB), but a mounted key is never stored: it stays in the memory of `writer serve`.
- An agent's own provider login is still in the agent's environment. That does not change.

### 5. What the agent can do with it

**Read.** The bus answers every process of the user. The gate gets the words it lacks: today `KEYCHAIN_CLI_DENIED` has `secret-tool`; `busctl`, `dbus-send`, `gdbus`, `pass`, `gpg`, `gpg-connect-agent`, `gpgconf`, `ssh-add`, `ssh-agent` and the paths `/data/pass`, `/run/writer` and `/run/s6` are added, refused in every mode, auto included. The bus's address (`DBUS_SESSION_BUS_ADDRESS`) and the GPG and `pass` folders are taken out of every child's environment at the one spawn seam: `writer serve` has them, and a child inherits them otherwise. The Python sandbox shows none of it: `/data/pass` is not in what it reads, and a run cannot open a Unix socket (`needs_unix_socket_filter`; under Landlock no socket at all).

**Write.** The document also holds what the user allowed: "Always allow" for a secret, shell rules, folder choices, the trust of a skill (`ST/plugin_secrets.rs`: "in the document, not in a file the agent's shell could write, so the agent cannot allow itself"). With an open bus that sentence is false on a server. An agent that writes the document allows itself, and the two cards that auto mode keeps, a changed skill and a Python run with secrets, no longer appear. "For this chat" is safe: it is in the memory of `writer serve`. So is a document that was read already: `writer serve` reads it once, so a forged one counts from the next start, and the next save of Writer's own replaces it.

**The risk, and what of it was decided.** The gate's refusals are the only guard against both. They read text: a script the agent writes to a file and runs, or a name built at run time, passes. **Reading** follows from the maintainer's choice of the bridge: it is what a Linux desktop has. **Writing is open.** That the agent can allow itself was found by the probe after that choice, and the maintainer has not ruled on it. Lane 1 is built with the gate as the guard (decided in auto mode, review); the maintainer answers before a release carries it.

**What would close it, not in this phase (for the maintainer).** `init-writer` makes a second key that only root can read, and the root script of the `writer` service opens it on a descriptor before it becomes the user. Probed: the service reads it, the user cannot open the file, the descriptor or the memory. Writer then seals the document with it, one wrapper around the `SecretBackend`: a reader on the bus gets nothing and a forged document is refused. It needs a cipher crate as a direct dependency. An old document could still be put back. It gives most of option 2 with the bridge kept.

### 6. Which store, and the move

- **Chosen by a flag, never guessed (decided in auto mode, review).** `writer serve --secret-store file|keyring`, `file` by default; the image passes `keyring`. A `writer serve` a developer starts on a KDE desktop has a bus, and finding it by itself would put a server's secrets in that person's keychain.
- **With `keyring` and no store, the server does not start.** It asks once at the start, before it listens, and says `writer-server: the secret store does not answer`. No fall back to the file: a user who asked for encryption would have a plain file and not know. When the store goes away later, a write fails as it does on a desktop and what is in memory stays. Whether the crate finds a restarted bridge again in the same process was not probed.
- **The move, once.** With `keyring`, an empty store and a `secrets.json`: the document is written to the store and read back, and compared. Then the TLS key and the Matrix session follow. If both have content, the store wins and the file is left alone with a warning.
- **The file is removed only when the new server has answered** its first authenticated desktop, or at the next start when none has. The desktop's update goes back to the old image when the new one does not answer, and the old image knows only the file. Until then the plain file is still there; a line in the log says so.
- **Tests never reach a real keychain or bus.** `ServeHost` is given its backend, as today. The test that `KeyringBackend` is built in one file only stays, and a test build of `os_backend` refuses.

### Non-goals

- No `pass` on the desktop, no `pass` tool for the agent, no sync of the store with Git.
- No change of the passphrase by Writer. `gpg --passwd` and a new file do it.
- No protection from somebody who has root on the Docker machine.

### Consequences

- Good, because secrets are encrypted at rest and can be kept apart from the data.
- Good, because the server and the Linux desktop use one backend.
- Good, because `pass` is a known format: a user can read and back up the store without Writer.
- Bad, because the agent is held back by a policy only, for reading and for allowing itself.
- Bad, because the start depends on four programs, and one of them is mostly one person's work.
- Neutral, because the start takes about half a second more.

## Implementation Plan

- **Affected paths**
  - `packaging/docker/`: packages `pass`, `gnupg`, `gpg-agent`, `dbus-daemon`; the bridge; the four services; the health check.
  - `ST/serve/{cli,secrets,host}.rs`: the flag, the probe, the move. `ST/plugin_secrets.rs`: `os_backend` and its comment about the agent.
  - `ST/control/identity.rs`: the key through the store; a public half for `pair`. `F/gateway/rust/matrix/matrix_transport.rs`: the session and the passphrase.
  - `ST/agent/mcp_wiring.rs` (`KEYCHAIN_CLI_DENIED`), `ST/agent/shell_gate.rs`, `ST/agent/gate_source.rs` (a list of protected folders instead of one), `apps/desktop/shared/shell-gate-vectors.json`.
  - `F/server/rust/commands.rs`: the third mount, the tmpfs, the emptied variable; `F/server/rust/store.rs`: the mount in the run shape.
- **Dependencies**: Debian packages and one pinned binary in the image. No crate.
- **Patterns to follow**: the `gpg-agent` service of the probe: start with `no-autostart` set, make the key if there is none, preset every keygrip, decrypt a test text, tell s6 it is ready, then watch with `gpg-connect-agent --no-autostart 'getinfo pid'`. Watching with `/bye` alone does not notice that the agent is gone.
- **Patterns to avoid**: treating any error of the store as "nothing stored"; writing before a read succeeded (a write works with a locked key); the passphrase in a log, an argument or an exported variable; `with-contenv`.

### Verification

- [ ] First start with an empty mount: a key, a store and a root-only passphrase. `secrets.put` from a paired desktop, a restart, and the value is there. The mount holds no plain copy (a marker value is searched in all of `/data`).
- [ ] Each of the three sources, in their order. With the variable: it is in no process of the user, in `/proc/*/environ` or in `/run`, while a chat, a Python run and the health check run.
- [ ] A wrong passphrase, a store without its key and a stopped bridge each stop the container with their own `writer-server: ` line, and change nothing on the mount.
- [ ] A server of the last released image with a secret, a Matrix login, a paired desktop and a Git token is updated by the desktop: all four work, and `secrets.json`, `key.pem` and `session.json` are gone after the desktop connected.
- [ ] The same update with a new server that never answers: the old one runs again with its secrets.
- [ ] A store and a `secrets.json` that differ: the store wins, the file stays.
- [ ] Gate vectors on a host in auto mode: every new word and path is refused, also behind `env`, `sh -c`, a pipe and a full path; `grep -r password notes/`, a note named `pass.md` and `git log --grep=gpg` are not.
- [ ] A Python run, offline and online, cannot open the bus or list `/data/pass`.
- [ ] `writer serve` without the flag on a machine with a session bus uses the file and never opens the bus.

## Pros and Cons of the Options

### 1. The Secret Service over `pass` (chosen)

- Good, because Writer changes little and the desktop's code is used.
- Bad, because the bus cannot tell the agent from the server.

### 2. A backend of Writer's own over `pass`

- Good, because `pass show` by the agent fails, probed, when `gpg-agent` keeps nothing (`default-cache-ttl 0`, `max-cache-ttl 0`).
- Bad, because it is a second backend, starts `gpg` for each read and write, and `writer serve` has to be given the passphrase, which the ruling takes away from its environment. A descriptor would do it.

### 3. The plain file

- Good, because nothing can fail.
- Bad, because with one user the agent reads it with its file tools and with `cat`.

## More Information

- **2026-12-31, as built (lane 1).**
  - **Section 5 is superseded where the kernel allows it.** The agents are [confined](2026-12-31-confine-a-servers-agents-so-they-cannot-reach-the-secret-store-or-the-protected-folders.md) away from the bus and from `/data/pass`, for reading and for writing. The gate is the only guard on a kernel older than 6.12 with Docker's default settings, and on a server that says "not confined".
  - **`/data/pass` is not declared as a volume.** Section 2 says both "declared as a volume" and "without a mount it is in the data volume": Docker gives a declared volume without a mount a new, empty one each time the container is made again, so the second update would lose the secrets.
  - **The plain files are removed later than section 6 says.** "At the next start when none has [answered]" would remove them when Docker restarts a new server that fails, before the desktop goes back. They go when a paired desktop has connected, or at the first start 24 hours after the move.
  - What the old image wrote after such a return is taken again: a record of digests (`secrets-moved.json`) tells a file that changed from one that was moved.
  - The bridge runs at log level `warn`: at `info` it logs the name of each secret that is read.
  - An interrupted first start is started over: `/data/pass/.unfinished` is there until the first store is whole, and only then are its files removed.
  - Only the variables that `packaging/docker/rootfs/usr/local/lib/writer-server/environment` names reach the server.
- The probe's image and scripts were thrown away; the steps that matter are in "Patterns to follow".
- An open pull request of the bridge (36) locks session keys in memory. It changes nothing here.
- For the maintainer to answer before the release: whether an agent that can allow itself is accepted on a kernel where the bus stays reachable, or the sealed document is built for it.
- Revisit when the bridge has no release for a year, or when Writer needs option 2.

**Note, 2026-12-31 (lane 1 review, section 6).** The plain files are removed only while the vault is open, and then when the desktop has said that the server stays (`host.accept`, sent once its record names the new version) or 24 hours after the move. A desktop that only connects removes nothing, because its update can still fail and go back. The control key and the Matrix session are entries of their own beside the document, each up to 64 KiB. The store's entries are named after the server's data dir.

**Note, 2027-01-01 (section 6, a store that goes away later).** The server keeps one connection and one session with the Secret Service for its life (read in `keyring` 4.2.0 and its `zbus` store), and a bus or a bridge that s6 starts again knows neither. So when one of the two ends under a running server the container stops with `writer-server: … ended while the server ran`, and Docker's restart policy starts it whole. `gpg-agent` is found again by its socket, so s6 alone restarts it. The scripts are tested with stand-ins; `verify-container.sh` ends each of the two in a real container, which was not run yet.
