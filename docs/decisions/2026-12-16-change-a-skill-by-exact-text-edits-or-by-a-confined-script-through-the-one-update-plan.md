---
status: accepted
date: 2026-12-16
decision-makers: Writer maintainers
---

# Change a skill by exact text edits or by a confined script, through the one update plan

Refines [Manage vault and project skills in a skills feature under Agent](2026-12-02-manage-vault-and-project-skills-in-a-skills-feature-under-agent.md) (the `skill_update` tool) and builds on [Stage a skill's scripts folder in the sandbox and align the skill write limit](2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit.md). Spec: [`SPECs/agent-skills-spec.md`](../../SPECs/agent-skills-spec.md).

## Context and Problem Statement

`skill_update` (MCP tool and `writer skill_update`) replaces whole texts. It takes the full body of `SKILL.md` (`body`) and each changed file in full (`files`); only the front matter is patched field by field (`index/patch.rs`). The checked change is a `skills_store::Plan` built by `plan_update` from an `Update`; the user sees the resulting files on a review card, and the approved plan is staged, swapped and rolled back whole.

To change one sentence of a long skill, the agent retypes the skill. That costs tokens, can silently drop or reword parts it did not mean to touch, and meets the size limits: 64 KiB for `SKILL.md`, 256 KiB per call (`skills_store::MAX_WRITE_CALL_BYTES`), and 64 KiB for one socket line on the shell route.

The maintainer, 2026-12-16:

> "we need to provide for skill update mcp and cli the possibility to not doing a full replace of skill.md but line replacement or even better tell the LLM to give us python code to make the update it want to any part of the skill and only mount the skill folder for running the python code."
>
> "Let's build both phases together, approved"
>
> "Also text replace get disabled if python sandbox is available"
>
> "So basically only python and degrade to text replace"
>
> "to follow /engineering-philosophy for ADR and for the agent to be sure we use what we have for run_python and accept both script and inline code"
>
> "Could be a file in /tmp folder or anywhere else. As today no ?"

## Decision Drivers

- DRY > SOLID > KISS (`.agents/skills/engineering-philosophy/SKILL.md`), applied in that order:
  - **DRY.** One write path (`plan_update`, the review card, the staged swap), whatever produced the change. One Python run: the update run is `run_python`'s run (`pysandbox::run`: toolchain choice, layers, timeout, output caps, scrubbing, result text) with a narrower reach, not a second runner. One name per parameter across tools (`code`, `timeout` mean what they mean on `run_python`). One tree comparison, one path confinement, one visibility policy, one validator.
  - **SOLID.** A producer has one job, turning a request into an `Update`; it knows nothing of cards or disk writes. A new producer is one more implementation behind the same seam, not a branch in the write path. The skills feature reaches the sandbox through its core and a liveness check, never through the Python feature's internals.
  - **KISS.** No new abstraction beyond that seam; the gating is one fact (is the sandbox live) read in one place.
- One question per decision (`.agents/skills/writer-cards/SKILL.md`): a change to a skill is approved once, on the review card, in the call that asked.
- The person approves the result, the files as they will be, never the means.
- A skill's trust follows its files: a changed skill asks again on its next run (ADR 2026-12-08).
- Off must degrade: the script route needs the Python sandbox; without it the tool says what to use instead.
- No tool deletes a skill's file or switches a skill off (spec, "No tool deletes").

## Considered Options

- **A (chosen):** two new producers of the same update, `code` (Python run on a private copy of the skill folder) and `edits` (exact text replacement), both ending in `plan_update` and the one review card. Only one is offered at a time: `code` while the Python sandbox is live, `edits` when it is not.
- **A2:** offer both at once and let the agent choose (`edits` for a small change, `code` for a broad one). Rejected by the maintainer: one route to teach and to review, and the script covers every case the edits cover.
- **B:** replacement by line numbers. Rejected: line numbers shift between the agent's read and its write and models miscount them; the failure is a silent wrong edit. Exact text fails loudly when the file changed.
- **C:** a unified diff as the parameter. Rejected: models write malformed hunks, and a fuzzy apply is a silent wrong edit.
- **D:** let the script change the skill in place through the sandbox's copy-back. Rejected: a second write path for `SKILL.md` and `scripts/`, which the trust hash covers and the copy-back refuses on purpose (ADR 2026-12-12 addendum).
- **E:** `run_python` with the skill folder granted `rw`. Rejected: a general run with a second approval, the vault in reach, and no validation of the result.

## Decision Outcome

Chosen: **A**. `skill_update` gains two optional parameters, of which one is live at a time (section 3). Everything after the production of the new texts is unchanged.

### 1. `edits`: exact text replacement (the fallback, when the Python sandbox is not live)

1. **Shape.** A JSON array of `{ "file": "<path in the skill>", "old": "<text>", "new": "<text>", "all": true|false }`. `file` defaults to `SKILL.md`; `all` defaults to false. On the CLI it is `edits=<json>`, a `literal` parameter (as `property:set` reads JSON).
2. **Rule.** Edits apply in order, each to the text the earlier ones left. `old` must be non-empty and differ from `new`. Without `all`, `old` must occur exactly once; with `all`, at least once, and every occurrence is replaced. Matching is byte-exact: no trimming, no case folding, no fuzzy match.
3. **`SKILL.md`.** An edit applies to the body only. The front matter keeps its one route, the tool's own parameters (`description`, `secrets`, `paths`, `network`). An `old` that is found only in the front matter is an error that names the parameter to use.
4. **Other files.** Any text file `skill_update` may write today (`scripts/`, `references/`, `assets/`, the same path rules and `check_files`). The file must exist; a new file is still given whole in `files`.
5. **With the other parameters.** `edits` can come with `description`, `secrets`, `paths` and `network`. A file changed by `edits` cannot also be given in `body` or `files` in the same call: an error, nothing is planned.
6. **Errors say what to do.** Not found: the file changed or the text is not exact, read the file again. Found N times: give more surrounding text or set `all`. No edit is applied when one fails.
7. **Sizes.** The call limit counts the edits' texts. The resulting files meet the same limits as today, in the plan.

### 2. `code`: a confined Python run that produces the change (the route, when the Python sandbox is live)

1. **Shape.** One parameter, `code`: the Python source, declared exactly as `run_python`'s `code` (the same verbatim `ParamSpec`, `cli/registry.rs`), so it is given the same ways as today and no new input form exists:
   - inline, on every route (the MCP tool's `code`, `writer skill_update code='...'`);
   - on the shell route, `code=-` reads standard input, so a here-document or a file from anywhere works (`writer skill_update name=x code=- < /tmp/update.py`), and `code=@<vault file>` stands for a vault file's text (`cli/mod.rs`, `resolve_verbatim_inputs`).

   Writer never opens a path for the run itself: the text arrives through the parameter, as for `run_python`. Below, "the script" is that source. It is the only producer in its call: with `body`, `files` or `edits` it is an error. `description`, `secrets`, `paths` and `network` may come with it and are applied after it, by the usual patch. `timeout` is `run_python`'s (seconds, 1 to 300, default 30).

2. **Where it runs.** Through `run_python`'s own run (`pysandbox::run`, the same `Request`, `Context` and `Report`), with one difference in what the run is given: its root is a private copy of the skill folder made in the run's work folder: every file `skill_update` may read or write (the retained files of `skills_run`, `SKILL.md` included). The copy is the working directory and the only writable place besides the run's temp folder.
3. **What it cannot reach.** No vault, no `files=` mounts, no home folders, no secrets, no network, no dependency install (a PEP 723 block is refused, and the tool has no `dependencies` parameter). Standard library only. These are the existing request's fields left empty or off, plus the one new fact "the root is this staged tree, not the vault"; no policy is written twice. The real skill folder is never mounted.
4. **No question for the run.** The run reads and writes only its copy, so it changes nothing and can send nothing anywhere; the review card that follows is the one question. A run that fails, times out or changes nothing ends the call with its error output (capped as other runs) and no card.
5. **From the copy to the plan.** After the run Writer compares the copy with the skill as read (the one tree comparison of `pysandbox`, `tree_changes`) and builds an `Update` from it: a changed `SKILL.md` gives the new body, changed and new files give `files`.
   - A changed front matter is accepted only where the tool's parameters do not own the key: `name`, `metadata.writer-secrets`, `metadata.writer-files` and `metadata.writer-network` must be byte-identical, or the call is refused naming the parameter to use. Other keys go through the validator like any update.
   - A deleted file is not deleted (no tool deletes). The result lists it as left in place, so a rename by a script arrives as a new file and a kept old one, and the agent is told.
   - A file that is not text, a link, a path outside the allowed folders or over a limit refuses the whole change, as `plan_update` does.
6. **The card.** The existing review card, with the same diff. It says the change was made by a script and offers the script's source behind a disclosure. Approved, the plan is written in that call.
7. **Python off.** See section 3: `code` is not offered and is refused with a text that says to use `edits`. `body` and `files` never need Python.

### 3. One route at a time

- **Python sandbox live** (the `python` feature is on and its parent is live, `features::is_live`): `skill_update` offers `code` and not `edits`. A call with `edits` is refused before anything is planned, with a text that says to send `code`.
- **Python sandbox not live** (switched off, failed, or its parent off): `skill_update` offers `edits` and not `code`. A call with `code` is refused with a text that says to send `edits`.
- The parameters the agent is shown follow this: the tool list and the command's help carry only the live one (one command spec, the parameter marked with the liveness it needs, filtered where the list is served), and the tool summary names only that one. A feature switch takes effect for the next tool list; a call that names the other parameter after a switch gets the refusal above, which is also what keeps a stale list harmless.
- `body` and `files` (whole texts) stay in both states: a new file or a full rewrite needs neither.

### 4. Both

- `Update` and `plan_update` stay the one entry to a change; `edits` and `code` are resolved to an `Update` before it, in one module per producer, Tauri-free.
- Trust is unchanged: the files changed, so the skill's hash changes and its next run asks as after any update.
- The tool stays `agent_only` and `approves_in_app`; every route (Claude's in-process server, OpenCode's tools, the chat's shell) gets both parameters from the one command spec.
- The bundled `writer-skills` skill teaches, without naming a state the agent cannot see: use the partial-change parameter the tool offers (`code` when it is there, else `edits`), whole texts for a new file or a rewrite. `BUNDLE_VERSION` is bumped.

### Non-goals

- Deleting or renaming a skill's files by a tool.
- `edits` or `code` on `skill_create`.
- Regular expressions or fuzzy matching in `edits`.
- Third-party packages, network or secrets in an update script.
- Editing `.claude/skills` or a skill reached through a link (unchanged: refused).

### Consequences

- Good: a change costs a small call, and what the agent did not touch cannot change by accident.
- Good: a broad change is one call and one card, with the result shown.
- Good: one partial-change route at a time to teach, test in the real app and review.
- Bad: with Python on, a one-word fix is a script and a sandbox start (a second or so) instead of a text edit. Accepted by the maintainer.
- Good: one write path, one validator, one card, one trust rule.
- Bad: agent code runs before the user's answer. It is confined to a copy with no network and no secrets, and bounded in time; this is the security-relevant part of the decision.
- Bad: a script cannot remove a file; a rename leaves the old file for the person.
- Neutral: `edits` is exercised by users only where Python is off, so its tests carry it.

## Implementation Plan

- **Affected paths:**
  - `apps/desktop/src-tauri/src/skills_store.rs`: nothing new in the write path; `plan_update` is called with the resolved `Update`.
  - New Tauri-free modules beside it (for example `skills_edit.rs`): the `edits` grammar and apply (pure, text in, text out), and the mapping from a compared tree to an `Update` with the front matter guard.
  - `apps/desktop/src-tauri/src/pysandbox/`: the existing run (`run.rs`) given a staged tree as its root in place of the vault (the one new fact on the request), with everything else the run already has: staging (`stage.rs`), the layers, the toolchain, the timeout, the output caps, `tree_changes`. Nothing granted, offline, no install, no copy-back. No second runner and no copy of `run`.
  - `apps/desktop/features/skills/rust/`: `cli.rs` (the two parameters, summary, `WRITE_KEYS`), `write.rs` / `ipc.rs` (resolve, then plan, then the card), `review.rs` (the "made by a script" line and the source), `guidance.rs` if the hints change.
  - `apps/desktop/features/skills/web/`: the review card's script disclosure.
  - `apps/desktop/features/skills/skills/writer-skills/SKILL.md`, `managed_skills/bundle.rs` (`BUNDLE_VERSION`, fingerprint).
  - `SPECs/agent-skills-spec.md` (the tool, the card), `SPECs/agent-python-sandbox-spec.md` (the confined run kind), `SPECs/writer-cli-spec.md` if it lists the parameters.
- **Patterns to follow:** `Update` → `plan_update` → review → staged swap; `literal` CLI parameters; `writer-cards` (the call blocks, the answer is the result); the feature boundary (the skills feature reaches Python through the sandbox core and the feature's liveness, never the Python feature's internals); errors that say what to do; shared vectors for anything a web twin also computes.
- **Patterns to avoid:** a second Python runner, or a copy of any `run_python` rule (timeout bounds, output caps, the result text, the PEP 723 parser, path confinement); a second write path or a second card; applying part of a failed set of edits; any reach from the script beyond its copy; running the script when Python is off; writing a file the validator has not seen; naming a backend in shared code.
- **Tests:**
  - `edits`: unique match, zero matches, several matches with and without `all`, order of application, an `old` only in the front matter, a file also given whole, a missing file, byte-exactness (CRLF, trailing spaces, Unicode), sizes; the resulting plan equals the plan of the same change given whole.
  - `code`: inline, from standard input (`code=-`) and from a vault file (`code=@...`) give the same plan; the parameter is `run_python`'s own spec (a test compares them); a change to the body, to a script, a new file; a deletion left in place and reported; a guarded front matter key changed is refused; binary output, a link, an oversized result refused; failure, timeout and no change end without a card; no network, no vault, no secrets and no install reachable (probes in the `real::` tests where the layer allows); Python off refuses with the `edits` hint.
  - The card shows the script line and source; approval writes in the same call; refusal writes nothing.
  - One route at a time: with Python live the tool list, help and summary carry `code` only and `edits` is refused with the hint; with Python off the reverse; a switch changes the next list; `body` and `files` work in both.
  - Every route (Claude in-process, OpenCode, the chat's shell) serves the live parameter; the command spec, summaries and the bundled skill agree; the bundle fingerprint.

## Verification

- [ ] With the Python sandbox off, `skill_update` with `edits` changes one sentence of a 50 KiB `SKILL.md` in a call under 1 KiB, and the card's diff shows only that sentence.
- [ ] An `old` that occurs twice without `all`, or not at all, plans nothing and says what to do.
- [ ] An edit cannot change the front matter; the error names the parameter.
- [ ] `skill_update` with `code` inline, and with `code=-` fed from a file outside the vault, each change several files in one call and one card; the real skill folder is untouched until the approval.
- [ ] The update run goes through `pysandbox::run`; `rg` finds no second runner, timeout table, output cap or PEP 723 check.
- [ ] The update script cannot read a vault note, reach the network, see a secret or install a package (tests on each sandbox layer available in CI, and the `real::` tests locally).
- [ ] A script that deletes a file leaves it in place and the result says so.
- [ ] With the Python sandbox live, the tool offers `code` and not `edits`, and `edits` is refused with the hint; with it off, the reverse.
- [ ] `plan_update` is the only producer of a `Plan` for an update; no new code writes a skill file.
- [ ] After either kind of update the skill's next run asks as after any update.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check`, `node scripts/check-adr.cjs --dir docs/decisions` pass.
- [ ] Real window: Fix skills on a long skill uses `code` with Python on and `edits` with it off; the card reads well.

## More Information

- Revisit the "no deletion" rule if scripts that restructure a skill leave too much behind; it would need its own decision, since no tool deletes today.
- Revisit the 30 s limit and the standard-library rule only with a concrete case.

### 2026-12-16: what the implementation and its reviews settled

- **The store gained three facts.** `skills_store::Update` carries a script's whole `SKILL.md` (`skill_md`), the size the call itself carried (`carried`, so the call limit counts the edits and not the resulting file) and what each producer read (`based_on`). `plan_update` stays the one place the old text is read and the only producer of a `Plan`.
- **Guarded keys are compared as the validator parses them**, not byte by byte: `name`, the secrets list, `writer-files`, `writer-network` and the made-by-an-agent mark, read through `skills_spec::check` on both sides. A top-level key that only looks like a nested one therefore hides nothing. The card's secrets always come from the final text.
- **A script that changed the front matter always gets a card**, in automatic mode too. No Writer tool could write arbitrary front matter before `code`, and Claude reads `SKILL.md` as written (`allowed-tools` and other keys of its own), so a change there is never written unseen. Decided in auto mode, review.
- **A skill changed while its update was being made is not overwritten.** The plan refuses when `SKILL.md` or a file the update writes differs from what the producer read, and says to send the call again.
- **One liveness function, three answers** (`write::python_route`): `code`, `edits`, or neither when Python is on but not running (failed, safe mode, not started). A refusal for a route that is not live names only `body` and `files`: a chat keeps the tool list it started with, and its schema forbids the other partial parameter. This replaces section 3's "send the other one" wording. Decided in auto mode, review.
- **The read-back uses the skill's own limits** (41 files with `SKILL.md`, 256 KiB a file, 1088 KiB in all), judged from measured lengths before a byte is read, through the one `writeback::measure` the vault copy-back also uses. A file the skill holds but the copy was not given (code outside `scripts/`, a hidden name) is refused by that cause.
- **A repeated `code` call while its card waits runs nothing**: the first result is kept for the card's lifetime, keyed by vault, chat and the call's arguments, and only once a card exists.
- **One boundary for the patcher too.** `patch_text` refuses a `SKILL.md` whose front matter the notes splitter (`fm_span`) and `skills_spec::fences` end in different places (a `...` line, or `---` with spaces after it), so a patched key never lands outside the block the validator reads.

### 2026-12-16: after the bot review of PR 77

- **A staged run uses python itself, never uv.** With uv, even an empty environment is a step of up to 180 s outside the command's budget. The script on a skill's copy runs on the Python the setting names, else `python3`, checked once that it starts; where none runs, `code` is not offered and `edits` is (one function, `pysandbox::skill_code_runs`, for the list and the app). `run_python` keeps uv.
- **The card's identity covers the producer and what the result was derived from**: a digest of the script's source and of every staged file the result was based on. Two scripts with the same result, or the same script over changed inputs, are different cards. An approval whose write is then refused is spent, and the answer says nothing is running.
- **Every staged file is part of `based_on`**, not only the files written: a file the script only read and that changed meanwhile refuses the plan.
- **A script's result is kept with its card** in the review store (and with the approval it becomes), not in a cache of its own.
- **`apply` compares each file with what the plan read before it writes anything.** This narrows the window between the plan and the write; it is not atomic.
- **Bounds:** a failed script brings nothing back and returns its report; the walk of the copy has an entry budget; an edit whose result would pass the file's limit is refused before it is built.

### 2026-12-20: the socket frame cap

The "64 KiB for one socket line on the shell route" above is historical: ADR [2026-12-20](2026-12-20-move-the-cli-to-app-socket-to-length-prefixed-messagepack-with-one-typed-command-framework.md) moved the CLI-to-app socket to length-prefixed MessagePack frames of at most 1 MiB (`ipc::protocol::MAX_MESSAGE_BYTES`), refused before allocation (`too_large`), with `files` a named map rather than a JSON string inside JSON. The 256 KiB skill-write limit (`skills_store::MAX_WRITE_CALL_BYTES`) is unchanged.
