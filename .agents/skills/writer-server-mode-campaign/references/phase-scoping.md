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
