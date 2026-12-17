---
status: accepted
date: 2026-12-10
decision-makers: Writer maintainers
---

# Let a skill's script or a Python run write to the vault by copy-back, with a private /tmp per run, on an approval that names the paths

This ADR extends [Grant a home folder to a Python or skill run on a card](2026-12-04-grant-a-home-folder-to-a-python-or-skill-run-on-a-card.md) (its grammar and its card picker) and refines what is remembered by [Trust a skill with secrets or home folders…](2026-12-08-trust-a-skill-with-secrets-or-home-folders-from-its-first-approved-run-until-its-files-change.md), [Let a skill with secrets be allowed for a chat or a project on the shell route](2026-12-09-let-a-skill-with-secrets-be-allowed-for-a-chat-or-a-project-on-the-shell-route.md) and addendum D7 ("Allow for this chat") of [Deliver Writer's tools as each backend's own plugin…](2026-12-02-deliver-writers-tools-as-each-backends-own-plugin-with-mcp-as-one-route.md). It supersedes nothing. Specs: [`SPECs/agent-python-sandbox-spec.md`](../../SPECs/agent-python-sandbox-spec.md), [`SPECs/agent-skills-spec.md`](../../SPECs/agent-skills-spec.md).

## Context and Problem Statement

A `run_python` run or a skill's script (`skill_run`) cannot write to the vault. The vault files it names (`files=`, a skill's `metadata.writer-files`) are copied read-only into `vault/` in the run folder, and the vault and `/tmp` are refused as grants (only `~/...` paths of the home folder can be granted, `rw` on the user's write list). "Returning produced files (an `outputs` list)" was listed as not done. So a skill such as `jira-api` cannot save its report into a note, and a script cannot leave a file in `/tmp` for its next run. The machine's real `/tmp` is shared by every process, so binding it would let a script exchange data with anything else on the machine.

The maintainer, 2026-12-10: a skill and a Python run should be approvable to write files, only inside the vault with a `/tmp` private to each run (never the shared `/tmp`), and the vault permission must be clearly visible when approving a single run, a chat allowance and a skill's remembered (project) approval.

## Decision Drivers

- Writer has one write path for the vault; nothing else writes notes (docs/consolidation.md "one write path").
- The user's own edits are never overwritten by a run.
- What the user approves is what runs: a write the approval did not name never happens, and an approval never widens later.
- Every card keeps the `writer-cards` contract: one call, one answer.
- A webview plugin can press a card button but not a native dialog, so every durable approval is confirmed natively.
- The MCP route and the shell route behave the same.

## Considered Options

1. **Copy-back.** The script writes into its staged copy of the granted vault paths; after the run Writer compares the copy with what it staged and applies the creates, modifies and deletes through its own write path.
2. **Direct writable bind.** The real vault folder is bound writable in the sandbox; the script edits files in place.
3. **An `outputs` list.** The run returns produced files to the agent, which writes them with its own edit tools.

## Decision Outcome

Chosen option: **1, copy-back**, because it keeps the one write path, lets Writer refuse protected paths and catch concurrent edits, and lands every write in the turn's Changes card with Undo. Option 2 bypasses the write path and races the user's edits mid-run. Option 3 needs a second call and the agent's writes would not be bound to what the user approved.

### The decision

1. **Grammar.** In `files=` and `metadata.writer-files`:
   - a vault-relative line followed by ` rw` (`Reports/ rw`, `Reports/q4.md rw`) is a **vault write grant**; without `rw` the line keeps today's read-only copy;
   - every absolute path stays refused, `/tmp` included (see point 3); `~/` lines keep the rules of ADR 2026-12-04.
     A vault write grant may name a folder that does not exist yet; it is created empty in the staged copy.
2. **Copy-back.** Granted vault paths are staged writable in `vault/`. When the script exits **normally** (any exit code), Writer applies the differences inside the granted paths through its one write path. A run that **times out or is killed applies nothing**, and the answer says so. Writer refuses, and reports to the agent:
   - anything outside the granted paths;
   - protected and hidden paths: `.git`, `.obsidian`, `.writer`, `.agents/skills`, `.claude`, any hidden entry, any secret name (`code_files` rules), any symlink;
   - more than **200 files or 50 MiB** written in one run (nothing is applied past the cap: the whole copy-back is refused);
   - any file changed in the vault (by the user or anything else) since it was staged: a **conflict**, never overwritten.
     Applied writes are the agent's changes: they appear in the turn's Changes card with Undo. The tool's answer lists what was written, refused and conflicted.
3. **A private /tmp per run, in memory on Linux, gone when the run ends (maintainer, 2026-12-10).** Inside every run, `/tmp` (and `TMPDIR`) is private to that run, never the machine's shared `/tmp`, and nothing in it survives the run: a skill keeps state between runs in the vault (an approved `rw` path), not in `/tmp`. Linux cannot give one folder all of in-memory, a hard size limit and persistence across runs (bubblewrap cannot seed a sized tmpfs from outside), so persistence was dropped.
   - **Linux (bubblewrap):** `--size 268435456 --tmpfs /tmp` (256 MiB, in memory, isolated, released when the sandbox exits). Where the bubblewrap in use does not accept `--size` (probed once per session), a plain `--tmpfs /tmp` and the run's `RLIMIT_FSIZE`; the spec says the total is then unbounded within the user's memory limits.
   - **Linux (Landlock only) and macOS:** `TMPDIR` and the temp variables point at `<run folder>/tmp`, mode 0700; the real `/tmp`, `/private/tmp` and `/private/var/tmp` stay unreadable and unwritable (the literal path `/tmp` fails there: the guidance tells the agent to use `$TMPDIR` or `tempfile`). It is deleted with the run folder when the run ends; it counts toward the run folder's existing limits.
   - **Deleted after a restart, guaranteed by Writer:** run folders are made under a folder stamped with the boot (Linux `/proc/sys/kernel/random/boot_id`, macOS `kern.boottime`); at startup Writer deletes run folders from an earlier boot, so a crash never leaves a script's files behind.
   - No grant and no card row: nothing outside the run can read or write it; the real `/tmp` cannot be granted.
   - **Note 2026-12-17:** for a run of a chat this point is superseded by [Give each chat one temp folder, shared by its Python and skill runs and the agent, cleared when the chat or Writer closes](2026-12-17-give-each-chat-one-temp-folder-shared-by-its-python-and-skill-runs-and-the-agent-cleared-when-the-chat-or-writer-closes.md): the chat's temp folder is the run's `TMPDIR` (bound at `/tmp` too under bubblewrap) and lasts until the chat closes. A run of no chat and a staged root keep this point.
     3b. **The vault is a copy-on-write layer; only approved paths persist (maintainer, 2026-12-10).** The read-only copy into `vault/` (capped at 500 files and 32 MiB per run, `pysandbox::Limits::stage_files`/`stage_bytes`) is replaced. A run that names vault paths (a file, a folder, or the whole vault as `/` or `.`) sees them at `vault/<path>` **writable, copy-on-write**: the script may read and change any of them, with no file or size limit and no per-run copy of the data. Its changes land in a private layer, never in the vault.
   - **Linux (bubblewrap):** an overlay (`--overlay-src <real path> --overlay <upper> <work> vault/<path>`), the upper and work folders in the run folder. **macOS (APFS):** a `clonefile` of each named path into the run folder (blocks shared until written). Protected and hidden entries (`.git`, `.obsidian`, `.writer`, `.agents/skills`, `.claude`, hidden entries, secret names per `code_files`) are never in the layer: masked over the overlay (bubblewrap) or not cloned (macOS). Links are never followed out of the vault.
   - **Fallback** where neither exists (Landlock without bubblewrap, a bubblewrap or kernel without overlay support, a vault not on APFS): read paths are a read-only mount (bubblewrap `--ro-bind`, macOS profile read rule, Landlock read rule; a mount that would expose a protected or hidden entry needs a backend that can hide it, else it is refused with its reason), and only `rw` paths are staged writable copies.
   - **After the run** Writer compares the layer with the vault as it was when the run started. Changes inside the approved `rw` paths go through copy-back (point 2: caps, refusals, conflict check, Changes card with Undo). **Every other change is discarded.** The tool's answer lists what was applied, what was discarded (path and reason: "not approved for writing", protected, conflict, cap) and tells the agent that only approved paths persist and that it must ask the user to approve a write path to keep a change elsewhere. The guidance the agent reads says the same before it runs anything.
   - **Approval binds paths, not contents:** a `run_python` one-shot ticket and a chat allowance are keyed on the real paths and modes, no longer on the contents of the files staged (skills already were, ADR 2026-12-08). A file edited between approval and run is read as it is at run time. The card names the write paths as the only paths whose changes persist.

4. **Visible on every approval.**
   - The `run_python` card and the skill run card show a distinct **"Writes to the vault"** section, each path with what it allows, with the same weight as the secrets section, never a quiet line. The Read-only / Read and write picker applies: the user can only make a row stricter.
   - Every native dialog of a durable approval names the vault write paths: a skill's remembered (project) approval and "Allow for this chat", for `run_python` and for skills, on both routes.
   - Settings > Agent > Skills "Allowed to run" and the chat allowance line show the write paths.
5. **Keyed on the write set.** The write grants, with the modes the user chose, are part of what every approval is keyed on: the one-shot ticket, the chat allowance and the skill's remembered record. An approval without write, or with a narrower set, never covers a run that asks to write more; it asks again.

### Non-goals

- Writing anywhere else: home folders keep ADR 2026-12-04's write list.
- Live writes during the run.
- Writing protected or configuration folders of the vault.
- An "Always allow" for a `run_python` run that uses secrets (still refused).
- Merging conflicts: a conflict is reported, the user's file is kept.

### Consequences

- Good: skills can produce notes and reports, and the user sees and can undo every write in the Changes card.
- Good: one write path; protected folders and concurrent edits are enforced by Writer, not by the sandbox profile.
- Bad: a script approved to write a folder can rewrite or delete any file in it (inside the caps). The guard is the card naming the folder, the native dialog, the caps and Undo.
- Good: `/tmp` is private to one run and gone when it ends, so a script cannot exchange data through it with other runs, skills, chats or processes, and cannot fill a shared tmpfs.
- Bad: nothing in `/tmp` survives between runs; a skill that needs state across runs keeps it in an approved vault path.
- Bad: copy-back costs a staging copy and a comparison per run of the written paths only; the caps bound it.
- Good: a skill can read and scratch over the whole vault (a review over `Management/`) with no copy of the data and no file limit; scripts that write temporary files beside notes do not fail.
- Good: the agent is told exactly which changes persisted and which were discarded.
- Bad: a run approved once reads the files as they are at run time, not as they were when the card was shown; the card names paths, not contents.
- Bad: on macOS a clone costs one metadata entry per file per run, so a run over a very large vault pays for that; on Linux without bubblewrap overlay support, reads fall back to a read-only mount and a mount that would expose a protected or hidden entry is refused (Landlock cannot hide).
- Bad: a discarded change is lost; the agent must ask for a write grant and run again.
- Neutral: approvals recorded before this change carry no write set, so they never cover a run that writes; such a skill asks once.

## Implementation Plan

- **Affected paths:**
  - grammar and resolution: `apps/desktop/src-tauri/src/pysandbox/` (grants, resolver; the per-run private `/tmp` per backend and the boot-stamped run-folder sweep), `features/python/` (the `files=` parameter), `features/skills/rust/` (`metadata.writer-files`);
  - staging and copy-back: the run's staging code (`stage`), a new copy-back step beside it, applying through the vault's one write path (`vault_ops.rs` / the fs write path, never a new writer), the `code_files` rules for protected and secret names;
  - Changes card: `agent/changes.rs` and its watcher attribution (as `command_windows.rs` does for `Bash`);
  - approvals: the ticket digest, the chat allowance (`agent/runner.rs` `chat_allows`), the skill record (`features/skills/rust/run_allow.rs`, keychain `skill_runs`), each carrying the write set;
  - cards and dialogs: `features/agent/web/components/secret-run-card.tsx`, `features/skills/web/components/skill-cards.tsx`, `src/components/folder-grants.tsx`, `secret_confirm.rs`; texts in one shared file read by Rust and TypeScript (like `shared/skill-allow-notes.json`);
  - guidance: the `writer-python` and `writer-skills` texts the agent reads (bump `BUNDLE_VERSION` and its fingerprint);
  - specs: both specs above; `TODOS.md`.
- **Patterns to follow:** the home-folder grant pipeline of ADR 2026-12-04 (resolve at card time and again before the run; approve the real path and mode); the `writer-cards` contract; one shared text source pinned for both languages.
- **Patterns to avoid:** a writable bind of the real vault; a second vault writer; applying anything after a timeout; a durable approval that a webview can create without the native dialog; an approval that covers a wider write set than it named.

## Verification

- [ ] Grammar: vault `rw` lines parse; `..`, every absolute path (`/tmp` included), protected, hidden and secret names, and links out are refused.
- [ ] Private `/tmp`: a run writes `$TMPDIR/x` (and, under bubblewrap, `/tmp/x`); the next run does not see it; another run never sees it; the machine's `/tmp` is neither read nor written; under bubblewrap with `--size` a write past 256 MiB fails with a disk-full error (real-sandbox tests skip without a sandbox or `python3`).
- [ ] A run folder from an earlier boot (faked boot id or boot time) is deleted at startup.
- [ ] Granted vault paths are staged writable; a missing granted folder is created empty in the copy.
- [ ] Copy-on-write: a run over the whole vault (more than 500 files and 32 MiB) can modify, create and delete anywhere in its layer; after it, only changes inside approved `rw` paths reach the vault and every other change is discarded and listed with its reason in the answer; the vault is never written during the run.
- [ ] Protected and hidden entries are absent from the layer (overlay masks, macOS clone skips them); a link out of the vault is not followed.
- [ ] Fallback: with no overlay (bubblewrap without it, Landlock only) or a non-APFS vault, reads are a read-only mount, only `rw` paths are writable, and a mount that would expose a protected or hidden entry on Landlock-only is refused with its reason.
- [ ] The guidance and the tool answer tell the agent that only approved paths persist.
- [ ] A `run_python` ticket is keyed on paths and modes: editing a read file after approval does not invalidate it, and the run reads the edited file.
- [ ] Copy-back applies creates, modifies and deletes only inside the grants, through the one write path.
- [ ] Copy-back refuses protected paths, paths outside the grants and runs over 200 files or 50 MiB, and reports them.
- [ ] A file edited in the vault during the run is reported as a conflict and not overwritten.
- [ ] A timed-out or killed run applies nothing and says so.
- [ ] Applied writes appear in the turn's Changes card with Undo.
- [ ] A ticket, a chat allowance and a skill's remembered approval without write (or with a narrower set) do not cover a run that writes more: a card opens.
- [ ] The cards show "Writes to the vault"; the native dialogs name the paths; Settings and the allowance line list them.
- [ ] The MCP and shell routes behave the same.

## More Information

- 2026-12-17: point 3 is superseded for a run of a chat by [ADR 2026-12-17](2026-12-17-give-each-chat-one-temp-folder-shared-by-its-python-and-skill-runs-and-the-agent-cleared-when-the-chat-or-writer-closes.md) (one temp folder per chat).
- 2026-12-11: the approval half (points 1, 3b "only approved paths persist", 4 and 5) is replaced by [Let Python runs and skill scripts change the whole vault through copy-on-write](2026-12-11-let-scripts-change-the-whole-vault-through-copy-on-write-without-approval.md): the whole vault, from its root, every change applied without approval; copy-back, /tmp, the layer and the fallback stand.
