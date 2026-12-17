---
status: accepted
date: 2026-12-16
decision-makers: Writer maintainers
---

# Show a sub-agent's report as a rendered card at the top of its block, from the run's hand-back, on every backend

## Context and Problem Statement

A finished sub-agent run is one block in the agent pane's transcript (`SubagentCard`, `features/agent/web/components/subagent-card.tsx`): a header (role, model, task, state, time), then the run's own rows. ADR [`2026-11-18-track-sub-agent-lifecycle-…`](2026-11-18-track-sub-agent-lifecycle-from-the-clis-completion-signal-and-show-running-sub-agents-in-a-tray-above-the-composer.md) says the block holds "the final report and its steps".

On 2026-12-16 the maintainer showed a finished run ("Jira actuals: city launches", Done, 1m 19s) whose block read "Used 11 tools" when closed and, when opened, a list of tool rows ending in "Used SubagentHandback". The report, which is what the person wants to read, was inside that last row. Their request: take the hand-back message and show it as a card at the top of the block, before the tool calls, with its Markdown rendered; and the same for OpenCode, "not just Claude".

What the code does today:

- **Claude.** A sub-agent now ends by calling a hand-back tool (`SubagentHandback`, role `handback` in `shared/agent-tools/claude.json`) whose input carries the report (`input.message`). `agent/sub_tracker.rs` settles the run as completed when that call returns, with `report: None`. The report text is never read from the call. The web then falls back to the run's last text block (`subagentSummary`, `features/agent/web/lib/subagents.ts`), which is empty when the sub-agent wrote nothing after its tools, and the hand-back is listed as an ordinary tool row.
- **OpenCode.** `features/opencode/rust/opencode_events.rs` reads a background run's report from the parent's synthetic inbox item (`on_report`, `background_report`) and a foreground run's from the task tool's result, and sends it through the same `TaskSignal::Notified { report }`. So the neutral event already carries it, when the backend gives one.
- **The card.** When a summary exists it is a plain paragraph of Markdown source (`ReportText`), cut to two lines while the block is closed. It is not rendered.
- **The chat note** keeps the first 500 characters of a report (`MAX_SUBAGENT_SUMMARY_CHARS`, `features/agent/web/lib/chat-note.ts`), so a reopened chat has a cut report.

## Decision Drivers

- The report is the result of the run: it is read first and without opening anything.
- One source for a run's report on every backend: the neutral `subagent-status` event's `report`, decided in `sub_tracker.rs`. The web never digs a report out of a tool row.
- Shared code names no backend's tool (the boundary tests): the hand-back's argument name lives in the backend's tool table.
- One Markdown renderer for agent text; no second sanitizer or renderer.
- A long report must not flood the transcript.
- A reopened chat reads like the live one.
- The same text is never shown twice.

## Considered Options

- **A. The tracker reads the report from the hand-back call; the card renders it at the top of the block.** Every backend feeds the one `report` field; the web shows it.
- **B. Web only.** The card finds the hand-back row among the run's children and renders its input.
- **C. Keep the layout, render the summary paragraph as Markdown.**

## Decision Outcome

Chosen option: **A**.

### 1. One source: `subagent-status.report`

- **Claude.** The `handback` row of `shared/agent-tools/claude.json` names the input key that holds the report (`args.report: "message"`). `tool_table.rs` exposes it (`handback_args()`, like `launch_args()`). `sub_tracker.rs` keeps the report of a hand-back call when its input arrives (`ToolCallInput` of a call in `handbacks`) and, when that call returns `Ok`, settles the run completed **with that report**. A hand-back whose input is empty or missing settles with `None`, as today.
- **Order of sources for one run**, first that exists: the hand-back's report; else what the backend's completion signal carries (`TaskSignal::Notified.report`, Claude's `task_notification`); else a foreground launch's result. The existing rule holds: a final state is never overwritten, and a report may follow it once. A completion signal that arrives after a hand-back adds nothing (the run already has its report).
- **OpenCode.** No hand-back tool exists there; its report already reaches the tracker through `TaskSignal`. This decision adds the tests that pin it (foreground and background) and fixes what they show missing. `features/opencode/` names no Claude tool and `agent/` names no OpenCode shape, as now.
- **A resumed run.** Each run of a resumed sub-agent has its own report; the earlier ones stay at their dividers (`ResumedDivider`), unchanged in where they sit.

### 2. The card

- **Where.** The report card is the first thing in the block's body, under the header and above the run's rows. It is there whether the block is open or closed.
- **Rendered.** Its Markdown is rendered by the transcript's one renderer (`renderAgentMarkdownBlocks`, the path `AssistantText` uses, with its DOMPurify allowlist and its link handling through `useMarkdownLinks`). Selecting text in it copies the Markdown source, as today (`setMarkdownSource`).
- **Clamped.** Closed or open, the card shows about 12 lines (a max height with a fade) and a "Show all" toggle when the report is longer; "Show less" folds it again. The toggle belongs to the card, not to the block: opening the block shows the rows, it does not unfold the report.
- **One component** for a run's report: the card at the top and an earlier run's report at its divider are the same component (`ReportText` becomes it). No second rendering of a report anywhere.
- **Empty.** A run with no report shows no card (no placeholder).
- **Running.** A run that works again (resumed) shows no card for the current run until it ends; earlier reports stay at their dividers.

### 3. The hand-back row is not listed

A tool call whose role is `handback` is not shown among the run's rows and is not counted in the block's tool count ("Used N tools", the counts line). The rule reads the role from the tool table (`tool-kinds.ts`), never the tool's name. A failed or rejected hand-back call (its outcome is not `Ok`) is listed like any failed call, since it delivered nothing.

The fallback that hides a closing text block equal to the summary stays (a sub-agent that both wrote its report and handed the same text back shows it once).

### 4. The chat note keeps the report

`MAX_SUBAGENT_SUMMARY_CHARS` becomes 16 KiB (16 384 characters), for the latest run's report and for each earlier run's. A longer report is cut at the cap and the card says so ("Report cut at 16 KiB"). Notes written before this keep their 500 characters; nothing is migrated.

### 5. One owner for each fact (engineering philosophy: DRY, then SOLID, then KISS)

The implementer searches before writing and reuses what exists; each fact below has one home, and nothing else restates it.

| Fact                                                        | Its one home                                                                                             | Everything else                                                                              |
| ----------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| Which tool hands a report back, and which argument holds it | the backend's tool table (`shared/agent-tools/claude.json`, read by `tool_table.rs` and `tool-kinds.ts`) | no tool name or argument name in `sub_tracker.rs`, the web or the tests' helpers             |
| A run's report and when the run ended                       | `sub_tracker.rs`, sent as `subagent-status.report`                                                       | the web reads `run.meta.summary` through `subagentSummary`; it never reads a tool row for it |
| Which of a run's calls are listed                           | one predicate in `subagents.ts`                                                                          | the rows and the tool count both use it (not two filters)                                    |
| How a report looks                                          | one component in `subagent-card.tsx`                                                                     | the card at the top and the earlier runs' dividers use it                                    |
| How agent Markdown is rendered and sanitized                | `renderAgentMarkdownBlocks` (the path `AssistantText` uses)                                              | no second renderer, no second allowlist                                                      |
| How long a kept report may be                               | `MAX_SUBAGENT_SUMMARY_CHARS`                                                                             | the cut mark derives from the same constant                                                  |

- **No branch on a backend.** The web has no `if claude` / `if opencode`: a backend fills `report`, or it does not. OpenCode gets the card because its mapper already sends `TaskSignal::Notified { report }`.
- **Open for the next backend.** A backend with a hand-back tool adds one `handback` row with `args.report` to its table; one without sends its report through its completion signal. Neither touches the tracker or the card.
- **Reuse before adding.** If the pane already has a "clamp with Show all" piece, the card uses it; if two places then need one, it is extracted, not copied. The report's render cache follows `AssistantText`'s, it is not a second cache with other rules.
- **Nothing speculative.** No new event, no new store, no setting, no per-backend card. The existing `subagent-status` event and the existing card grow; the old two-line paragraph is removed, not kept beside the new one.
- **Tests share fixtures:** the existing hand-back fixtures and goldens (`agent/fixtures/subagent-*.jsonl`, `shared/agent-golden/`) are extended; no copied setup.

### Non-goals

- No change to the tray above the composer, to the start line, or to the lifecycle rules of the 2026-11-18 ADR.
  - _Note 2026-12-17 (lead's decision in auto mode, for review):_ the tray is changed after all. The maintainer's screenshot was a tray line, and the request is to see the result directly. An open tray line's body starts with the same report component (`SubagentReport`, same clamp and "Show all"), above its rows, and its rows follow the same hand-back rule. A closed tray line is unchanged.
- No change to what the main agent receives.
- The card does not show a running sub-agent's partial text.
- No export or "open in a tab" for a report.
- No new Markdown features (the renderer's are the transcript's).

### Consequences

- Good: the result of a run is read without opening anything, rendered, on both backends.
- Good: one field carries a report; a new backend fills `report` and gets the card.
- Good: a reopened chat shows the same card.
- Bad: chat notes grow by up to 16 KiB per run (and per earlier run of a resumed one).
- Bad: the tool count of old and new blocks differs by one for runs that handed back.
- Neutral: a block now has two toggles (the block, the card's "Show all").

## Implementation Plan

- **Affected paths**
  - `apps/desktop/shared/agent-tools/claude.json`: `args.report` on the `handback` row; the `$comment` says what it is.
  - `apps/desktop/src-tauri/src/agent/tool_table.rs`: read it, `handback_args()`; vectors test.
  - `apps/desktop/src-tauri/src/agent/sub_tracker.rs`: keep the hand-back's report from its input, settle with it; tests beside the existing hand-back ones.
  - `apps/desktop/src-tauri/src/agent/fixtures/` and `apps/desktop/shared/agent-golden/`: the hand-back fixtures' goldens now carry the report (`WRITER_UPDATE_GOLDEN=1 cargo test golden`).
  - `apps/desktop/features/opencode/rust/events_tests.rs` (and `opencode_events.rs` only if a test shows a report missing).
  - `apps/desktop/features/agent/web/lib/tool-kinds.ts`: the role lookup the web needs (`isHandback`), from the same JSON.
  - `apps/desktop/features/agent/web/lib/subagents.ts`: `subagentSummary` stays the one reader of a run's report; `subagentCounts` and the rows skip a successful hand-back.
  - `apps/desktop/features/agent/web/components/subagent-card.tsx`: the report card (rendered, clamped, toggle), used at the top and at the dividers.
  - `apps/desktop/features/agent/web/lib/chat-note.ts`, `chat-from-note.ts`: the cap, the cut mark.
  - `SPECs/native-agent-spec.md` ("Sub-agent tray", "Transcript") and `SPECs/opencode-backend-spec.md` where it describes sub-agent reports.
- **Patterns to follow**: the tool table as the only place a tool's argument names live; `sub_tracker.rs` as the only place a run's state and report are decided; `AssistantText`'s render path; `docs/design.md` (terse UI text, one scroller per page: the clamp is a max height, not a nested scroller).
- **Patterns to avoid**: reading the hand-back row in the web to find the report; a second Markdown renderer or sanitizer; a tool name in shared code; a nested scroll area inside the card.
- **Tests**
  - Rust: a hand-back with a `message` settles completed with that report; an empty one settles with none; a `task_notification` after a hand-back adds nothing; a failed hand-back does not settle; the goldens.
  - OpenCode: a foreground and a background run each reach `subagent-status` with their report.
  - Web: the card is first in the body, rendered (a heading, a list and a link become elements), present while the block is closed; a long report is clamped and "Show all" unfolds it; no card without a report; the hand-back row is not listed and not counted, a failed one is; an earlier run's report at its divider uses the same component; a note round trip keeps a 10 000-character report and cuts one over the cap with the mark.

## Verification

- [ ] In a Claude chat, a sub-agent that ends with a hand-back shows its report as a rendered card under the header, with the block closed.
- [ ] The same in an OpenCode chat, for a foreground and a background sub-agent.
- [ ] The block lists no hand-back row and its tool count does not include it.
- [ ] A report longer than about 12 lines is clamped; "Show all" and "Show less" work; no scroll area inside the card.
- [ ] Reloading the window and reopening the chat show the same card (up to 16 KiB).
- [ ] Selecting text in the card copies Markdown.
- [ ] `cargo test`, `cargo clippy -D warnings`, `cargo fmt --check`, `vp check`, `vp test run` pass; the boundary tests still find no backend tool name in shared code.

## More Information

- Accepted by the maintainer on 2026-12-16, with the engineering philosophy applied (section 5). Decided with them the same day: the card is clamped with "Show all"; the note keeps the whole report up to a cap; the hand-back row is hidden.
- Related: ADR [`2026-11-18-track-sub-agent-lifecycle-…`](2026-11-18-track-sub-agent-lifecycle-from-the-clis-completion-signal-and-show-running-sub-agents-in-a-tray-above-the-composer.md) (lifecycle and the result card), ADR [`2026-11-23-add-opencode-as-an-agent-backend-…`](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md), spec `SPECs/native-agent-spec.md`.
- 2026-12-17, from the review: where this record says the report is "the first that exists" among the hand-back, the completion signal and a foreground result, the rule as built is the first that arrives (normally the hand-back's; in every real capture the texts are identical). A delivered hand-back row is hidden only when the run has a report to show. The cap counts characters (code points), and a cut report ends with "…".
