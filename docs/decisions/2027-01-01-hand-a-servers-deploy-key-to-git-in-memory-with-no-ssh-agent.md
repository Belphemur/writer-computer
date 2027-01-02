---
status: accepted
date: 2027-01-01
decision-makers: Writer maintainers
---

# Hand a server's deploy key to Git in memory, with no ssh-agent

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §5.5, "SSH". Lane 5 of [phase 15](../../.agents/skills/writer-server-mode-campaign/references/phase-15-server-parity.md), pull request #147.

**Supersedes in part** [sync a server's vault over SSH with a deploy key](2026-12-30-sync-a-servers-vault-over-ssh-with-a-deploy-key-set-up-from-the-desktop.md), its note of 2026-12-31: the bullets ""No `ssh-agent` runs" is reversed" and "`ssh-keygen` writes a file". And [secrets in `pass`](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md), section 4, the row "The SSH deploy key": only its "Handed to `ssh` through a private `ssh-agent`". The rest of both stands.

All of it was **decided in auto mode, review**. The rule it serves is the maintainer's: a server's key is never a readable file, and the user's own keys stay protected. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`.

## Context and Problem Statement

A headless Writer server (`writer serve`) syncs its vault with Git over SSH. The key is a deploy key the server makes, which opens one repository, or a key file the user mounts, which may be their own and open everything they have. The server's agents run as the server's own user, so file modes do not keep them from anything. What does is their confinement: bubblewrap, else Landlock, else nothing ([decision](2026-12-31-confine-a-servers-agents-so-they-cannot-reach-the-secret-store-or-the-protected-folders.md)).

The first build made a key with `ssh-keygen` in a 0700 folder of `/dev/shm`, and gave it to an `ssh-agent` of one `git` call with its socket in a 0700 folder of `/tmp`. Neither folder is one the confinement protects.

How does `git` get the key for one call so that an agent reaches it neither while it is made nor while it is used?

### What was probed (2026-12-31)

A native arm64 container, kernel 6.18, a throwaway key, and an SSH server on the container's own loopback that holds each call open. "Agent" is a child of the server in its real confinement; the last column is the same program outside one.

| What an agent tries                                                                          | Landlock                                             | bubblewrap                      | Outside a confinement |
| -------------------------------------------------------------------------------------------- | ---------------------------------------------------- | ------------------------------- | --------------------- |
| Read the new key in `/dev/shm/wgc-*/key` (first build)                                       | **Reads it**                                         | **Reads it**                    | Reads it              |
| List the key of the call's `ssh-agent` in `/tmp/wgc-*/a.sock` and sign with it (first build) | **Signs**                                            | **Signs**                       | Signs                 |
| Connect to a socket file in the protected folders `/data/writer` and `/run/writer`           | **Connects**: Landlock has no rule for a socket file | Not there                       | Connects              |
| Open a memory file (`memfd`) of a process outside, through `/proc/<pid>/fd`                  | Refused: it may not trace that process               | Not there: its own process list | Reads it              |

Not probed: a kernel from 6.2 to 6.11, whose Landlock has no scopes. The refusal of the last row does not come from the scopes, and a test asks a newer kernel without them.

## Decision Drivers

- No agent reads the key or signs with it, in each confinement the server can have.
- Never a file on a server, and no fallback to one.
- The user's own key does not leave by way of an agent.
- No new dependency, and the key's place is decided in one function (DRY > SOLID > KISS).

## Considered Options

1. **A memory file that one `git` inherits, and a key made in process (chosen).**
2. An `ssh-agent` with its socket in a protected folder.
3. `/dev/shm`, or a file in a protected folder, for the time of a call.
4. The key on standard input or through a named pipe.
5. An SSH client in Rust instead of `ssh`.

## Decision Outcome

Chosen option: 1. It is the only one that both confinements close, and it needs nothing new.

1. **The hand-over** (`ST/git/ssh.rs`, `Handed`). The private key, and the accepted host keys beside it, are each written to a `memfd`, mode 0600, close-on-exec. Close-on-exec is taken back in one child only, after the fork: the `git` of that call. `GIT_SSH_COMMAND` names the files as `/proc/$$/fd/<n>`. The shell that reads it must outlive `ssh`, because `ssh` closes every file it was given before it opens one, and a shell with nothing left to do becomes the program: hence a shell function, built in one place (`Handed::line`), also for `ssh-keygen`.
2. **Sealed.** Nobody changes either file during a call, and neither can be made executable (`MFD_NOEXEC_SEAL`, which some machines demand from Linux 6.3; older kernels do not know it and are asked again without).
3. **A failure is an error, not a file.**
4. **A key is made in process** (`ssh::make_key`): Ed25519 from `rcgen`, which was a dependency, written in OpenSSH's own format. `ssh-keygen` makes no key any more. It still reads a mounted one.
5. **No core file.** The `git` of a call and all it starts have `RLIMIT_CORE` 0.
6. **A mounted key needs confined agents.** Where the confinement in force is none, a mounted key is refused when it is prepared, when it is set up, and at every call: the same server can be started again without its confinement. One line says why and what to do. `ssh::check_mounted` is the one place that decides.
7. **A made key works there all the same.** What an unconfined agent can do with it: copy it out of a call, and read and write that one repository from anywhere until the key is deleted on the forge. It gains little by that, since it can read the server's secret store, where the key lies all the time.
8. **The mounted key of a call is the one that was checked.** Its public half is compared with the recorded one. A server that was started with another file says so, and syncs again after a new setup.

### Non-goals

- No protection of a made key from an unconfined agent.
- No change on the desktop: SSH there is the user's own setup.
- `gpg-agent`, which an agent under Landlock can connect to, is not part of this.

### Consequences

- Good, because nothing of the server's machine has a name that leads an agent to the key, and no second program holds it.
- Good, because the key goes with the call however that ends. There is nothing to clean up on a server.
- Bad, because an unconfined agent can now copy a key where it could only sign with it before. Point 6 pays for that with a feature: no mounted key on a server without confinement, which includes every server on a Mac.
- Bad, because a Mac has no memory files. There a made key is a 0600 file in a 0700 temp folder for the time of a call. A server that is killed in a call leaves it; the next start, or the next call, removes what is older than the longest call (31 minutes).
- Bad, because before Linux 6.12 an agent under Landlock can send a signal to `ssh`, so it can make it crash. The limit of point 5 stops a core _file_. A machine whose `core_pattern` is a program (`systemd-coredump`, `apport`) gets the memory of `ssh` all the same.
- Bad, because a server that is killed alone, outside a container, can leave a `git` that holds the key until its remote ends the call. The `ssh-agent` forgot the key by itself after the call's time. Confined agents do not reach that `git` either; in a container everything ends with the server.
- Neutral, because memory can be swapped to disk, as it could in `/dev/shm`. And copies of a made key stay in the server's own memory until they are written over: wiping them needs a dependency (`zeroize`). No process of the user reads that memory (`PR_SET_DUMPABLE` 0).

## Implementation Plan

- **Affected paths**:
  - `ST/git/ssh.rs`: `Handed`, `in_memory`, `Session`, `make_key`, `check_mounted`, `known_mounted`, `remove_left_keys`.
  - `ST/git/transport.rs`: `Exec::ssh_session`, `Exec::with_agents_confined`. `ST/git/vouch.rs`: `Secrets::deploy_key` gives a `SecretValue`.
  - `ST/process_run.rs`: `inherit` and `no_core_dump`; `ST/pysandbox/run.rs` uses `inherit` for bubblewrap's filter.
  - `F/git/rust/host_ssh.rs` (`way`, `prepare`), `F/git/rust/sync.rs` (`agents_confined`, `exec_of`), `F/git/rust/mod.rs` (`start`).
  - `packaging/docker/verify-container.sh`: the block "Git over SSH".
- **Dependencies**: none added or removed.
- **Patterns to follow**: every private key in Rust is a `features::secrets::SecretValue`. A program that needs the key is started with a `Handed` and a `Handed::line`.
- **Patterns to avoid**: an `ssh-agent`, a key in any folder on Linux, `SSH_AUTH_SOCK`, `ssh-keygen -t`, a second place that asks whether a mounted key may be used.
- **Configuration**: none. **Migration**: none; stored keys have the same format.

### Verification

- [x] No agent child reads what was handed to a child outside, under each confinement of the machine: `git::ssh::tests::an_agent_child_does_not_read_what_was_handed_over` (Linux only; CI sets `WRITER_REQUIRE_SANDBOX`). The container probe above shows the same.
- [x] A call is given the key and leaves none, in a file (on a Mac) or in an open file of the server (Linux, in CI): `a_call_is_handed_the_key_and_leaves_none`, `the_key_goes_with_a_call_that_fails_or_is_cut`, `the_key_goes_when_the_feature_stops`.
- [x] The files are sealed: `nobody_changes_what_was_handed_over` (Linux only, in CI).
- [x] A program of a call has no core file and a shell that stays: `a_program_that_is_handed_something_leaves_no_core_file_and_its_shell_stays`.
- [x] OpenSSH reads a made key and accepts its signature: `a_made_key_leaves_no_file_and_has_the_fingerprint_openssh_prints`.
- [x] A mounted key is refused without a confinement, also by a server that was started again, and a made one works there: `serve::git_tests::a_mounted_key_is_refused_where_nothing_confines_the_agents`.
- [x] Another key file than the checked one is not used: `a_mounted_key_is_used_only_as_it_was_checked_and_beside_confined_agents`.
- [x] What a killed server on a Mac left is removed: `a_key_that_was_left_is_removed_once_no_call_can_have_it`.
- [x] `verify-container.sh` passes on the image of this change. Its block "Git over SSH" runs twice: with the options of `compose.yaml` (bubblewrap) and with Docker's defaults (Landlock). It passed again on the image of `de3a2ce2` on 2027-01-01 (arm64, dev profile): set up with `git.setup` over the control channel, with a made key, against an `sshd` in the container. Not shown by it: a real forge, and the desktop's window.
- [x] The same with a mounted key, under both: tried by hand with the same probe on 2027-01-01, not part of the script.

## Pros and Cons of the Options

### A memory file that one `git` inherits, and a key made in process

- Good, because both confinements close `/proc/<pid>/fd` of a process outside, with no rule of ours to keep up.
- Bad, because the shell must outlive `ssh`, which is easy to lose and looks like a detail.
- Bad, because OpenSSH's key format is written by hand, some 40 lines.

### An `ssh-agent` with its socket in a protected folder

- Good, because a process that reaches it can sign and not copy the key.
- Bad, because Landlock does not stop a connection to a socket file wherever it is, and OpenSSH's agent has no abstract socket. Landlock is what an image started with Docker's defaults has.

### `/dev/shm`, or a file in a protected folder, for the time of a call

- Good, because it is the simplest: `ssh -i <file>`.
- Bad, because `/dev/shm` is open to both confinements, as probed.
- Bad, because in a protected folder it is a readable file again, on the data volume and in its backups after a crash. That is what the maintainer ruled out.

### The key on standard input or through a named pipe

- Good, because there is nothing to read a second time.
- Bad, because `ssh`'s standard input is `git`'s own, `ssh` reads a key file more than once, and a pipe's name can be opened first by another process.

### An SSH client in Rust instead of `ssh`

- Good, because the key would never leave the server's process.
- Bad, because it is a large new dependency that handles a network peer, and `git-lfs` and `git push` would still start `ssh` ([gix for everything but push and LFS](2026-11-24-use-gix-for-everything-but-push-and-lfs.md)).

## More Information

- Revisit when: gix has an SSH transport that needs no program; Landlock gets a rule for socket files; someone asks for a mounted key on a server without confinement; a `zeroize` dependency is approved.
