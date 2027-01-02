# Phases 15 to 18 as built, and the lane plan of phase 15

## As built (2027-01-01)

All four phases were built on `feat/phase-15-server-parity` and merged into the default branch on 2027-01-01 by
one pull request (#134, squash commit `f2529ecc`). Each lane
was a stacked pull request with one blind review, squashed into the phase branch:

| Phase | Lane                                                            | PR   | Commit     |
| ----- | --------------------------------------------------------------- | ---- | ---------- |
| 15    | 1 image: s6-overlay, one user, `pass`, confined agents, compose | #138 | `57873b57` |
| 15    | 2 every Writer tool for every agent, Python on the image        | #144 | `4e99ebde` |
| 15    | 3 cards in the room and on the desktop                          | #139 | `4be69ed6` |
| 15    | 4 Git from the desktop, SSH deploy key (phase 14)               | #136 | `7d7f4ac6` |
| 15    | deploy key in memory, out of reach of the agents                | #147 | `141967b3` |
| 15    | tests that took each other's state on CI                        | #141 | `286ada15` |
| 16    | 1 the encrypted file, Export… and Import… on the desktop        | #135 | `af43c33d` |
| 16    | 2 `secrets.import`, Send secrets… and Import file… on a server  | #140 | `9c269128` |
| 17    | A one path for a chat's images and PDFs                         | #137 | `723491f6` |
| 17    | B pictures and PDFs from the Matrix room                        | #142 | `4f465868` |
| 17    | C writing to a server's chat from the desktop, with files       | #143 | `dd0865ca` |
| 17    | the room's line for a desktop message                           | #146 | `c790d4a4` |
| 18    | A the list of MCP servers                                       | #145 | `d0f8e38e` |
| 18    | B the sign-in to them                                           | #148 | `0960cbe2` |
| 17    | one download that Writer bounds, for a room's pictures and PDFs | #149 | `9e7ff987` |
| 15    | a server's lasting tool approvals in Writer's own store         | #150 | `305f99c6` |
| all   | the review threads of #134, the rulings, the container proof    | #151 | `8e6ef9e6` |

**Not built:** syncing a mounted folder that is already a clone; "Key file" in the setup dialog; a list of the
approvals a server keeps; free text from a followed pane; the room's line when an MCP server needs a sign-in;
pictures the bot posts. **What differs from the plan below:** `/data/agents/shared` and the settings snapshot
stay, and no `ssh-agent` runs ([decision](../../../../docs/decisions/2027-01-01-hand-a-servers-deploy-key-to-git-in-memory-with-no-ssh-agent.md)).
The rest of what was decided on the way is in the dated notes of each ADR.

**#150 was decided in auto mode, the maintainer has not reviewed it yet:** an "Always" for a tool that is no shell
command is kept by project in the server's secret store, and the agent is told "once"; agents on a server cannot
write Claude's settings files any more; rules saved there before stay in force
([decision](../../../../docs/decisions/2027-01-01-keep-a-servers-lasting-tool-approvals-in-writers-store-never-in-the-agents-settings-file.md)).

**Landed after it: #152** (`fix/p15-7-tool-writes-author`), what Writer's own tools write in a turn belongs to the turn.
The container proof found the bug, and the desktop had it too. Three data-loss reviews refused its Undo; two fix
passes closed what the first two found. The maintainer accepted the third review's cases on 2027-01-02 ("undo is a
rarely used feature and anyway we have git repo under the vault for it"): they are listed in spec 6.5 and `TODOS.md`.

**Lessons:**

1. **No direct commit on the phase branch while lanes are open**, docs included: each one makes every open lane
   merge again and run its CI again. What a lane owes (ADR notes, router lines, changelog) goes to a notes file
   and lands in one integration pass at the end.
2. **The gates after every merge include the whole-tree scan tests** (`host_env::`, `path_inventory`, `every_`,
   `no_other`, `_is_listed`), not only the modules the lane touched: two lanes that are green alone break a scan
   together. **A lane's own gate runs every test that scans the sources too, and finds them by what they do, not by
   a name filter:** CI failed three times on a scan that the filter had missed (`host_env`, `path_inventory`, and
   `test_script::tests::no_fake_polls_with_sleep`). Search for the tests that reach `CARGO_MANIFEST_DIR` and read
   `.rs` files, through their helpers as well, and check that those three are in the list.
3. **Merge only on a "CI gate" check that exists and is green.** A head with no check yet is not a green one.
4. **The blind review is not a formality:** it found a NO-LAND in three of the last five lanes (#144 an agent's own
   Python ran with the user's secrets, #145 a new key went to an old address, #148 a stored sign-in was erased
   without asking). A fix pass made after the review has been read by nobody: name it for the whole-branch review.
5. **Two lanes that are each right can open a hole together** (one user and an `ssh-agent`: #138 and #136, closed by
   #147). Look at the security table of each ADR again once both are in.
6. **A fix that gives Undo to a new kind of change gets its data-loss review first,** before its other tests, docs or
   polish. Undo writes and deletes the user's files: for every operation it now covers (create, move, rename by case
   only, a file that is no text) say what Undo does, and prove with a test that the content is still there (#152).

# The lane plan of phase 15 (2026-12-31)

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

**To prove in a real container.** One uid for everything; the secret of a paired desktop is there after a
restart and in no plain file; **a volume made by the last released image is updated, and the old image
runs on it again when the update fails**; a failing start stops the container with its reason.

**As built (2026-12-31).** The agents are confined, bubblewrap else Landlock
([decision](../../../../docs/decisions/2026-12-31-confine-a-servers-agents-so-they-cannot-reach-the-secret-store-or-the-protected-folders.md)),
which answers the maintainer's question below on every supported kernel (6.18 and newer). `/data/agents/shared`,
`child_readable_dir` and the settings copy stay: a confined agent cannot read the data folder, so lane 2
keeps the copy too. `verify-container.sh` passed on the arm64 image of `de3a2ce2` on
2027-01-01, and the real agents used it with a scripted model. What that did not show is in `TODOS.md`:
"Before a release with phase 15" and the "Needs you, not proven anywhere" lines.

**Settled 2027-01-01.** `keyring` does not find a restarted bus or bridge in the same process, so the
container stops when one ends under a running server (`writer-server/finish`).

**Open.** Which of the six capabilities s6 can do without; whether the Matrix store's passphrase
can be changed; NFS and SMB vaults. For the maintainer: the vault owner as the default user. What an
agent can reach was answered by its confinement and the rulings of 2027-01-01 (`closed-phases.md`).

## Lane 2: every tool for every agent, Python on the image

**Scope.** The host opens the desktop's socket; OpenCode gets its chat-bound tools; Python and skill
scripts run; the desktop passes the seccomp profile and `systempaths=unconfined`; `host.info` says which
sandbox is in force; shell commands in auto mode follow the gate alone.

**Removes.** `cut_off` and its branches, `pysandbox/on_host.rs`, the settings snapshot.

**Tests.** Tool lists of the desktop and the host compared as sets, for both backends; the plugin's shell
hook in auto mode against a host; the desktop's arguments; the refusals of a caller outside the chat.

**To prove in a real container.** `run_python` offline, online, with a secret and with a dependency;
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

**To prove in a real container.** A chat with a room: **its card is answered in the room, and another one of
it in a desktop that follows it**; a chat a desktop started: in the desktop. A real phone and a real
window are the maintainer's.

**Found in review.** ♾️ for a tool that is not the shell went to the backend, which keeps it in a file the
agents can write. Every lasting answer on a server is in the secret store
([ADR](../../../../docs/decisions/2027-01-01-keep-a-servers-lasting-tool-approvals-in-writers-store-never-in-the-agents-settings-file.md)).

**Open.** How long each backend lets a call wait; how clients write ♾️.

## Lane 4: Git from the desktop, over SSH

**Scope.** The desktop's setup page for Git (nothing but `git.setup` exists today), `https` with a token
and SSH with a deploy key, GitHub and Forgejo, the mounted key, the mounted clone, the conflict notice.
The 2026-12-30 decision is the brief, read with its note of 2026-12-31: the key is in the secret store,
`ssh` gets it from an agent that lives for one call, and a mounted key reaches `writer serve` on a
descriptor.

**Removes.** "Remotes are `https://` only"; the key files of that decision's section 5.

**Tests.** Those of the decision; `ssh-agent` gone after each call, a failed and a cut one included.

**To prove in a real container.** **A server set up from the desktop syncs over SSH with a deploy key** (a
local forge in a second container), and neither `/data` nor `/run` holds the private key in plain.

**Open.** The forge items of the decision's own list. For the maintainer: a deploy key test on a real GitHub repository.
