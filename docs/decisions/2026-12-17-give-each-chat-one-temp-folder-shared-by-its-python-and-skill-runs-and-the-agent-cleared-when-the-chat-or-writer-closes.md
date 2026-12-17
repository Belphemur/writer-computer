---
status: accepted
date: 2026-12-17
decision-makers: Writer maintainers
---

# Give each chat one temp folder, shared by its Python and skill runs and the agent, cleared when the chat or Writer closes

## Context and Problem Statement

ADR [2026-12-10](2026-12-10-let-a-skill-script-or-a-python-run-write-to-the-vault-by-copy-back-and-to-tmp.md) (point 3) gave every sandboxed run (`run_python`, `skill_run`) a private temp folder that dies with the run: `<run folder>/tmp` as `TMPDIR` on macOS, a tmpfs at `/tmp` under bubblewrap. The machine's `/tmp` is denied.

On 2026-12-17 the maintainer showed a chat where a skill's script was given `--out /tmp/lus-cost/2026-12-17`. It failed (`PermissionError: '/tmp/lus-cost'`), the hint said "Paths outside the vault need `files=`" (a grant `/tmp` can never get), the agent retried, failed again, and only then wrote into the vault. Their decision: temp is **for the chat**: one folder shared by every run of the chat and by the agent, on every OS and for every backend, and it is temp: cleared when the chat session is closed or Writer is closed, so no data stays.

What a scratch folder per chat is for: a script writes a pack of files, the agent reads them; the agent saves something, a script reads it; one run leaves an intermediate result for the next. Today each of these needs a vault path (which lands in the user's notes and in Git) or a home-folder grant on a card.

Constraints found in the code:

- macOS's sandbox (seatbelt) cannot mount a folder at another path. A literal `/tmp/x` in a script can never mean a Writer folder there. bubblewrap can bind a folder at `/tmp`.
- A run's folders come from `pysandbox/stage.rs` (`Work`, `boot_dir`: per app start, swept at the next start by `sweep_old_boots`). `run.rs` sets `HOME`, `TMPDIR` and the caches from them.
- The app knows the chat of a call (`ChatHandle`, the way `agent_results` reaches `pysandbox::Request`).
- A backend is told extra folders at launch (`Spawn.add_dirs`, Claude's `--add-dir`; OpenCode through its own launch).
- The chat's state machine is `agent/runner.rs` (`Session`: `close`, `shutdown`); the close path and its budget are `close.rs`.

## Decision Drivers

- The agent's first idea ("write it to temp, then read it") works, on macOS and Linux, on Claude and OpenCode.
- Temp is temp: nothing of it outlives the chat's session or the app. Never in the vault, never in Git.
- The machine's shared `/tmp` stays out of the sandbox (other programs' sockets, tokens and files).
- No card for it: it is Writer's own folder, made for this chat.
- One owner of the folder's life (create, hand out, delete); no second temp mechanism beside it (DRY).
- The sandbox's other rules do not move: home grants, vault copy-back, the network, secrets.

## Considered Options

- **A. One folder per chat, owned by the chat's session, bound as the runs' temp and handed to the agent.**
- **B. Mount the machine's `/tmp`** (or a `/tmp/writer-…` under it) in the sandbox.
- **C. Keep temp per run**, and only fix the hint and the guidance.

## Decision Outcome

Chosen option: **A**. B exposes other programs' temp files to scripts and leaves data in a place Writer does not clear. C keeps the three hand-offs above impossible without the vault or a card.

This supersedes point 3 of ADR 2026-12-10 for a run that belongs to a chat. A run with no chat keeps the per-run temp of that ADR.

### 1. The folder

- **Where:** `<app data>/python/chat-tmp/<boot>/<id>/`, `<boot>` the app start's folder (`stage::boot_dir`, the existing per-start scheme) and `<id>` a random name made for the chat's session in this app run (not the chat's id: a path must not say which chat it is). Created owner-only (`0700`), through the one folder maker of `pysandbox/stage.rs`.
- **Owner:** the chat's session in the app. It makes the folder when the chat's session starts (the path must exist before the backend launches, see 3), keeps it across a restart of the chat's process (a reload, the idle limit ending the process and a later message starting it again), and deletes it when the chat is closed, its window closes, the vault is switched, the feature is switched off, or Writer quits. One function deletes; every one of those paths calls it (the close path under its existing budget, `close.rs`).
- **After a crash:** the next start sweeps every earlier start's `chat-tmp` (`sweep_old_boots` gains the kind). So "Writer is closed" clears it even when the close did not run.
- **A reopened chat** (after closing it, or after a restart of Writer) starts with a new, empty folder.
- **Size:** capped at 2 GiB per chat, measured before a run starts. Over the cap, the run is refused with one line saying the chat's temp folder is full and where it is. A single file stays under the run's existing file-size limit.
- **Never:** in the vault, in Git, in the index, in a log line (its contents and file names), in the chat note, in telemetry.

### 2. In the sandbox (`run_python` and `skill_run` of a chat)

- The folder is the run's temp: `TMPDIR` (and `TMP`, `TEMP`) name it, read and write, on every OS. `tempfile`, `mktemp` and every library that asks the system for temp use it.
- **The path Writer gives is valid inside and outside the sandbox, on every OS.** Under bubblewrap the folder is bound at its own real path, and also at `/tmp` (in place of the tmpfs), so a literal `/tmp/x` works there too. On macOS a literal `/tmp/x` cannot be redirected and stays denied; the run's hint for a refused write under `/tmp`, `/private/tmp` or `/var/tmp` names the chat's temp folder (`$TMPDIR`) instead of `files=`. This is the one difference between the systems, and the agent is told to use the path it was given, never a literal `/tmp`.
- The run's `HOME` and caches stay the run's own folder, deleted with the run, as today. Only temp is shared.
- It is not a grant: no card, no ticket, no allowance, not in a run's digest or key. A run that asks nothing still asks nothing.
- No unix sockets in it for a run that may not use them (the existing socket rules apply to it as to the run's folder today).
- **Skills use the same folder** as `run_python` (decided with the maintainer). A skill's script must treat what it finds there as untrusted input; the `writer-skills` guidance says so.
- **Not shared:** a run with no chat (the `writer` CLI outside a chat), the skill validator, and a `skill_update` script on its private copy (`StagedRoot`) keep a private per-run temp. A sub-agent's runs use its chat's folder.

### 3. For the agent

- The backend is launched with the folder as an extra working folder, through its descriptor: Claude `--add-dir` (the existing `add_dirs`, built in `agent/session.rs` for a project folder today). OpenCode has no `add_dirs` reader today: its backend allows the folder through its own configuration (the permission rules it writes in `features/opencode/rust/config.rs` / `modes.rs`, checked against `contract/openapi-2.4.0.json`), so its file tools and shell reach the folder without a prompt; if the 2.4.0 server offers no way to do that without a prompt, the engineer stops and reports it instead of weakening another rule. The agent's own file tools and shell read and write it without a prompt. Shared code names no backend.
- Writer's own gates treat it as the chat's: the shell rules do not ask for a path inside it.
- The agent is told once, in the chat's Writer block: the path, that it is shared with `run_python` and `skill_run` as their temp, and that it is deleted when the chat closes, so anything to keep goes into the vault. The `files=` and skill texts say the same in one sentence (one wording, the bundle version bumped).

### 4. One owner for each fact (DRY, then SOLID, then KISS)

| Fact                                              | Its one home                                                                                              |
| ------------------------------------------------- | --------------------------------------------------------------------------------------------------------- |
| Where a chat's temp folder is, its mode, its life | one small Tauri-free module beside `pysandbox/stage.rs` (make, path, delete, sweep, measure)              |
| Which chat a call belongs to, and its folder      | the chat's handle (`ChatHandle`), filled by the app, never from a call's arguments                        |
| What a run's temp is                              | `run.rs`, where `TMPDIR` is set today: the chat's folder when the request carries one, else the run's own |
| How the sandbox binds it                          | `policy.rs`, one entry beside the run folder's (seatbelt rule; bubblewrap binds)                          |
| How a backend is told an extra folder             | its descriptor (`add_dirs` and OpenCode's twin)                                                           |
| What the agent is told                            | one sentence constant, used by the Writer block, `files=` and the skills                                  |

No second temp scheme: the per-run temp stays the same code with a different folder. No setting, no UI.

### Non-goals

- No access to the machine's `/tmp`, on any system.
- No temp that survives the chat or the app; nothing to keep a file from it (the vault is for that).
- No sharing between chats, windows or vaults.
- No change to home-folder grants, vault writes, the network or secrets.
- No listing or cleaning UI.

### Consequences

- Good: "write to temp, read it back" works for scripts, skills and the agent, the same on both backends.
- Good: scratch data stops landing in the vault.
- Bad: a run's temp files now outlive the run, until the chat closes: a secret a script writes there stays readable by later runs and by the agent for that time. The guidance says temp is shared.
- Bad: a reviewed skill can read files an unreviewed script left in temp. Skills are told to treat it as untrusted.
- Bad: on macOS a hard-coded `/tmp` still fails (with a hint that now says what to use).
- Bad: under bubblewrap temp is on disk, not in memory, and its cap is checked before a run, not enforced during it.
- Neutral: one more folder per open chat in the app data, deleted by the close path.

## Implementation Plan

- **Affected paths**
  - `apps/desktop/src-tauri/src/pysandbox/`: a new module for the chat temp folder (make, delete, sweep, measure); `stage.rs` (`sweep_old_boots`); `mod.rs` (`Request` carries the folder, `None` for no chat, the validator and a staged root); `run.rs` (temp variables, the size check, the `/tmp` hint beside `PATHS_HINT`); `policy.rs` (seatbelt and bubblewrap entries; the tmpfs only when there is no chat folder).
  - `apps/desktop/src-tauri/src/agent/session.rs` (where a chat's launch is assembled and `add_dirs` is built) and `runner.rs` (`Session::close` / `shutdown`): the folder's owner is the object that lives as long as the chat is open in this app run, not the process; the engineer names it in the report. `backend.rs` and `transport.rs` (the extra folder at launch), `ipc/host.rs` (`ChatHandle`), `writer_prompt.rs` (the sentence), `close.rs` only if a new step is needed.
  - `apps/desktop/features/opencode/rust/` (its launch takes the extra folder), `features/python/rust/{ipc,cli}.rs` and `features/skills/rust/ipc.rs` (pass the folder for a chat's call), the `writer-python` and `writer-skills` skills, `managed_skills/bundle.rs` (version).
  - Shell rules: `agent/shell_readonly.rs` (and the Code Mode pre-gate) treat a path inside the chat's temp folder as the chat's own, by the folder the session holds, never by a path pattern.
  - Specs: `SPECs/agent-python-sandbox-spec.md` ("a /tmp per run" becomes this), `SPECs/native-agent-spec.md`, `SPECs/opencode-backend-spec.md`, `SPECs/agent-skills-spec.md`. A dated note in ADR 2026-12-10 pointing here.
- **Patterns to follow:** `stage::boot_dir` and the sweeps; the way `agent_results` travels from the chat to the request; `Spawn.add_dirs`; the close path's budget; one sentence constant for agent texts.
- **Patterns to avoid:** the folder from a call's arguments; the chat id in a path; a backend name in shared code; a second sweep or delete routine; logging file names; deleting through a link (delete the folder Writer made, no follow).
- **Tests**
  - Rust: two runs of one chat see each other's temp file, two chats do not; a run with no chat, the validator and a staged-root run get a private temp; `TMPDIR` is the folder; the bubblewrap policy binds it at its path and at `/tmp` and has no tmpfs, and has the tmpfs without a chat; the seatbelt policy allows it and still denies `/tmp`; the `/tmp` hint; the cap refuses a run; the folder survives a process restart of the chat and is gone after `close`, `shutdown`, window close and feature off; the boot sweep removes an earlier start's folders; the folder is `0700`, its name is not the chat id; a symlink placed in the folder does not let a run read outside (real macOS sandbox test), and deleting the folder does not follow one; no digest or key changes with the folder; both backends are launched with it.
  - Web: none expected (no UI).

## Verification

- [ ] In a Claude chat, `run_python` writes a file to its temp, the agent reads it with its own tool without a prompt, and a `skill_run` in the same chat reads it too.
- [ ] The same in an OpenCode chat.
- [ ] A second chat does not see the first chat's files.
- [ ] Closing the chat deletes the folder; quitting Writer deletes every chat's folder; after a forced kill the next start removes them.
- [ ] A script with a literal `/tmp` path works under bubblewrap and, on macOS, fails with the hint that names the chat's temp folder.
- [ ] No card appears for the folder in any mode.
- [ ] `cargo test`, `cargo clippy -D warnings`, `cargo fmt --check`, `vp check`, `vp test run` pass.

## More Information

- Decided with the maintainer on 2026-12-17: per chat, shared by scripts, skills and the agent; cleared when the chat session or Writer closes; every OS and backend.
- Decided in auto mode, for review: the random folder name per session, the 2 GiB cap checked before a run, the folder kept across a restart of the chat's process, and a new empty folder for a reopened chat.
- Supersedes point 3 of ADR [`2026-12-10-let-a-skill-script-or-a-python-run-write-to-the-vault-by-copy-back-and-to-tmp`](2026-12-10-let-a-skill-script-or-a-python-run-write-to-the-vault-by-copy-back-and-to-tmp.md) for runs of a chat. Related: ADR [`2026-12-04-grant-a-home-folder-…`](2026-12-04-grant-a-home-folder-to-a-python-or-skill-run-on-a-card.md), spec `SPECs/agent-python-sandbox-spec.md`.
- 2026-12-17, from the implementation and three security reviews (the code and the specs are the rule where this record differs):
  - **Landed as a split, decided with the maintainer the same day.** The folder is shared by the chat's Python and skill runs inside the sandbox. The agent's own reads and writes there ask as before: section 3 (no prompt for the agent, on Claude and OpenCode) is not in force. The reviews showed that a path in the folder can be made to lead outside it after a run (on macOS a folder holding a link can be moved in; on Linux without bubblewrap a link can be made), and that a process can outlive its run where no PID namespace ends it, so a card-free answer could be steered outside the folder. Card-free access returns only with a kernel-enforced end of every run, an answer for a folder holding a link, and Claude's access answered by Writer's own check at call time; the item is in `TODOS.md`. The captures made for it stay (`k-k04`, `k-k05`, `k-k06`, OpenCode `c11`).
  - The id in the path is per app start (`app_start.rs`), not per machine boot, and the sweep of earlier starts runs from core setup, so safe mode after a crash still clears. There is no skill validator run; a `skill_update` script on its staged copy and a run with no chat keep a private temp.
  - A run's detached children are swept at its end on macOS (`process_run/sweep.rs`, best effort, not kernel-enforced); a sweep that cannot say it ended everything marks the folder, so later runs of the chat get a temp of their own, and the run's report says so. Under bubblewrap the PID namespace ends them.
  - Added in auto mode, for review: after a run that was given a secret, a file in the folder holding the secret's value is removed (the folder is cleared when the scan cannot see everything), and the report says so; a card that already opens because the run sends out shows a row for the folder, which changes no allowance and never opens a card by itself. On macOS a run can no longer make a hard link in the folder.
