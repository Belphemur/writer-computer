# Scoping a new phase from the spec (and inventorying the lane first)

Needed every time a phase closes and the next one starts. SKILL.md carries the brief-writing
procedure; this file carries the scoping steps that come before a single word of the brief is
written.

## Campaign phase numbers are NOT spec phase numbers

The board lists campaign phases **1–8** (`SPECs/server-mode-spec.md` §9.2 lists the work as a
shorter bullet list: "Phase 1 — Headless host, control channel, Docker, and the Matrix gateway",
"Phase 2 — Live follow and ownership handoff on the desktop", "Phase 3 — Later extensions").
The two numberings do not line up:

- Campaign Phase 7 (`gateway` feature) implements the gateway half of spec Phase 1 plus the
  parser pieces itemised in §9.2's Phase-1 bullet.
- Campaign Phase 8 is spec **"Phase 2 — Live follow and ownership handoff on the desktop"**
  (§3.4, §3.6, §4.3 `follow.*`/`chat.*`/`ownership.*` rows, §4.4, §4.5, plus the desktop Matrix
  setup step of §5.2 step 5, which closes the deviation the gateway phase left in §6.10).

- Campaign **Phase 9** (the last phase before the PR) is spec **"Phase 4 — Project-scoped default agent"**
  (small): the Writer-only `writer-project-agent` key in `project.md`, the desktop project settings select,
  the desktop composer pre-fill and the gateway `/new` resolution; the model config stays the settings
  (owner ruling 2026-12-25). ADR `2026-12-25-let-a-project-name-its-default-agent-in-project-md-with-model-config-staying-in-settings.md`.

So: read the §9.2 bullet list FIRST to find the campaign phase's spec bullet, then read every
spec section that bullet names (it cites section numbers in parentheses), then the as-built
notes at the end of each section — the as-built paragraphs are where landed shapes and
deviations live, and they override the prose above them.

A phase brief must name the governing sections by number and quote the concrete wire shapes it
depends on (`Subscribe { id, topic, args }`, `Subscribed { id, snapshot }`, `Event { id, seq,
agent_event }`, the snapshot field list) — a brief that paraphrases the spec makes the job
design its own shape and the blind pass reports the difference as drift.

## Inventory the lane before naming a single seam

Grep the lane worktree — never the main checkout, never memory — for the surface the spec says
the phase touches, and write a **"What already exists in the lane (read before designing)"**
block into the brief naming file:line plus, for each item, whether it is present, stubbed or
missing. Useful probes, all cheap:

- **Command table**: list the literal command names the core registry already answers —
  `grep -o '"\(host\|vault\|devices\|gateway\|ownership\|follow\|chat\|agent\|skills\|secrets\|server\|run\|logs\)\.[a-z_.]*"' <commands file> | sort -u`
  — and diff against the spec's table rows for this phase. The missing names ARE the phase's
  task list.
- **Refusal branches that say "later phase"**: grep the server's frame dispatcher for the
  variant the spec uses (`grep -n 'Subscribe' <server file>`), and the module docs for sentences
  like "belongs to phase 8" — a refusal branch with a fixed error code is a landed placeholder
  the brief must call out (`control/server.rs` answered every `Subscribe` with
  `UnknownCommand("no subscription topic")` while `protocol.rs` already carried `Subscribe` /
  `Subscribed` / `Event`). Naming it lets the job replace the branch rather than add a second
  dispatch path.
- **Contribution points**: `grep -rn '<PointName>' apps/desktop/src/lib/features/` — if neither
  `types.ts` nor a registry file carries it, the phase must add the type + `OwnedRegistry` +
  the `registry.ts` add/remove loop, and the brief should name the existing sibling
  (`agent-backends.ts` / `agentBackendContributions`) as the pattern.
- **Seam accessors the spec assumes**: grep the exact accessor name in the lane
  (`AgentSessions::snapshot`, `EventLog`, `chat_store::action`, `adopt_owned_handoff`). If it
  exists, quote its real signature in the brief; if not, list it under a `Seams added` heading
  the job must fill.
- **Existing UI surface**: list the feature's `web/` files (`find apps/desktop/features/<id> -type f`)
  so the brief can say "the setup dialog has Docker/pair/agents/logins and **no** gateway step"
  instead of leaving the job to discover it.

State the gaps as a bullet list in the brief with file:line for each — the fixer then spends its
round implementing rather than re-surveying, and the blind reviewer can check the brief's claims
against the tree.

## Every brief still carries the standard sections

- Role block inlined, worktree + branch + base SHA (current lane head), governing spec § + ADR.
- Rules: `**Git: you make the signed commits**` (never the reviewer template's "No git writes"),
  no new deps (dep diff must stay empty) unless a task grants them, no release builds, privacy,
  Tauri-free cores, toolchain 1.101.0, UI text terse, CHANGELOG one line.
- `## Tasks` — T1..Tn, one signed `G` commit each with its tests.
- `## Report shape` — per-task commits/files/tests, seams added, deviations, dep diff summary,
  gates with `EXIT=` lines, pushed head.
- `## Task board (required)` — TaskCreate one task per T, `TaskUpdate` `completed` in the same
  turn as the commit, next one `in_progress`.

When the next phase is the FIRST PR-less phase after a `LAND` closure, say so in the brief's
intro (phases closed, base head, residuals recorded as follow-ups and NOT part of this phase) —
otherwise the job re-fixes the closed phase's follow-ups.

## Appending an owner-requested phase (never renumber)

A phase the owner adds after the PR is open goes at the END of the plan — the owner's rules "Don't
renumbering but add to end as new phase" and "a phase has its own ADR too":

1. **Its own ADR** at `docs/decisions/<YYYY-MM-DD>-<slug>.md` (never an edit of the governing ADR):
   header `Spec: … Amends, and does not replace, [governing ADR](…)`, plus its index row in
   `docs/decisions/README.md`; `node scripts/check-adr.cjs --dir docs/decisions` → `ok: N ADRs`.
2. **A spec §9.2 bullet appended at the end** of the phase list (existing bullets keep their numbers;
   the new one can sit just before the closing "Later extensions" bullet), and an as-built paragraph
   when the phase lands.
3. **Ledger row** `state.py add-row <next>` (status `**pending**`, `**implementing**` when its job
   starts), a matching bullet in this skill (v bump) and `## Next action`; commit all of it as one
   signed docs commit on the same worktree/branch (`docs(<area>): phase N — <title>`), base = the
   lane head the impl job starts from, and re-mirror the repo copy back to the profile.
4. **An owner "check how this is usually done in <language>" is research input to the ADR**, not a
   new dependency: web-search the idiom, cite the convention in the ADR's Decision / More Information
   (e.g. a Rust commit stamp is a `build.rs` line `cargo::rustc-env=<VAR>=<sha>` from `git rev-parse
   --short HEAD`; the `vergen` crate only packages that same line), and state the crate is NOT added.
   The repo's own philosophy is `.agents/skills/engineering-philosophy/SKILL.md` in the worktree — the
   profile copy of a philosophy skill may answer `[SKILL_PRUNED]` after a compaction, so read the repo
   file.

A design-only phase (ADR + spec bullet + ledger row, owner-requested) has no review round of its own:
its contract goes straight to the impl job's brief, which quotes the ADR path and the spec sections
beside the base SHA, with a `## What this phase is (and is not)` section naming every file it must NOT
touch (the earlier phase's residuals are follow-ups, not part of the new phase) and its
`## Task board (required)` + finish-marker lines grepped before `job create`.

## Phases added after the first PR (state on 2026-12-30)

The first pull request (#122) closed campaign phases 1 to 11. Later phases are appended, each with its
own ADR, spec §9.2 bullet, ledger row and bullet in SKILL.md:

| Phase | What                                                                                                    | Issue             | Ledger row | State on 2026-12-30                                                                                                                                                                                                                                                     |
| ----- | ------------------------------------------------------------------------------------------------------- | ----------------- | ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 12    | Host capability parity: the whole host feature plan, Git included                                       | #124              | 20         | lanes B, C, D, I merged into PR #127 (#129, #132, #128, #131), whole-branch review done; left for later lanes: cards in the room (G), tools for agent children (H), gateway conflict notice (D2), setup dialog Git step (E), two-user copy-back for Python on the image |
| 13    | Matrix gateway onboarding: copy the pairing command, welcome, `!help` anywhere                          | #125              | 21         | merged, #126                                                                                                                                                                                                                                                            |
| 14    | Sync over SSH with a deploy key, set up from the desktop, GitHub included                               | owner, in session | 22         | ADR accepted (2026-12-30), not started; folded into phase 15 as lane 4 (2026-12-31)                                                                                                                                                                                     |
| 15    | A server does what the desktop does: one user under s6-overlay, `pass`, every tool, cards, Git over SSH | owner, in session | 23         | ADRs accepted (2026-12-31), not started; lanes in `phase-15-server-parity.md`                                                                                                                                                                                           |
| 16    | Secrets export and import in one encrypted file, and through it the desktop's secrets on a server       | owner, in session | 24         | ADR accepted (2026-12-31), both crates approved; not started, starts after phase 15 merges                                                                                                                                                                              |
| 17    | Images in a server's chats, from the Matrix room and from the desktop                                   | owner, in session | 25         | ADR accepted (2026-12-31), no new dependency; not started, on phase 15's branch                                                                                                                                                                                         |

Check `state.py show` for the next free row: issue texts guess it and are wrong once another phase
was appended first (issue #124 said row 17, the next free one was 20).

## Scoping a phase that is too big for one job (phase 12's shape)

A phase whose issue lists many features is cut into lanes before any brief is written:

1. **A design scout first** (read-only, writes only the ADR and a `references/` file): it inventories
   every window-shaped spot per feature with file and symbol, proposes the port methods, and splits
   the work into lanes with the files each owns and the files they share. Its "where the code
   contradicts the issue" list is the most useful part of its report: phase 12's found that the
   vault's own `.git` cannot be written safely on a host, that no clone engine existed and that
   fetch is not gix.
2. **A foundation lane alone**, which lands the one pin every later lane edits (`SHIPPED_HOST_PLAN`)
   and the real-composition test harness (`serve/feature_tests.rs`), then a small **shared-seams
   lane** for helpers two later lanes would otherwise both invent. Review the foundation and the ADR
   in one blind pass before cutting the parallel lanes: that pass found the design gaps (an agent
   child's `writer` ignoring the owner's switches) before three lanes were built on them.
3. **Parallel lanes, each in its own worktree and branch cut from the phase branch**, never several
   agents compiling in one worktree. All share `.claude/worktrees/.target`; cap it at three building
   lanes. Each lane's brief names the shared pins and says "keep your edits there minimal"; the lead
   unions them at merge time.
4. **One pull request for the phase branch to the default branch, opened as soon as the foundation
   is pushed, plus one stacked pull request per lane against the phase branch**, so the bots review
   each lane under their file limit while work continues (owner, 2026-12-30). Trigger CodeRabbit on
   each.
5. **Every decision gets its own ADR through the adr-skill** (owner, 2026-12-30: "be sure to have
   /adr-skill for everything"): a lane that needs a decision the phase ADR does not hold gets a
   scout that drafts that ADR with the owner's words quoted as the captured intent. Addenda written
   by hand on the phase ADR (phase 12 has three) were the wrong shape; use them only for a small
   refinement of the same decision.

## Flipping a `host` flag: what the brief must say

- Grep the tests that relied on the feature being off on a host. A gateway test that named
  `opencode` as a backend that was not live started the machine's real CLI once `opencode` became a
  host feature. Test builds now refuse to launch a program outside the temp folder; the brief still
  tells the job to look.
- The places one more id touches: the feature's `feature.json`, `SHIPPED_HOST_PLAN`
  (`features/host.rs`), the exact `host: true` set in `features/contract_tests.rs`, the refused
  example in `cli/mcp.rs`'s host test, a row in `serve/feature_tests.rs`, and the spec rows.
- An agent child reads the host's settings from the snapshot named by `WRITER_HOST_SETTINGS`, and
  only chats started on the owning feature's scope spawner carry it: `Spawner::detached()` and
  `for_host()` do not, and a `writer` under them is refused on a host.
- Owner rulings that shape every host lane (2026-12-30): UX first, "it's okay the gateway gets the
  same access to data as would the desktop client"; "consider that all features are enabled, no
  reason to have gating on them for now"; cards are shown in the room with their reactions already
  on them. The boundary that stays is the host's own secrets and keys.
