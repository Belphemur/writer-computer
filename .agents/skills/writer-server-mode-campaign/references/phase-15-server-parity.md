# Phase 15: a server does what the desktop does

Added 2026-12-31 by the maintainer after phase 12 merged with four things a server could not do. ADRs
(all 2026-12-31, the contract of each lane):

- (a) `run-the-server-image-under-s6-overlay-with-one-user`
- (b) `keep-a-servers-secrets-in-pass-behind-the-secret-service`
- (c) `show-a-server-chats-cards-in-its-matrix-room-and-on-the-desktop-that-follows-it`
- (d) `give-every-agent-on-a-server-all-of-writers-tools-over-the-desktops-own-route`
- (e) the SSH decision of 2026-12-30, `sync-a-servers-vault-over-ssh-with-a-deploy-key-…`, with its note
  of 2026-12-31 (it was phase 14)

The probes behind (a), (b) and (d) are tables in those ADRs. They ran on arm64; the image is amd64.

## Shape

One phase branch, `feat/phase-15-server-parity`, from the default branch; one stacked pull request for
each lane against it, CodeRabbit triggered on each; one pull request to the default branch at the end.
Order: **1, then 2; the desktop halves of 3 and 4 run beside 1.**

| Lane                       | Needs the new image                                       | Does not (can start beside lane 1)                                                             |
| -------------------------- | --------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| 1. Image, one user, `pass` | It is the image                                           | The file-tool rule, `--secret-store`, the move of `secrets.json`, `PR_SET_DUMPABLE`            |
| 2. Tools and Python        | Python with bubblewrap, the checks in the container       | The host's socket, the end of `cut_off` (on a bare host they work today)                       |
| 3. Cards                   | The card of a Python run on the image                     | The card model, `chat.card.answer`, the pane, the reactions, lasting approvals                 |
| 4. Git over SSH            | The key through `ssh-agent`, the mounted key's descriptor | The URL parser, the setup page and its step, the forge calls, `https` with a token in the page |

**Conflicts to plan for.** `F/server/rust/commands.rs` `docker_run_args` is changed by 1 (mount, tmpfs),
2 (two options) and 4 (key file): lane 1 makes its arguments one struct. `agent/shell_gate.rs`: 1 and 2.
`F/agent/rust/host_ports.rs`: 3 only. `serve/host.rs`: 1 and 2.

**Never release lane 1 without its file-tool rule**: with one user it is what keeps an agent's `Read` out
of `/data/writer`.

## Lane 1: the image with one user and `pass`

**Scope.** s6-overlay 3.2.3.2 as PID 1; the five services; `PUID`/`PGID`; the bridge 0.7.2; the key and
the store made at the first start; `--secret-store keyring`; the TLS key, the Matrix session and the
Matrix passphrase in the store; `writer serve` not dumpable; the gate's new words and folders; the
path rule for file tools; the move from today's image; the claims corrected (list in ADR (a)).

**Removes.** `entrypoint.sh`, the second uid in `spawn_identity.rs`, `run_as_agent`, the signal helper,
`program_file.rs`'s helper, `child_readable_dir`, `ChildFiles` modes, `/data/agents/shared`,
`libcap2-bin`, `STORE_PASSPHRASE` for new logins.

**Tests.** Rust: the store's choice and its refusal, the move and its every interruption (between the
write, the read back and the removal), the tool table against the path rule, gate vectors. No test
opens a real bus or keychain. Shell: `verify-container.sh` rewritten.

**Proven in a real container.** One uid for everything; the secret of a paired desktop is there after a
restart and in no plain file; **a volume made by the last released image is updated, and the old image
runs on it again when the update fails**; a failing start stops the container with its reason.

**As built (2026-12-31).** The agents are confined, bubblewrap else Landlock
([decision](../../../../docs/decisions/2026-12-31-confine-a-servers-agents-so-they-cannot-reach-the-secret-store-or-the-protected-folders.md)),
which answers the maintainer's question below on every kernel from 6.12. `/data/agents/shared`,
`child_readable_dir` and the settings copy stay: a confined agent cannot read the data folder, so lane 2
keeps the copy too. The container proof has not been run: only the services with a stand-in for `writer`.

**Open.** Which of the six capabilities s6 can do without; whether `keyring` finds a restarted bridge in
the same process; the `finish` script that stops the container; whether the Matrix store's passphrase
can be changed; NFS and SMB vaults. For the maintainer: the vault owner as the default user. **To answer
before the release**: the agent can write its own approvals into the store (ADR (b), section 5: the sealed
document would close it), and reach the Git history, settings and paired devices (ADR (a), section 5).

## Lane 2: every tool for every agent, Python on the image

**Scope.** The host opens the desktop's socket; OpenCode gets its chat-bound tools; Python and skill
scripts run; the desktop passes the seccomp profile and `systempaths=unconfined`; `host.info` says which
sandbox is in force; shell commands in auto mode follow the gate alone.

**Removes.** `cut_off` and its branches, `pysandbox/on_host.rs`, the settings snapshot.

**Tests.** Tool lists of the desktop and the host compared as sets, for both backends; the plugin's shell
hook in auto mode against a host; the desktop's arguments; the refusals of a caller outside the chat.

**Proven in a real container.** `run_python` offline, online, with a secret and with a dependency;
`skill_run`; **OpenCode calls every Writer tool once**; the same image with a plain `docker run` runs
Python offline and says why not online.

**Open.** AppArmor on Ubuntu and Debian hosts (a third option may be needed); Docker Desktop and
OrbStack; an LSM that forbids user namespaces altogether (then Landlock, said in the row).

## Lane 3: cards in the room and on the desktop

**Scope.** The card model and registry of the 2026-12-30 decision; ✅ ♾️ ❌ put on by the bot; the card in
the pane that follows the chat, with `chat.card.answer`; the first answer wins; no deadline; the control
room's line; lasting approvals from both; skills created in `suggest` mode.

**Removes.** `NO_CARDS_TEXT`, `NO_DIALOG`, `gateway.approval-timeout`, the gateway's two card maps.

**Tests.** Table-driven over `CARD_KINDS` × origin × place; the race of two answers; a fake clock past
every old limit; Stop; a lost connection.

**Proven in a real container.** A chat with a room: **its card is answered in the room, and another one of
it in a desktop that follows it**; a chat a desktop started: in the desktop. A real phone and a real
window are the maintainer's.

**Open.** How long each backend lets a call wait; how clients write ♾️.

## Lane 4: Git from the desktop, over SSH

**Scope.** The desktop's setup page for Git (nothing but `git.setup` exists today), `https` with a token
and SSH with a deploy key, GitHub and Forgejo, the mounted key, the mounted clone, the conflict notice.
The 2026-12-30 decision is the brief, read with its note of 2026-12-31: the key is in the secret store,
`ssh` gets it from an agent that lives for one call, and a mounted key reaches `writer serve` on a
descriptor.

**Removes.** "Remotes are `https://` only"; the key files of that decision's section 5.

**Tests.** Those of the decision; `ssh-agent` gone after each call, a failed and a cut one included.

**Proven in a real container.** **A server set up from the desktop syncs over SSH with a deploy key** (a
local forge in a second container), and neither `/data` nor `/run` holds the private key in plain.

**Open.** The forge items of the decision's own list. For the maintainer: a deploy key test on a real GitHub repository.
