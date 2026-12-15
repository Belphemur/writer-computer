---
status: proposed
date: 2026-12-12
decision-makers: Writer maintainers
---

# Stage a skill's scripts/ folder in the sandbox, and align the skill-write call limit with the per-file disk limit

Builds on:

- [Manage vault and project skills in a Skills feature under Agent](2026-12-02-manage-vault-and-project-skills-in-a-skills-feature-under-agent.md): storage, the one validator, the write tools and their cards. This ADR amends that decision's execution model only: a skill script no longer runs as a single isolated file.
- [Run the agent's Python in a sandbox through Writer's MCP server](2026-11-30-run-agent-python-in-a-sandbox-through-writers-mcp-server.md): the sandbox a skill run executes in.
- [Trust a skill with secrets or home folders from its first approved run until its files change](2026-12-08-trust-a-skill-with-secrets-or-home-folders-from-its-first-approved-run-until-its-files-change.md): "Always allow" bound to a hash of SKILL.md plus every file under scripts/. That hash already covers sibling modules; this ADR makes execution match it.

## Context and Problem Statement

A skill's script can hold at most what one skill_create / skill_update call can carry, and at run time it executes alone. The caps disagree:

| Limit                                             | Value                                 | Where                                                                                             |
| ------------------------------------------------- | ------------------------------------- | ------------------------------------------------------------------------------------------------- |
| Per call, agent to app (JSON over the CLI socket) | 64 KiB, all commands, both directions | src-tauri/src/ipc/protocol.rs (MAX_MESSAGE_BYTES, pinned by apps/desktop/shared/ipc-vectors.json) |
| Per file on disk                                  | 256 KiB/file, 1 MiB total, 40 files   | src-tauri/src/skills_store.rs (MAX_FILE_BYTES, MAX_TOTAL_BYTES)                                   |
| Script at run time                                | 256 KiB                               | src-tauri/src/skills_run.rs (MAX_SCRIPT_BYTES)                                                    |
| SKILL.md itself                                   | 64 KiB                                | src-tauri/src/skills_spec.rs (MAX_SKILL_FILE_BYTES)                                               |

So a person can hand-write a 200 KiB script on disk, but the agent can never create one: skill_update replaces a file whole, and one call cannot carry it. Worse, splitting into modules does not run: the sandbox writes only the entry script's text to its work dir (pysandbox/run.rs, work/script.py) and hides .agents/skills from vault mounts (pysandbox/stage.rs), so importing a sibling file fails in the sandbox even for hand-written skills.

This happened live on 2026-12-12, in the "SiloServer Unraid Docker Setup" chat (Projects/Personal/.chats/2026-12-11-0219-...md in the maintainer's vault), while building the silo-api-setup skill:

- a 24 KB script update was refused (repeated alone: same refusal);
- the agent split the script into silo_client.py, arr_setup.py and a slim run.py; all offline tests passed, then skill_run failed live because sibling modules are not staged;
- concatenating back to one file (compacting blank lines and docstrings) still measured 22.9 KB and was refused;
- the final workaround was two self-contained entrypoints under the observed route threshold (13.3 KB passed, 15.2 KB refused on the OpenCode route), leaving a duplicated SiloClient in both run.py and arr.py and two 132-byte "superseded" stub files in scripts/.

## Decision Drivers

- The card is the security model. A skill write or run is approved by the user on a card. A payload the user cannot meaningfully read (a 1 MiB blob) weakens that approval; a payload split into named modules is more reviewable, not less.
- One source of truth per limit. Today four constants in four modules disagree, and the guidance text hardcodes "64 KiB" in several places. The per-call limit must be one constant in the skills layer, enforced identically on every route (CLI socket, MCP server, Claude plugin, OpenCode plugin/Code Mode).
- Execution must match trust. "Always allow" is already bound to a hash over SKILL.md and all of scripts/ (skills_run::covered_files, fail-closed past 200 files / 4 MiB, links refused). Staging must execute exactly those bytes: one read, shared by the card, the hash and the run.
- Do not raise limits for every command to fix one. The 64 KiB socket cap is the protocol for all CLI-to-app commands, pinned by vectors both ends read. Raising it to 1 MiB for skills' sake exposes every command (and every response) to that size.
- Guidance is code. The agent learns the limits from tool descriptions (features/skills/rust/cli.rs), the managed writer-skills skill, and the specs. They must state the same numbers the code enforces.

## Considered Options

- Hybrid (chosen): stage the whole scripts/ folder into the sandbox run (below), and raise the per-call skill-write limit to the existing per-file disk limit, 256 KiB, from one skills-layer constant. Skill total stays 1 MiB; SKILL.md stays 64 KiB.
- Bigger limit only (1 MiB single file/call): rejected. It must raise the protocol constant for every command (or engineer per-command caps in a read-line-first protocol), and coherently raise the store and run caps too, or a 1 MiB file is refused downstream anyway. It also asks the user to approve up to 1 MiB of unreadable agent code on a card.
- Modules only, 64 KiB/call unchanged: rejected as a whole decision (kept as the staging half of the hybrid). Staging alone fixes hand-written multi-file skills, but a single legitimate module over the effective per-call cap still cannot be created or updated by the agent, while the disk happily holds it.
- Chunked appends to one file: rejected. It keeps 64 KiB transport but adds partial-file states, per-chunk cards and a new write grammar: complexity to preserve a monolith shape that modules serve better.

## Decision Outcome

Chosen: stage scripts/ in the sandbox, and align the per-call skill-write limit to 256 KiB from one constant.

### 1. Staging a skill run

When skill_run runs scripts/entry.py:

- The app reads the skill's covered files once: SKILL.md plus every plain file under scripts/, via the existing fail-closed walk (skills_run::covered_files: name order, no symlink anywhere in the tree, None past 200 files or 4 MiB). The entry script's text, the run card and the trust hash all come from that one read; nothing is re-read between approval and execution.
- The whole scripts/ tree is staged into the run's work dir, preserving paths relative to scripts/, and the staged entry file itself is executed (not a renamed copy). Imports therefore resolve by Python's own rule: the entry's folder is on sys.path, so a flat sibling (import silo_client) works, and a nested entry imports its own folder's siblings. No custom sys.path manipulation.
- A skill whose covered read fails (link in the tree, too many files/bytes, unreadable file) is refused before any card, with the existing fail-closed message shape. Nothing is staged partially.
- Only scripts/ is staged. references/ and assets/ never enter the sandbox, and vault mounts keep hiding .agents/skills exactly as today: staging is the one deliberate exception, and it carries the app-read bytes, not a path into the vault.
- The run card lists every staged file (path and bytes) and shows the full text of the entry script and of every other staged .py module: those files execute, so the user sees what runs. Non-Python staged files are listed by name and size. "Always allow" stays bound to the existing content_hash over the same bytes; no trust change.
- run_python recognition of a skill's script by its entry text (same-text and by-reference, skills_run::recognise), the shell gate, secrets-by-name and network declarations are unchanged. A thin entry that imports modules is still recognised by its entry text.

### 2. One per-call limit, enforced in the skills layer

- One new constant beside the existing ones in src-tauri/src/skills_store.rs: MAX_WRITE_CALL_BYTES = 256 * 1024, next to MAX_FILE_BYTES (256 KiB) and MAX_TOTAL_BYTES (1 MiB), which do not change. MAX_SKILL_FILE_BYTES (64 KiB for SKILL.md) does not change either.
- Measured as the sum of the UTF-8 lengths of the texts the call carries: body and description when present, plus every files value. name, place, secrets, paths and tool selectors are not counted (small, separately validated). The check lives where the store already checks files (the plan_create / plan_update path, so every route refuses identically, before any card), and its refusal names both numbers and the remedy: this call is N bytes over the 256 KiB one-call limit; split into several files or several skill_update calls (files a call leaves out stay).
- Transport: raise ipc::protocol::MAX_MESSAGE_BYTES from 64 KiB to 512 KiB (enough for a 256 KiB semantic payload plus JSON escaping of quotes, backslashes and newlines, plus the envelope) and update apps/desktop/shared/ipc-vectors.json (both ends pin it; the ipc tests assert it). Responses use the same constant; skill outcomes are small, and no other command's handler changes. The CLI-side mapping of a too-large refusal (features/skills/rust/cli.rs, from_app) stops hardcoding "64 KiB" and states the one skills limit instead.
- Route-cap trace (first implementation step): before raising anything, reproduce the Silo refusal on each route (a skill_update carrying a ~100 KiB single file, and the observed ~15 KiB boundary) and record where each refusal is generated and its exact text, in a table in SPECs/agent-skills-spec.md. If a cap is Writer's code, raise it to carry the 256 KiB semantic limit. If a cap is upstream (for example the OpenCode Code Mode runtime, not in this repo), Writer cannot raise it: the table records the measured cap, the refusal the agent sees must still be actionable, and the guidance tells the agent to split into modules (now runnable) on that route. Do not route around a backend cap through the shell: the skill tools stay card-approved on every route.

### 3. Guidance and docs, from the same numbers

- Tool descriptions in features/skills/rust/cli.rs and the managed skill features/skills/skills/writer-skills/SKILL.md state the new limit and the module rule: a script may import sibling files from its own scripts/ folder; each file is at most 256 KiB, one call carries at most 256 KiB of text, a skill holds at most 1 MiB. Where the code builds these strings, interpolate the constant instead of a literal, so the text cannot drift from the enforcement; where a literal remains, a test pins it.
- SPECs/agent-skills-spec.md: the storage/run sections gain the staging rule, the one-call limit and the route table. SPECs/agent-python-sandbox-spec.md: a skill run stages scripts/ (one paragraph at the seam, no copy of the rule). One line in CHANGELOG.md.
- Code comments at the seams cite this ADR by filename (repo convention, the date-slug).

### Consequences

- Good, because a skill like silo-api-setup is written as its author intended: one SiloClient module imported by thin entrypoints; no duplicated client, no superseded stubs, no compaction of blank lines to fit a transport.
- Good, because hand-written multi-file skills, broken in the sandbox today regardless of who wrote them, run as written, with Python's own import rules.
- Good, because the card now shows everything that executes, and "Always allow" (already bound to the whole scripts/ hash) finally describes the run that actually happens.
- Good, because one call can now carry exactly one maximum-size file: the agent/disk mismatch is gone without a 1 MiB protocol.
- Bad, because staging widens what enters the sandbox from a skill folder: every plain file under scripts/ (the covered walk already bounds and hashes them; a link anywhere still fails closed). The entry script can now read its sibling data files: intended, and covered by the same approval.
- Bad, because the run card grows: it lists the staged tree. A skill with many modules shows many texts; that is the honest price of executing them, and the hash already required reviewing the folder as a whole.
- Bad, because a sibling named like a stdlib or site-packages module (json.py) shadows it for that run. That is Python's script-directory rule and the skill author's choice; the card shows the file exists.
- Neutral, because the socket cap rises for all commands (64 KiB to 512 KiB, still token-authenticated and locally bounded). A pathological all-control-character file can still expand past 512 KiB when JSON-escaped and be refused at transport; the refusal message says the call is too large, and such a file is not a realistic skill script.
- Neutral, because a legitimately monolithic generated/vendored file over 256 KiB is still impossible for the agent to write in one file. Splitting it, or the user placing it on disk by hand (the 256 KiB/file cap applies there too), remains the path; revisit only if that case recurs.

## Implementation Plan

- Affected paths:
  - apps/desktop/src-tauri/src/skills_run.rs: one-read helper returning the covered files of a run (entry validated as today: plain path under scripts/, Python, no symlink, MAX_SCRIPT_BYTES on the entry); reuse covered_files/walk, do not write a second walk.
  - apps/desktop/src-tauri/src/skills_store.rs: MAX_WRITE_CALL_BYTES and its check in the plan path shared by create and update; refusal text with both numbers.
  - apps/desktop/src-tauri/src/pysandbox/run.rs and pysandbox/stage.rs: Request gains the staged scripts (relative paths + bytes, entry included); the run writes the tree under the work dir preserving scripts/-relative paths, refuses any staged path that is not plain (defence in depth: no .., no absolute, no backslash), and executes the staged entry file. app_run.rs passes the field through unchanged for run_python calls (empty for them).
  - apps/desktop/features/skills/rust/write.rs: build the run request from the one covered read; card rows list every staged file and show entry + .py module texts. features/skills/rust/ipc.rs: approved-run path carries the same staged bytes; the ticket/digest flow is unchanged (the hash still binds the approval). Update the stale ipc.rs comment that says the socket carries 64 KiB.
  - apps/desktop/src-tauri/src/ipc/protocol.rs + apps/desktop/shared/ipc-vectors.json: MAX_MESSAGE_BYTES 512 KiB.
  - apps/desktop/features/skills/rust/cli.rs: guidance literals replaced by the constant where built as text; from_app too-large mapping reworded. features/skills/skills/writer-skills/SKILL.md: new numbers and the module rule.
  - Specs/docs: SPECs/agent-skills-spec.md, SPECs/agent-python-sandbox-spec.md, CHANGELOG.md, this ADR's index row in docs/decisions/README.md.
- Dependencies: none. No new crates, no new npm packages, no settings keys.
- Patterns to follow: the one-read/covered-bytes discipline of skills_run::covered_files (what the card shows is what is hashed is what runs); skills_store as the one write path every route funnels through; fail-closed on links and unreadable trees exactly as the covered walk does today; pysandbox/stage.rs plain-path discipline for staged writes.
- Patterns to avoid: a second folder walk or a second size constant; staging by path into the vault (never mount .agents/skills: copy the app-read bytes); raising MAX_TOTAL_BYTES, MAX_FILE_BYTES or the SKILL.md cap while we are here; per-route limit checks (the check lives in the store, once).
- Configuration: none.
- Migration steps: none for existing skills: staging is additive (a single-file skill stages a one-file tree and runs as today). The silo-api-setup skill in the maintainer's vault is the acceptance case: after this lands, its duplicated client can be collapsed into scripts/silo_client.py imported by both entrypoints, and the stub files deleted, in a follow-up chat (not part of this change).

### Verification

- [ ] Route trace recorded in SPECs/agent-skills-spec.md: per route (CLI socket, writer mcp, Claude plugin, OpenCode plugin/Code Mode) the measured cap for a single-file skill_update, where a refusal is generated, and its text; reproduced before the raise, re-measured after.
- [ ] cargo test in apps/desktop/src-tauri/src: a skill script importing a sibling passes through the real sandbox path (pysandbox tests or skills ipc tests with the fake engine asserting staged paths); a nested entry imports its own folder's sibling; a symlink anywhere under scripts/ refuses the run and stages nothing; a staged path with .. is refused by the sandbox writer even if constructed directly.
- [ ] cargo test: one call carrying 256 KiB of file text is planned accepted; 256 KiB + 1 byte refused with both numbers in the message; the same refusal arrives identically via the store plan path used by every route; create and update both covered.
- [ ] cargo test ipc: shared/ipc-vectors.json maxMessageBytes equals the new constant; a request line at the new cap parses, one byte over is refused as today.
- [ ] The run card for a two-module skill lists both files and shows both texts (skills feature tests); changing a sibling module (not the entry) invalidates "Always allow" exactly as changing the entry does (existing manifest/hash tests still green).
- [ ] vp check and vp test in apps/desktop pass; guidance tests pin the stated numbers to the constant (no "64 KiB" claim for skill writes remains; grep the skills feature, cli descriptions and writer-skills SKILL.md).
- [ ] Manual (real app, lead): in the Silo vault, collapse silo-api-setup to a shared silo_client.py via skill_update, run both entrypoints via skill_run dry-run and live, second run idempotent: the acceptance case from the Silo chat.
- [ ] node scripts/check-adr.cjs --dir docs/decisions passes; index row present.

## Pros and Cons of the Options

### Hybrid (chosen)

- Good, because modules run in the sandbox (fixes hand-written and agent-written multi-file skills) and one maximum-size file fits one call (fixes the transport/disk mismatch), with the skill total and SKILL.md caps unchanged.
- Bad, because it touches the sandbox staging path and the run card: the two most security-sensitive surfaces in the skills feature, and the route trace may surface an upstream cap Writer cannot raise.

### Bigger limit only (1 MiB)

- Good, because it is conceptually one number and needs no sandbox staging.
- Bad, because the number is not skills-local: the socket protocol is shared, pinned by vectors, and symmetric for responses; the store/run caps must rise coherently too; and the user must approve up to 1 MiB of code per card.

### Modules only (64 KiB/call unchanged)

- Good, because it changes no transport and matches the multi-call choreography already documented.
- Bad, because a single module over the effective per-call cap still cannot be agent-written, and on the OpenCode route the effective cap measured in the Silo chat (~15 KiB) makes that a small-script ceiling, not an edge case.

### Chunked appends

- Good, because transport stays at 64 KiB.
- Bad, because it adds a partial-file write grammar and per-chunk cards to preserve monoliths: more mechanism than the module staging it avoids.

## More Information

- Evidence: the Silo chat above (lines 1092-1118 for the incident; the live-result summary at line 1152), and the resulting silo-api-setup skill in the maintainer's vault (run.py and arr.py each carrying a SiloClient copy; silo_client.py/arr_setup.py as superseded stubs).
- The 64 KiB socket cap and skill-write guidance were introduced together; features/skills/rust/cli.rs ("a call is at most 64 KiB in all") and writer-skills SKILL.md are every place the number is taught.
- Revisit if: a route cap upstream (OpenCode Code Mode) measurably blocks single modules that agents legitimately need whole, despite module splitting: then a chunked transfer for that route returns to the table. Or if staged-tree cards prove too large to review in practice, revisit showing module texts collapsed by default (the list and hash stay).
- Review round (2026-12-12, Qodo on the PR): the socket cap is 1 MiB, not 512 KiB (the CLI forwards `files` double-escaped; see spec); the per-call count is files only, so one maximum-size file fits a create call too; staged files are filtered (hidden/secret-named/non-text refused before the card, `__pycache__` skipped); a home grant rooted at `~/scripts` is refused for a staged run rather than silently shadowed by the staged tree; the CLI `too large` mapping is per command (a run tells the agent to reduce arguments/files, a write to split files).
- Implementation note (2026-12-12): a staged run executes with -E -s where a plain run uses -I. Python 3.14's -I includes safe-path, which removes the script's folder from sys.path, so the ADR's "no custom sys.path manipulation" holds only with the isolated-but-not-safe-path flags; PYTHON* env and user site stay off. The route trace (in SPECs/agent-skills-spec.md) found Writer's own caps all on the socket line, and the OpenCode-route refusal generated upstream of Writer's code (PLUGIN_CALL_UNMATCHED after the plugin-call match wait), which Writer cannot raise.

## Addendum (2026-12-15, decided in auto mode, review): a skill run reads its whole skill folder

**Trigger.** The maintainer, 2026-12-15, with a screenshot of a Writer chat: "Seems the skill can't find its file in the python sandbox", "fix". The vault skill `gemini-misnomers` keeps its tables under `references/`. Its script ended with "tables not found: pass files=.agents/skills/gemini-misnomers/references". On 2026-12-11 the same run worked with `files=.agents/skills/gemini-misnomers/references`. Since then:

- `files=` lists folders of the home folder only: the vault is the run's copy-on-write view from its root (ADR 2026-12-11), and that view hides `.agents/skills`;
- a skill run stages `scripts/` only (point 1 above: "references/ and assets/ never enter the sandbox").

So nothing a skill keeps outside `scripts/` can be reached by its own script, and the agent's only way out was to move data under `scripts/`.

**Decision.** This replaces the sentence "Only scripts/ is staged. references/ and assets/ never enter the sandbox" of point 1. The maintainer asked for the fix; how it is done was decided in auto mode.

1. **A skill run stages the skill's whole folder, read-only**, with its layout kept: `SKILL.md`, `scripts/` and every other folder of the skill (`references/`, `assets/`, any other name). The entry runs from its place in that tree, so `Path(__file__).parent.parent / "references"` is the skill's `references/`. Imports resolve as point 1 says.
2. **The same tree is also what the run sees at the skill's own vault path** (`.agents/skills/<name>/`, or the project's or `.claude/skills` place the skill was resolved from), read-only, so a script or a SKILL.md that names that path keeps working. Only the running skill's folder: every other skill, and the rest of what the vault view hides, stays hidden. If one platform's sandbox cannot make that exception without weakening what it hides, the skill-relative tree of 1 is the whole fix there, and it is recorded.
3. **What is staged outside `scripts/`.** Plain files only, by the same fail-closed walk and its caps (no link anywhere in the tree, the file and byte limits, nothing partial). A hidden or secret-named file is refused before the card, as under `scripts/`. A binary file is allowed outside `scripts/` (an asset is data, not code); under `scripts/` the rule is unchanged.
4. **The card** lists the files outside `scripts/` by path and size, collapsed, and shows no text of them. The text shown stays the entry and the staged `.py` modules.
5. **Trust is unchanged.** "Always allow" stays bound to the hash of `SKILL.md` and `scripts/`. Data under `references/` or `assets/` is not in it: a table a skill is meant to grow would otherwise ask again at every run. The bytes staged are still the bytes of the one read made before the card.
6. **Read-only.** A write to the staged tree or to the skill's vault path does not reach the vault, as today (`.agents/skills` is protected in copy-back). When a run tried one, its result says so in one line, so a script that updates its own tables does not look like it worked.

**Open, for the maintainer.** Should a skill's script be able to change its own `references/` (the screenshot shows a `check-add` command that seems to add to the tables)? That would let agent-run code write under `.agents/skills`, which copy-back refuses today. Not decided alone.

**Verification.**

- [ ] A skill whose script reads `../references/table.md` relative to itself, and one that reads `.agents/skills/<name>/references/table.md` from the vault root, both find it; another skill's folder is not readable from either.
- [ ] A link, a hidden or a secret-named file anywhere in the skill refuses the run before the card; a binary file under `assets/` is staged; under `scripts/` it is still refused.
- [ ] The card lists the files outside `scripts/` by path and size; the hash and "Always allow" do not change when only `references/` changes.
- [ ] A write to the staged tree or the skill's vault path changes nothing in the vault, and the result says so.
- [ ] A plain `run_python` run, and a run recognised as a skill's script by its text, are unchanged unless they are skill runs.
