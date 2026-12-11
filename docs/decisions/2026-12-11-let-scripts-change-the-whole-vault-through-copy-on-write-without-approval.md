---
status: accepted
date: 2026-12-11
decision-makers: Writer maintainers
---

# Let Python runs and skill scripts change the whole vault through copy-on-write, starting at the vault root, and ask only for what is outside the vault

## Context and Problem Statement

The 2026-12-10 ADR ([Let a skill's script or a Python run write to the vault by copy-back](2026-12-10-let-a-skill-script-or-a-python-run-write-to-the-vault-by-copy-back-and-to-tmp.md)) gave scripts a copy-on-write view of the vault paths they name. Only the paths approved with ` rw` persist, and approval cards name every write path.

Two problems showed up the next day:

- **The script cannot find vault files.** An agent ran `cd <vault>/Management && python3 - <<'EOF'` with `open('Team Time Away.md')`. The shell gate rewrote the Python part into `writer run_python code=-`, which starts in the run's own folder and sees only the vault paths named in `files=`. The run failed with `FileNotFoundError`, and the agent fell back to its Edit tool.
- **The approvals guard the wrong thing.** The maintainer: "only for secret file / folder that are outside of the vault we need clear approval, clear visibility. For things inside the vault, the CoW system take care of everything, the agent can edit modify any file in the vault as it desires, no need for approval there." The agent's own Edit and Write tools already change vault notes, and every change is in the Changes card with Undo and in Git.

## Decision Drivers

- A script reads and writes vault files by the paths the agent sees, with no `files=` bookkeeping.
- Approval and visibility are for what leaves the vault's protection: home and other outside folders, secrets and network.
- Every vault change stays reversible: the Changes card with Undo, then Git.
- One write path (copy-back through `vault_ops`), and one layer (the 2026-12-10 copy-on-write layer).

## Considered Options

1. **Keep approving write paths** (the 2026-12-10 ADR): safe, but it asks for what Undo and Git already cover, and it does not fix the start folder.
2. **Writable by default, downgradable on the card**: a card for every vault run, even though nothing in it needs the user.
3. **The whole vault, copy-on-write, no approval; ask only for what is outside the vault** (chosen).

## Decision Outcome

Chosen option: 3, decided by the maintainer on 2026-12-11.

### The decision

1. **The whole vault, always.** Every `run_python` run and every skill script sees the whole vault through the copy-on-write layer of the 2026-12-10 ADR (point 3b: APFS `clonefile` on macOS, a bubblewrap overlay on Linux). The run does not have to name it. Protected and hidden entries stay out of the layer as today: `.git`, `.obsidian`, `.writer`, `.agents/skills`, `.claude`, every hidden entry, secret names (`code_files`) and links out of the vault.
2. **The script starts at the vault root.** The run's working directory is its copy of the vault root, whatever folder the agent's shell is in (a `cd` before `python3`, or a project chat's folder). Paths in a script are vault-relative (`open("Management/Team Time Away.md")`), the same paths the agent's tools use. The run folder's own entries (`tmp/`, the home links of ADR 2026-12-04) move out of the working directory, so they never collide with a vault folder. `HOME`, `TMPDIR` and the temp variables keep pointing at them.
   - The shell gate's note on a rewritten Python call says the script runs from the vault root. A `cd` into a vault folder before it is ignored: no `cwd=` parameter.
3. **Every change is applied, with no approval.** When the run ends by itself (any exit code), every change to the vault copy goes through copy-back (2026-12-10, point 2): creates, edits and deletes. The rules stay:
   - protected, hidden, secret-named and symlink paths are refused and reported;
   - more than 200 files or 50 MiB changed in one run applies nothing, and the answer says the run was too large;
   - a file changed in the vault since the run started (its size, modification time, change time or inode, then its hash) is a conflict and is never overwritten;
   - a timeout or a stopped run applies nothing.
   - Applied changes are the agent's changes: they show in the turn's Changes card with Undo. The answer lists what was written, refused and in conflict.
4. **No vault approval anywhere.**
   - The ` rw` grammar for vault paths goes, from `files=` and from `metadata.writer-files`. A vault line is no longer needed. It is accepted and ignored with a note, so old skills keep working.
   - The "Writes to the vault" sections leave the cards, native dialogs, Settings > Agent > Skills and the chat allowance line. The vault leaves every approval key: the one-shot ticket, the chat allowance and the skill's remembered record.
   - What still asks, unchanged:
     - `~/` and other outside-vault paths (ADR 2026-12-04);
     - secrets;
     - network (`online=true`).
   - An offline run that only uses the vault shows no card.
5. **Fallback unchanged.** On a machine with neither layer (Landlock without bubblewrap, a bubblewrap or kernel without overlays, a vault not on APFS), the 2026-12-10 fallback stays. Vault reads are read-only mounts of the paths a run names in `files=`, and writes still need a ` rw` line and its card. It still starts at the vault root. The guidance says so in one line.

6. **Follow-ups decided by the maintainer the same day, after review:**
   - **A card that can send data out says the whole vault.** The card of an online run or a run with secrets carries a clear row: "Reads your whole vault". The text is in one shared string read by Rust and TypeScript. The whole-vault fact is part of that run's approval key: the one-shot ticket and the chat allowance. An approval given without it never covers a run with it.
   - **A run nobody can undo applies nothing.** A run with no Changes record to write into sees the whole vault, but its changes are discarded. That covers `writer run_python` from a plain terminal, and an agent Writer did not start. The answer says to run it from Writer's agent to apply changes.
   - **Copy-back reads only the layer.**
     - The clone's root is checked to be the same directory, not a link, before the scan.
     - Every source file is opened with no link in any path component: a descriptor-relative walk, one `openat` with `O_NOFOLLOW` per component from the clone's root (the same on macOS and on every Linux kernel), and its size comes from that open file. The caps are judged on those sizes before any file is hashed, and each hash and read is bounded to the size that was accepted.
     - The clone is moved out of the run's writable folder before it is compared, so a process the script left behind cannot reach it by path. A write through a descriptor it opened before the move may still change the bytes; the hash taken from the open file and checked again before the bytes are read refuses a changed file.
   - **The layer is decided once per vault and run, by the engine.** It is injected where lines are read and cards are built, so the card, the lines kept and the run always agree. A vault the machine cannot clone, such as another volume, falls back to the 2026-12-10 ` rw` rules with their card, and the answer names the real cause.
   - **No project-wide approval for a run that can send the vault out.** Because of the whole-vault row, an online run on a machine with a layer is no longer covered by a project-wide "Always allow". At most it is allowed for the chat. Project grants made before this change stop applying to such runs. A skill's own "Always allow" follows the same rule: a skill that reads the whole vault and uses the network is allowed once or for the chat, never for the project, and a trust of its files from before this change does not cover it.
   - **A clone that fails during a run** (for example an iCloud file not downloaded), after the per-vault probe said the vault can be cloned, or a vault the run cannot look through for what it hides (an unreadable folder), makes that run read-only. The answer names the cause.
   - **Old `vault/...` paths:** a script that fails with `vault/` in its error gets a hint that scripts now start at the vault root.

### Non-goals

- Changing home-folder grants, secrets or network approval.
- Live writes during a run, or merging conflicts.
- A faster fallback.
- Honouring the shell's folder or a project's folder as the start folder.

### Consequences

- Good: a script uses the same vault-relative paths as the agent's tools, and can read and change any note with no `files=` line.
- Good: cards only appear for what can leave the vault or reach the network, so the user reads fewer, more meaningful cards.
- Bad: a buggy script can rewrite or delete up to 200 files or 50 MiB with no card. The guard is the cap, the conflict check, the Changes card's Undo and Git.
- Bad: an agent used to `cd folder && python3 x.py` must write the folder in the path. The note on the rewrite and the guidance teach it.
- Neutral: approvals recorded with a vault write set no longer match a key without it. Such a skill asks once more if it uses secrets or home folders.
- Bad: on a fallback machine the old `rw` rules still apply, so the agent reads two behaviours. The run's answer says which applies.

## Implementation Plan

- **Affected paths:**
  - `apps/desktop/src-tauri/src/pysandbox/`:
    - `grants.rs`: the vault ` rw` grammar becomes a no-op where the layer exists, and stays for the fallback;
    - `run.rs`: the whole vault is mounted by default, the working directory is the vault copy's root, the run's own entries move out of it, and every change is applied when a layer exists;
    - `layer.rs`, `stage.rs`, `writeback.rs`: whole-vault layer by default; the writable set is the whole vault minus the protected entries;
    - `policy.rs`: the working directory;
    - `landlock_sandbox.rs`: the fallback.
  - `apps/desktop/src-tauri/src/agent/shell_gate.rs`: the note of the Python rewrite says the script runs from the vault root. Update `shared/shell-gate-vectors.json`.
  - The approval keys: the `run_python` ticket digest, `agent/runner.rs` chat allowance, `features/skills/rust/run_allow.rs` and the keychain `skill_runs` record. The vault leaves the key; home paths, secrets and network stay.
  - The cards and dialogs:
    - `features/agent/web/components/secret-run-card.tsx`;
    - `features/skills/web/components/skill-cards.tsx`;
    - `src/components/folder-grants.tsx`;
    - `secret_confirm.rs`;
    - `chat-allowance-line.tsx`;
    - `skills-section.tsx`;
    - `shared/vault-write-copy.json`, emptied or removed with its readers;
    - `tests/vault-write-card.test.tsx`.
  - The guidance:
    - `features/python/skills/writer-python/SKILL.md` and the skills' `writer-skills` SKILL.md: vault-relative paths from the vault root, every change is applied, the caps, the fallback line;
    - bump `BUNDLE_VERSION` and its fingerprint.
  - Specs: `SPECs/agent-python-sandbox-spec.md` and `SPECs/agent-skills-spec.md`.
  - The 2026-12-10 ADR gets a dated line in "More Information" pointing here.
- **Patterns to follow:**
  - the one copy-back write path (`vault_ops`);
  - the `writer-cards` contract for the cards that remain;
  - one shared text source for Rust and TypeScript.
- **Patterns to avoid:**
  - a writable bind of the real vault;
  - a second vault writer;
  - applying anything after a timeout;
  - reading the agent's shell folder into the run.

## Verification

- [ ] The screenshot's case, written vault-relative (`open("Management/Team Time Away.md")`) in `python3 - <<'EOF'` after `cd <vault>/Management`: the file is read, the edit is applied, it shows in the Changes card with Undo, and no card asks first.
- [ ] A script's `os.getcwd()` is its vault copy's root; `os.listdir(".")` lists vault folders and none of the run's own entries; the protected and hidden entries are absent.
- [ ] An offline run with no `~/` line and no secret shows no card. A `~/` line, a secret or `online=true` still shows its card.
- [ ] A run that changes 201 files, or more than 50 MiB, applies nothing and says so. A delete is applied and undoable. A file edited mid-run is a conflict and is kept as it was.
- [ ] A write to `.obsidian/`, `.git/` or a secret-named file is refused and reported.
- [ ] A skill whose `metadata.writer-files` still has a vault ` rw` line runs, and the line is ignored with a note.
- [ ] On the fallback (a test backend without a layer), the 2026-12-10 rules still hold.
- [ ] `cargo test`, `cargo clippy --all-targets`, `cargo fmt --check`, `vp check`, `vp test` green; the Linux real-sandbox tests pass in CI.

## More Information

- Supersedes the approval half of the 2026-12-10 ADR (its points 1, 3b "only approved paths persist", 4 and 5). Its copy-back rules, private `/tmp`, layer and fallback stand.
- Related: ADR 2026-12-04 (home-folder grants), ADR 2026-12-02 (the shell gate).
