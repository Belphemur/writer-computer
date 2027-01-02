---
status: accepted
date: 2026-12-26
decision-makers: Writer maintainers
---

# Guide remote Docker setup over SSH, update in place what the desktop set up, and state that the server's data is not encrypted by Writer

## Context and Problem Statement

Server mode ([spec](../../SPECs/server-mode-spec.md), ADR [2026-12-22](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md) section 7) says "the desktop app drives setup": the desktop runs the `docker` CLI against a Docker context the user picks, starts the container, pairs with it, installs the agents and forwards their logins. Three gaps were left when phases 1 to 9 and the round-3 review fixes were done (2026-12-26):

1. **A server on another machine needs a terminal first.** The setup dialog lists Docker contexts and nothing else. A context for another machine is made with `docker context create … ssh://…` outside Writer, and the dialog neither says so nor checks that SSH and Docker work there. The remote case is the main reason to run a server, and it is the one path where the desktop does not do the work.
2. **There is no Update.** Spec 5.1 says the desktop pulls the newer tag and recreates the container with the same volumes. It was never built: the host record (`<app data>/servers.json`) keeps what the desktop needs to connect, not what it needs to create the container again (vault path, port, bind address, data volume). The documented route was Remove, then Set up again, which pairs from scratch.
3. **Nothing tells the user where their data is or how it is protected.** The vault path is a folder on the machine the Docker engine runs on, which is not the desktop for a remote context. The data volume holds agent logins, the TLS key, device tokens and the Matrix keys in plain files (spec 5.4: "plaintext at rest on the host volume … is the documented self-hosted trust boundary"). The dialog says neither.

The maintainer's rulings on 2026-12-26: rely on the Docker machine's disk encryption and say so; give the user the right information about paths; help the user set up a remote Docker ("ask that as part of remote setup and hand hold that process and verify it works"); document controlling Docker on another machine through SSH; and, because the desktop sets the server up, the desktop updates it in place, while a server the user set up themself is updated by the user.

## Decision Drivers

- Automatic over manual: one action that does every step, with step-by-step progress and a stop at the first failure (`.agents/skills/writer-decisions/SKILL.md`).
- Use what the user already has, never a copy of it: their SSH keys and agent, their Docker CLI. No second copy of a secret.
- Write as little as possible, and only in Writer's own places: no SSH or Docker config file written by Writer.
- Fail closed, and make failures visible in the app, with the one thing to do about each.
- One source of truth: one record of how a container was created; one start path; one table of error meanings.
- Truth over comfort (`docs/soul.md`): do not imply protection Writer does not give.
- The server runs unattended and must start alone after a reboot.

## Considered Options

Remote setup:

1. **Guided checks in the setup dialog, the context made through Docker's own CLI (chosen).**
2. A hint line with the command to run, and a docs page.
3. Writer speaks SSH itself (an SSH library, or its own tunnel) and does not need a Docker context.

Update:

1. **Record the run shape at setup; the desktop updates only what it set up (chosen).**
2. Read the run shape back from the existing container (`docker inspect`) at update time.
3. No Update; the user removes and sets up again.

Encryption at rest:

1. **State the boundary: the data is as protected as the Docker machine's disk (chosen).**
2. Encrypt the secrets file with a key held outside the volume (a Docker secret, or sent by the desktop at each start).
3. Encrypt the whole data volume inside the container.

## Decision Outcome

### 1. Guided remote setup

The Docker target step of the setup dialog asks where the server runs: **This computer** or **Another machine**. Existing contexts stay pickable for both, so a user who already has one skips the form.

For another machine the dialog asks for the host, the user, the port (default 22) and a name. **Check and connect** then runs, in order, stopping at the first failure, each step a row with its state and, on failure, the reason and the one thing to do:

1. `docker` is installed on this computer.
2. SSH reaches the machine without a prompt (`ssh -o BatchMode=yes -o ConnectTimeout=10 [-p <port>] <user>@<host> true`).
3. Docker answers there for that user (`ssh … docker version`).
4. The context is created: `docker context create <name> --docker "host=ssh://<user>@<host>[:<port>]"`. A context of that name with the same endpoint is reused; with another endpoint the user is asked for another name.
5. The context is verified (`docker --context <name> info`), and the machine's architecture read for the existing x86_64 line.

Rules that bind the implementation:

- Writer asks for the address only. It never asks for, reads, stores or logs a password, a passphrase or a key.
- Writer never accepts an SSH host key for the user and never passes an option that disables the check. An unknown host key is a failed step whose remedy is the exact `ssh` command to run once in a terminal.
- Writer writes no SSH or Docker config file. The context is made by Docker's CLI on the user's click (decided in auto mode, review). Writer never overwrites or removes a context it did not create in that run, and a context it created and did not use is named to the user, not deleted.
- Host, user, port and name are validated against a strict pattern before any child starts and are passed as arguments, never through a shell; a value that could be read as an option is refused.
- Every child goes through the bounded process runner with a time limit, with `DOCKER_HOST` and `DOCKER_CONTEXT` cleared. The meaning of each failure (host unreachable, host key unknown, permission denied, timeout, `docker` not found there, socket permission denied, daemon not running) comes from one table tested against captured output.
- The dialog follows `.agents/skills/writer-dialogs/SKILL.md`: a repeated click does nothing, Close always works and cancels the run, nothing waits on an event that may never come.

A user-facing how-to documents the same steps by hand, what both machines need, that the desktop then connects to the server's port 8443 directly (not through SSH), and troubleshooting matched to the dialog's errors. The dialog links to it.

Option 2 leaves the user alone at the step most likely to fail. Option 3 adds a dependency and a second way to reach a machine that Docker already reaches.

### 2. Update in place, for what the desktop set up

- **The run shape is recorded once, at setup.** When the desktop creates a container it stores in that host's record in `servers.json` what it used: the vault source path, the published port, the bind address, the data volume name, the pinned context name, and the image tag. One struct, written by the one setup path.
- **Managed or user-managed.** A host record with a run shape is managed. A record without one (paired by hand, or set up before this decision) is user-managed. One function answers; the web reads one field.
- **Update available** is the desktop's own version against the recorded image tag. The image is released with the app under the same version; `latest` is never used and no registry is queried.
- **`server_update_host`** pulls the new tag; stops the container within the host's close budget; removes the container and never a volume; creates it again from the run shape with the new tag and the same `--hostname writer-server`; waits through the one start path; checks that the host answers with the same `hostId` and the stored certificate pin, so the pairing is kept; then records the new tag.
- **It fails closed and recovers.** A failed pull touches nothing. A new container that does not become healthy is removed and the old image is started again from the same run shape; the record keeps the old tag and the reason is shown with "Show logs". The user is never left without a container.
- **One operation per host at a time**, shared with Start, Stop and Remove. Update is refused, with its reason, while a turn is running on the host.
- **A user-managed server has no Update button.** When its version is older than the desktop's it shows one line, "Version <x> available" (decided in auto mode, review).

Option 2 would cover servers already set up, but makes the container the record of the user's choices: a container changed or removed by hand could not be updated, and "what the desktop set up" would have no definition. Nothing is in use yet, so there is nothing to migrate. Option 3 loses the pairing at each update.

### 3. Encryption at rest: state the boundary

Writer does not encrypt the server's data. The setup dialog and the spec say, in one line, that the server's data is as protected as the disk of the machine Docker runs on (FileVault, LUKS, or the provider's volume encryption). Writer performs no check of that disk and claims none.

The dialog also says where things are: the vault folder is on this computer or on the named remote machine, and the data volume is a Docker volume on that same machine holding the server's settings, logins and keys.

Options 2 and 3 are not rejected for ever. A server that starts alone must find its key on the same machine, which protects a copied volume and not a compromised machine; a key sent by the desktop means no agent runs after a reboot until a desktop connects, against the "autonomous by default" ruling of 2026-12-25. Either would be its own ADR.

## Consequences

- Good: the remote case is done from the dialog, and a failure says what to fix.
- Good: updates keep the pairing, the volumes and the host identity.
- Good: the user knows where their notes and keys are and what protects them.
- Bad: Writer now runs `ssh` as well as `docker`, and reads their error output; that output differs between versions, so the table needs upkeep.
- Bad: servers set up before this change are user-managed until set up again.
- Bad: no part of this can be proven without a real second machine; tests use fake `ssh` and `docker` programs.
- Neutral: a new context appears in the user's Docker CLI, visibly, under the name they chose.

## Implementation Plan

- **Affected paths:** `apps/desktop/features/server/rust/` (`commands.rs`, `store.rs`, a new `remote_setup.rs` for the checks and the failure table, a new `update.rs` for the update and its rollback, `tests.rs`, `feature.json`, generated `web/bindings.ts`); `apps/desktop/features/server/web/` (`components/setup-dialog.tsx`, `components/server-section.tsx`, `ipc.ts`, `lib/`); `apps/desktop/features/server/tests/`; `SPECs/server-mode-spec.md` (5.1 Volumes and Upgrade, 5.2 step 1, 5.4); the user docs page for server mode.
- **Patterns to follow:** every command `async` through `commands::blocking`; children through `process_run.rs` with the pinned `--context`; the one start path `ready_to_run` / `when_up`; progress through the existing `server:start-progress` event with a generated payload type; atomic `servers.json` writes that keep unknown keys; `writer-dialogs` for every pending state; terse UI text (`docs/design.md`).
- **Patterns to avoid:** a shell string; a second wait loop; `docker rm -f` before a stop; removing a volume; any SSH option that skips host key checking; a hand-written copy of a generated binding; reading the run shape from anywhere but the record.
- **Dependencies:** none added.
- **Tests:** Rust with fake `ssh` and `docker` programs: each failure row and the happy path; argument validation (a host starting with `-`, spaces, shell characters); context reuse and name clash; update happy path keeps both volumes, hostname and pairing; a failed pull touches nothing; an unhealthy new container is rolled back; a second click does nothing; refusal while a turn runs; a user-managed host refuses by name. Web: the form, each row state, cancel, the Update button's states, the user-managed line, and nothing rendered with the `server` feature off.

### Verification

- [ ] "Another machine" with fake programs passes all five checks and selects the new context.
- [ ] Each failure in the table shows its own reason and remedy; an unknown host key is never accepted.
- [ ] No test or code path passes host, user, port or name through a shell.
- [ ] A host set up by the desktop has a run shape in `servers.json`; one paired by hand has none and shows no Update button.
- [ ] Update keeps `hostId`, the certificate pin and both volumes; a failed update leaves the old container running and the old tag recorded.
- [ ] The setup dialog states where the vault folder and the data volume are, and that Writer does not encrypt them.
- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `vp check`, `vp test` pass.
- [ ] Before a release, by hand: a real remote machine through the dialog, and a real update between two image versions.

## More Information

- **2026-12-31.** The run shape gets a third mount and an update moves the secrets once: [secrets in `pass`](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md), section 6. On the image the secrets are encrypted at rest; the rest of the data is not.
- Campaign phase 10 of server mode (tracking issue #117); built on the round-3 review fixes of PR #122.
- Amends section 7 of ADR [2026-12-22](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md) (desktop-driven setup); that ADR is not edited.
- Decided in auto mode, for review: Writer creates the Docker context through Docker's CLI; a user-managed server shows a version line and no button.
- 2026-12-27, after the review of the merged phase (decided in auto mode, for review):
  - Writer's own `ssh` check also passes `-o StrictHostKeyChecking=yes`, so the `ssh` command shown above is not the whole argument list. Docker's own SSH connection for a context follows the user's SSH settings; Writer cannot set that option for it, and the website page says so.
  - A missing container is made again, on Start or Update, only when the record's data volume is in that context and nothing answers at the server's stored address; otherwise Writer refuses and says why. An update counts as done only when the server that answers reports this app's release.
  - A container carries its setup's id as a label, the record keeps it, and an update, its rollback and a repaired start create the container with the record's own id (ADR [2026-12-26, pairing and setup defaults](2026-12-26-give-the-pairing-device-room-keys-before-verification-and-settle-the-server-setup-defaults.md)).
  - Stop waits as long as the calls of an update it cannot cut can take, which is up to 752 s when Docker hangs at every step (it was a fixed 150 s, which could end before the update did). A rollback no longer checks for or pulls the old image first.
