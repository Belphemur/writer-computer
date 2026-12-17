---
status: accepted
date: 2026-12-07
decision-makers: Writer maintainers, the user
---

# Let `auto` approve everything but real risk in the OpenCode backend, and make Code Mode a proper path again

## Context and Problem Statement

The user (2026-12-07): "Auto mode for opencode not working, I need to keep approving bash, edit, calls, auto mode mean everything is approved unless there is a real risk", and: "we shouldn't [we] reenable codemode but show it better in the UI of agent, basically when code mode is used we should be able to see like in the TUI the Execute call and then the tools calls that are actually done. Clicking on the execute should show the exact code and be able to expand the tools call of execute" and "We can keep the enabling of tools too, so we can have both path" — making Code Mode a proper way to be used in Writer, with direct tools enabled too.

Why Auto asked anyway (ADR [2026-11-30](2026-11-30-answer-read-only-shell-commands-and-codemode-calls-in-auto-ourselves-for-opencode.md), spec [`SPECs/opencode-backend-spec.md`](../../SPECs/opencode-backend-spec.md) A1):

- For OpenCode, `auto` was accept-edits plus one widening: inner calls of a codemode `execute` script were answered `once` by Writer. Direct shell, web and another server's direct tool still asked, by design then.
- On 2026-12-04 the config began denying `execute` (U4 amended, ADR 2026-11-23), which removes Code Mode: every tool became a direct call, so the codemode answer could never fire and `auto` had shrunk to accept-edits for confined edits (plus read-only shell and Writer's own read/edit tools, answered in every mode but Plan).
- The pane (from the same 2026-11-30 work) already received each inner call as a row with `parentToolCallId` = the `execute` call, but rendered them flat and indented; an `execute` row expanded to a JSON dump of the script, not the code, and its label was "Ran code execute".

Decisions needed: what `auto` still asks about; whether Code Mode returns and for which servers; how the pane shows a script; whether Claude changes (it does not: Claude's `auto` is the CLI's own classifier, and this ADR is the OpenCode backend's equivalent).

## Decision Drivers

- The user's definition of the mode they picked: everything approved unless there is a real risk.
- Fail closed where Writer cannot see: an unseen shell command or unseen tool arguments still ask.
- One owner for every risk signal that already exists: the registry's `destructive`/`open_world` and `asks_when` (`ToolSpec::needs_card`, `backend_asks`), `confined_edit` (vault confinement, protected folders), the shell gate's refusals, and `shell_call` (was the command seen). No new classifier, no name lists.
- The 2026-11-30 invariant stands: Writer never writes a session-level allow, because one would beat a read-only role's own deny. `auto` stays Writer's own `once` answers in `Policy::auto_allow`, the one place the rule lives.
- Both paths stay usable: codemode where allowed, direct where a session denies `execute` (Plan, read-only roles) — one policy answers both.

## Considered Options

What `auto` still asks about:

- A. Gate on real risk only: the existing hard signals card; everything else is answered.
- B. A plus a new destructive-shell classifier (`rm`, force-push, `sudo`, …) that still cards in `auto`.
- C. Approve absolutely everything that reaches a card, destructive Writer tools and outside-vault edits included.

Code Mode:

- A. Both paths: `execute` allowed again and Writer's server sets `codemode: true` too (its tools inner calls in the main session, direct in sessions that deny `execute`); a user-enabled MCP server keeps its own codemode setting (on by default: inner calls); core tools reachable both ways.
- B. Keep Writer's server `codemode: false` (Writer's tools direct only, Code Mode for other servers): rejected 2026-12-07 — Writer tools can be codemode too, and the pane now shows scripts properly.
- C. Keep `execute` denied; only render execute rows if one ever slipped through.

## Decision Outcome

Chosen: **A** and **A**. Decided with the user (2026-12-07), who picked the real-risk gate over also carding destructive-looking shell commands and over approving literally everything.

1. **`auto` approves everything itself, except the real-risk cards.** In `modes.rs`, `ModePolicy::auto_allow` answers first for a destructive/open-world Writer tool or a call setting its `asks_when` argument (or with unseen arguments): a card in every mode, `auto` and a codemode script included. Then the existing answers (read-only shell, Writer's read/edit tools, codemode inner calls, confined edits under accept-edits/`auto`). Then `auto_mode`: in `auto`, the chat's own request (or a writing role's) is answered — direct shell whose command was seen and non-empty, web, another server's tool direct or scripted, skills, todos, launching a sub-agent — except:
   - an edit that is not confined to the vault (outside, `.git`, `.obsidian`, through a link, a pattern);
   - a shell call whose command Writer has not seen, or that reads a process's environment (the server password is in the server process's environment, spec 10.9);
   - the question tool (it exists to ask the user);
   - a Writer tool of either set (the safe ones were answered above; reaching this point is a card).
     A shell request with a known command still passes the shell gate first (the transport asks it before this answer counts): what the gate refuses — secrets and keychain tools, pip installs, offline `curl`, an unapplied rewrite — is refused in `auto` too. Plan is unchanged (the server denies; Writer answers nothing). `dontAsk` stays manual on both backends.
2. **Claude is unchanged.** Its `auto` is Claude Code's classifier over `--permission-mode auto`; Writer's hook still decides only what it decided before (sandbox rewrites and their rest). This ADR is the OpenCode backend's counterpart of that classifier, written as the policy above.
3. **Code Mode is a proper path again, beside direct calls.** `config::deny_ungated` no longer denies `execute` (the deny of `opencode_worktree_create` stays: it runs the project's start command with no permission assert). Writer's MCP server entry sets `"codemode": true`, so `writer_<tool>` calls arrive as inner calls of `execute` scripts — and are listed direct in a session that denies `execute` (Plan, read-only roles), per OpenCode's docs; a user-enabled MCP server keeps its own setting (default on: inner calls, answered and carded by the same policy, the risk cards included); OpenCode's core tools are reachable directly and inside a script. The chat-bound plugin tools are codemode tools too (2026-12-07): registered `codemode: true`, their calls arrive as inner calls and `plugin_calls` tracks them from the execute call's progress metadata (synthetic id, digest when carried, permission state) beside direct parts — still served once, still fail-closed when the stream shows nothing matching. Their app cards (online `run_python`, skill review, secrets) run in the serving path as before. The plugin's `execute.before` hook also gates a whole codemode script before it runs, through the same Rust shell decision per literal shell command (`writer codemode_gate`: python rewritten to `run_python`, refusals refuse the script, a dynamically built python shell command denies it). Plan still denies `execute` through its session rules, and roles keep their own lists.
4. **The pane shows a script as a script.** The mapper already emitted inner calls with the `execute` call as parent (2026-11-30). `TimelineGroup` now renders them inside the execute row's expanded body: `ToolRow` shows the exact code (`executeCode`, the input's `code` text, as a code block, not JSON) first, then each inner call as its own row with its own input and output. The execute label is its verb only ("Ran code"). Collapsed, only the execute row shows. Non-execute parents (a sub-agent's launch call) render as before.
5. **No session-level allow, still.** `auto` has no session or child rules (pinned by the existing test); a read-only role below an `auto` chat stays denied by its own rules, and `auto_mode` answers a sub-agent only when its role may write.

This partly supersedes ADR [2026-11-30](2026-11-30-answer-read-only-shell-commands-and-codemode-calls-in-auto-ourselves-for-opencode.md) item 1 (`auto` is accept-edits plus codemode, direct shell and web ask; every inner call answered whatever it does) and the 2026-12-04 amendment in it and in ADR [2026-11-23](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md) (U4: `execute` denied). The read-only shell answer and the no-session-allow invariant of 2026-11-30 stand.

### Consequences

- Good: in `auto`, builds, shell writes, web calls and other servers' tools run without a card, direct or scripted — the mode does what its name says on this backend.
- Good: one policy place, existing risk signals only; a new destructive Writer tool cards in `auto` by registry metadata alone.
- Bad: a shell command the gate does not refuse runs in `auto` even when it deletes or reads outside the vault (`rm x`, `cat ~/.ssh/id_rsa` are answered once their command was seen). That is the chosen meaning of the mode; `manual` remains the asking mode, and the Changes card and snapshots still show what changed. The rejected alternative (a destructive-shell classifier) was priced as more cards on ordinary work.
- Bad: another server's direct tool in `auto` runs without a card, now as its scripted inner calls already did. Its own server-side denies still apply.
- Bad: codemode costs tokens again when the model scripts single calls (the U4 observation, now for Writer's own tools too — accepted with the pane showing scripts nested, and parallel independent calls are the saving Code Mode exists for).
- Bad: a shell call whose input the mapper has not shown still cards in `auto` (fail closed). If that becomes common it is a mapper bug to fix, not a reason to answer unseen commands.

## Implementation Plan

- `features/opencode/rust/modes.rs`: `writer_tool_actions` partitions the registry tools into answered and risky (`writer_risky`); `auto_allow` refuses the risky set and any `backend_asks` call first; `auto_mode` is point 1's remainder. Tests per mode, asker and role; the per-mode golden (`goldens/config/modes.json`) regenerated deliberately.
- `features/opencode/rust/transport.rs`: `Policy::auto_allow` doc; the shell gate still runs before the covered answer. Transport tests: `auto` answers direct and inner calls and seen writing shell commands, cards unseen ones.
- `features/opencode/rust/config.rs`: `deny_ungated` drops the codemode deny (worktree create stays); `adapter.rs` sets `codemode: true` on Writer's server. Config tests and `goldens/config/file.json` updated.
- `features/agent/web/lib/tool-kinds.ts` (`executeCode`, the codemode label), `components/tool-row.tsx` (exact code + `childrenBlocks` in the expanded body), `components/timeline-group.tsx` (inner calls claimed by their execute parent). Test: `tests/agent-execute-row.test.tsx`.
- Spec: `SPECs/opencode-backend-spec.md` (A1 amendment, U4 amendment, mode table, 10.9); Settings text (`agent.permission-mode` description, Agent settings section) and `CHANGELOG.md`.

### Verification

- [x] Rust: `cargo test` for the opencode feature — modes (golden, per-mode and per-asker answers, risk cards in `auto`), transport (direct and inner calls in `auto`, shell seen/unseen), config (no codemode deny, worktree deny kept, goldens).
- [x] Web: `vp test` — the execute row (collapsed hides inner calls; click shows exact code, inner rows and their outputs), the settings text.
- [ ] Real window (maintainer): an OpenCode chat in `auto` runs a build and a codemode script against an enabled MCP server with no cards; a delete still cards in `auto`; the execute row expands to its code and calls; `manual` still cards a writing shell command.

## More Information

- Evidence: OpenCode docs, Tools > Execute (denying `execute` removes Code Mode; a server's `codemode: false` exposes its tools directly instead) and MCP servers (`codemode` defaults to true); the captures of 2026-11-30 (spec 4.7, fixtures `mcp-codemode`, `codemode-failures`, `plan-codemode`).
- Related: [ADR 2026-11-30](2026-11-30-answer-read-only-shell-commands-and-codemode-calls-in-auto-ourselves-for-opencode.md) (read-only shell, codemode in `auto`, no session-level allow) and its 2026-12-04 amendment; ADR [2026-11-23](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md) as amended 2026-12-04 (U4); the shell gate ADR [2026-12-02](2026-12-02-gate-every-agent-shell-call-through-one-writer-decision-before-it-runs.md).
- 2026-12-12: the shell-risk exceptions of point 1 (an unseen shell command, a command reading a process's environment) and the "unseen shell" consequence are superseded by [ADR 2026-12-12](2026-12-12-answer-every-shell-command-in-auto-in-the-opencode-backend.md): `auto` now answers every shell command. The rest of this decision stands.
- 2026-12-16: the whole-script refusals of point 3's plugin pre-gate (a literal denied command, or a dynamically built Python or curl shell command, refusing the `execute` script) are superseded by [ADR 2026-12-16](2026-12-16-make-code-modes-shell-pre-gate-rewrite-only-and-redirect-shell-python-at-runtime.md): `writer codemode_gate` is rewrite-only (deterministic literal Python/skill-script substitutions), and every inner shell call is judged at runtime by the plugin's `writer shell_gate` hook on the actual command, which rewrites Python to `run_python` and enforces the shell gate's refusals. The rest of this decision stands.
