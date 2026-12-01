---
status: accepted
date: 2026-11-30
decision-makers: Writer maintainers
---

# Send the editor's selection to the agent as message context: auto for the active note, pinned from any note

> Note 2026-12-01: the pin-as-chip part (a dropped or added selection becomes a chip in `draft.mentions`) is superseded in part by [Quote editor text inline in the chat composer, with a comment under each quote](2026-12-01-quote-editor-text-inline-in-the-chat-composer-with-a-comment-under-each-quote.md); the rest of this ADR stands.

## Context and Problem Statement

The user asked (2026-11-30) to "select text inside a note, and that line number being given in the chat automatically if the active note is present, so the agent is aware that we have this part of the note selected", then added: "the UX needs to be clear and we should be able to select from multiple notes and the line number and text should be sent as part of the message for any agent", and settled the shape: "The chip then a blockquote basically" — the chip before send, and in the transcript the selection itself as a blockquote with the message under it.

Almost everything already exists, unproduced. The contract has the ref end to end: `ContextRef::Selection { path, text, from_line, to_line }` in `agent/events.rs` (Rust validates it, the generated `bindings.ts` types it), `buildPrompt` (`features/agent/web/lib/context-text.ts`) renders it as the only inlined content kind — `- selection in @a.md, lines 2-3:` with the quoted text — the chat note records "selection of [[a.md]] (lines 3-9)", and tests cover label, footer and chat note. `SPECs/native-agent-spec.md` section 5 plans exactly this row ("auto when text is selected in the editor at send time … Wins over the full note: the note stays attached as path") and names the gap: "`@selection` is not offered yet (no editor selection hook)". What is missing is a producer and the visibility around it.

The patterns to reuse are also in place: `activeNoteRef()` resolves the active note **at send time** in `contextForSend` (renames followed, unsaved edits saved first, so line numbers stay valid against what the agent reads from disk); `storeSyncExtension` (`src/components/editor-area/editor-extensions.ts`) already mirrors every `selectionSet` into the editor store, but only the caret head; `editor-api.ts` is the accessor surface features already use; the `agent.context` service (`features/agent/web/api.ts`, used by the graph's "Attach to agent chat") is how other surfaces attach context to the chat without importing the feature; the chip row (`context-chips.tsx`) is where context must be visible ("nothing sticky is invisible", spec section 5).

## Decision Drivers

- DRY > SOLID > KISS (`.agents/skills/engineering-philosophy/SKILL.md`): one source of truth (the existing contract, the existing store mirror, the existing ref-assembly point, the existing service), no second selection model, the fewest moving parts that satisfy multi-note.
- Nothing invisible: every selection that will be sent has a chip with path, lines, size and a remove; the footer text is previewable.
- Backend-neutral: the selection's text and line numbers are part of the message text itself, so every backend (claude, opencode) receives them with no per-backend work.
- No new dependency; the smallest possible core seam (the editor stays ignorant of the agent).

## Considered Options

- A. **Chosen** — auto for the active note at send time + an explicit "Add selection to chat" pin for any note, through the existing service.
- B. Persistent per-tab selections, every open tab's selection auto-shipped at send. Rejected: needs editor-core selection persistence and restore-on-tab-switch machinery (risky, interacts with the swap/restore logic), and creates invisible state — a selection made three tabs ago ships silently; chips mitigate but do not remove the trap.
- C. Explicit pin only, no automatic path. Rejected: loses the automatic behaviour the user asked for first.
- D. A new selection store slice or event bus. Rejected: the store mirror plus a send-time pull is the house pattern (`activeNoteRef`, the open-tabs block); a second reactive channel is a second selection model.
- E. `@selection` as a typed composer token. Deferred (a later addition if asked): with auto-attach and the pin, every path to the feature is already covered; the spec's `@`-menu change would be token, menu and pill work for no new capability.

## Decision Outcome

Chosen: **A**, with the user (2026-11-30).

### The core seam (the "editor selection hook")

`storeSyncExtension` reports the selection range alongside the caret it already reports (same `selectionSet` update, same swap-skip rules: "writer" transactions are restores, not moves), and the editor store keeps it per open file. `editor-api.ts` gains one getter:

```ts
getActiveSelection(): { path: string; fromLine: number; toLine: number; text: string } | null
```

null unless the **active** tab's live editor currently holds a non-collapsed selection (a stale entry from a tab switched away must not survive the switch). The text and lines come from the in-memory document — unsaved edits count, the same decision the open-tabs block made. Core learns nothing about the agent.

### The auto path (the active note)

In `contextForSend` (`agent-store.ts`, the one place refs are assembled), after the active-note ref: when `agent.attach-selection` is on (new setting, default on, mirroring `agent.attach-active-note`), the active note is attached, and `getActiveSelection()` matches the active note's path, append a `selection` ref. Live-resolved at send: edits and renames between composing and sending are followed; the existing save-first path keeps the note's disk text equal to the in-memory text the lines were computed from, so the agent's later Read lands on the same lines. Whole selections ship however long (the user chose them deliberately; the chip shows the ~token estimate).

### The pin path (any note, multiple at once)

The `agent.context` service gains `attachSelection(sel)` (extending `AgentContextService` in `api.ts`, implemented in `service.ts` over the same draft-mention machinery as `attachNotes`, pane shown). The agent contributes an `editor-body` menu item — "Add selection to chat", offered when the right-clicked editor has a non-collapsed selection — that snapshots the selection into the active chat's draft. A pin is a **snapshot** (what the user saw when pinning is what is sent), not a live ref; several pins stack, from several notes. Pinned refs are per-message (consumed on send like other mentions) and removable from their chips.

### The visibility (UX clarity)

The chip row (`context-chips.tsx`) shows the live selection of the active note (labelled `Name L12-18`, ~tokens, clickable to open the note) and one chip per pin. Removing the live chip skips the selection for **that message only** (a per-message draft flag, reset on send); the next send re-attaches if a selection still exists — it is live editor state, not sticky context (the user's choice; matches the spec's "lifetime: message"). Removing a pinned chip removes the pin from the draft.

### The transcript blockquote (what the sent message shows)

A user message that carries selection refs renders each one as a **blockquote** above the typed text — the selected text quoted, labeled with the note name and lines (clickable: opens the note), styled with the transcript's existing quote look. Multiple selections stack as multiple blockquotes, the typed message under them. The blockquote is _rendered structure_: the note and the card keep the text as typed (spec 5 pins that); the quote is derived from the message's refs, which `renderUserMessage(text, context)` already receives.

To survive a chat reopen, the chat note stores the quoted text: a Writer-owned per-message block beside the `> context:` line (which keeps naming what was attached, never contents — the new block is the one place selection contents live). One builder renders the block for both the card and the note writer, so the transcript and the stored note cannot drift. Chats saved before this change have no such block and render as today (no quote, the `> context:` line unchanged).

### Consequences

- Good: zero contract, prompt-format, chat-note or backend work (all exists); the feature is one producer plus visibility; the agent feature stays the only thing that knows the policy; other surfaces can pin later through the same service.
- Good: backend-neutral by construction — the selection text and lines are in the message text (`<references>` footer), what every backend already receives.
- Good: the transcript shows exactly what the agent was told (same ref, same text), so "clear UX" is structural, not a second description to keep in sync.
- Bad: a pin can go stale if the note is edited after pinning (snapshot semantics; the chip shows what was pinned — an explicit act, accepted).
- Bad: the auto path depends on the active-note attachment (the user's "if the active note is present"); a selection in a note that is not the active one is never automatic — by design, the pin is its path.

## Implementation Plan

- **Core seam** (`apps/desktop/src/`): `components/editor-area/editor-extensions.ts` (`storeSyncExtension` also reports `selection.main` from/to, clearing on collapse; the same `isSwap` skip), `stores/editor-store.ts` (per-file selection entry alongside `cursorPos`, cleared when its view unmounts so a switched-away tab cannot leak a stale selection), `hooks/editor-api.ts` (`getActiveSelection()` computing path, lines and text from the in-memory doc, `toVaultRelative` at the caller). No other core file changes.
- **Agent feature** (`apps/desktop/features/agent/`): `web/stores/agent-store.ts` (`contextForSend` gains the selection ref after the active note; a `selectionRemoved` per-message draft flag consumed on send), `web/api.ts` + `web/service.ts` (`attachSelection`), `web/index.ts` (`contributes.menus["editor-body"]`: "Add selection to chat" when the view's selection is non-collapsed — pattern: `features/tables/web/index.ts`; add the menu id to `feature.json` `contributes.menus`), `web/components/context-chips.tsx` (live chip + pinned chips), a small `web/lib/` helper for the selection→ref shape if one is needed (do not duplicate `contextRefLabel`). Settings: `agent.attach-selection` in `features/agent/settings.schema.json` (default true, global scope, terse label "Selection", one-line description).
- **Do NOT regenerate bindings**: the Rust `ContextRef::Selection` variant already exists; `web/bindings.ts` is generated and already carries it. No Rust changes at all — verify with `cargo test`.
- **Goldens**: add a selection case to `shared/agent-prompt-golden.json` (both the TS `agent-prompt.test.ts` and the Rust `prompt_golden_cases_reach_stdin_verbatim` read it — the Rust test will pick the case up with no Rust edit).
- **The transcript blockquote**: `web/components/message-text.tsx` (`renderUserMessage` renders each selection ref of the user message as a labeled blockquote above the typed text; reuse the existing quote styling and `vaultLinkHandlers` for the label) and `web/lib/chat-note.ts` (a Writer-owned per-message block stores the quoted text next to the `> context:` line; `parseSection` round-trips it; one shared builder produces the block for both the card and the note so they cannot drift; a chat saved before this change parses unchanged and renders without the quote).
- **Spec**: `SPECs/native-agent-spec.md` — make section 5's Selection row describe the shipped behaviour (auto path, the pin, the per-message remove, the setting) and remove 3.11's "`@selection` is not offered yet (no editor selection hook)" sentence, replacing it with the hook's one-line description; extend the section 5 UI sentence for the two chip kinds.
- **Docs in the same change**: `CHANGELOG.md` one user-visible line; `TODOS.md` a "Check in a real window" item naming the behaviour. No keyboard-shortcut change (right-click and service only).
- **Watch-outs**: the active note is saved first on send (spec 5) — confirm the save happens before `agent_send` so the pinned/auto lines match disk; the transcript keeps the text as typed plus resolved refs (spec 5 "What is stored") — a selection ref joins the `> context:` line the chat note already writes; `contextForSend` is exported and unit-tested today — extend its tests rather than forking them.
- **Tests**: jsdom — the mirror (selection reported, collapsed clears, swap-skip), `getActiveSelection()` (lines and text from the in-memory doc, stale-after-switch is null), `contextForSend` (auto attach with the active note, off without, setting off, per-message removal), the pin flow through `attachSelection` (snapshot into the draft, pane shown, consumed on send), chips render (live + pins, labels, remove), the menu item (offered only with a non-collapsed selection), no core import of the agent feature (boundary guard). Golden: the selection footer case.

## Verification

- [ ] `vp check` and `vp test` green from `apps/desktop`; `cargo test && cargo fmt --check && cargo clippy` green from `apps/desktop/src-tauri` (expect no Rust change; the golden case must pass on both sides).
- [ ] Select text in the active note, send: the message card shows the blockquote (label `Name L12-18`, clickable, the quoted text) with the typed message under it, and the footer carries `- selection in @path, lines X-Y:` with the quoted text; the chip showed it before send and "Preview exact text" matches; with the opencode backend the same message text arrives.
- [ ] Reopen the chat from its note: the same blockquotes render from the stored block; a chat saved before this change renders as today.
- [ ] Pin from a second note (right-click → "Add selection to chat"), send: both selections in the footer; removing either chip works per message.
- [ ] No selection or a collapsed one: nothing attaches, no chip, footer unchanged.
- [ ] `agent.attach-selection` off: no auto path; pins still work (they are explicit acts).
- [ ] A real window: the chip row's look, the right-click item's placement, a send with a large selection.

## More Information

- 2026-11-30 (implementation): the "per-message block beside the `> context:` line" was revised on implementation. Rust's chat-note reader (`agent/chat_store.rs`, `parse_section`) folds any unrecognized trailing comment into `Turn.text`, which feeds both the replay seed and the automatic-title input — a sibling quote block would have shipped quoted note text to both. The shipped form carries the quotes in the existing `writer:msg` comment's Writer-owned `selections` key, which Rust ignores (and `bound_note` preserves verbatim when trimming). The "one builder" goal is realized as one card renderer plus one mapping pair (`selectionQuotes`/`selectionRefs` in `chat-persist.ts`/`chat-from-note.ts`) that round-trips the stored shape, so the transcript and the note cannot drift. Spec sections 5 and 9 describe the shipped shape. Reviewer-verified (2026-11-30).
- 2026-11-30 (implementation): the spec's "Writer saves first" row was a claim without code; the implementation adds the flush (`flushSave` in `deliver`, the save engine's own one write path, dirty-gated and failure-tolerant) before `agent_send`, so the selection's line numbers match what the agent reads from disk. Reviewer-verified.
- Related: `2026-11-17-build-first-party-features-as-built-in-plugins-...` (the `agent.context` service pattern), `2026-11-20-let-features-cooperate-through-owned-points-optional-services-and-rare-requires.md` (a pin through a service, not an import), `SPECs/native-agent-spec.md` section 5 (the ledger this completes).
- 2026-11-30 (extension): dragging selected editor text onto the composer pins it through the same entry, with the lines taken at dragstart: [2026-11-30-drag-editor-text-into-the-agent-chat-as-a-pinned-selection.md](2026-11-30-drag-editor-text-into-the-agent-chat-as-a-pinned-selection.md).
- 2026-11-30 (multiple ranges): the maintainer asked to "select multiple snippets in the same file by keeping Cmd or Ctrl down" and see them "as different blockquotes". Decision: the active selection is a **list of non-empty ranges**, a single range being a list of one, with one path for both. The editor allows several ranges (`EditorState.allowMultipleSelections`, `multiRangeSelection` in `editor-extensions.ts`) and adds one on a click or drag with the platform modifier (Cmd on macOS, Ctrl elsewhere: `hasPlatformModifier` in `link-activation.ts`, the rule the links use). A press on a link stays the link's: the link binding claims it on mousedown, so the link opens and no range is added; anywhere else the modifier press adds a range (rule written in spec 3.11). The store mirrors `selections` (`updateSelections`, document order, empty ranges dropped by `nonEmptyRanges`); `selectionsOf(path, content, ranges)` is the one computation of the ranges' lines and text (clamped, one forward pass), used by `openFileSelections`, the pin builder and the drag source. `getActiveSelections()` feeds `contextForSend`: one `selection` ref per range in document order (a ref is identified by `contextRefKey`: file, lines **and text**, because a Markdown paragraph is one line and two snippets of it must stay two; identical ranges collapse, first wins, as a pin of the same range does; the footer dedupes by the same key), each with its own chip (removable alone: `Draft.removedSelections` replaces the single `selectionRemoved` flag) and its own transcript blockquote; the footer has one `selection in @path, lines X-Y:` entry per range (the prompt format is unchanged, so the golden needed no case). "Add selection to chat" and a drag pin every range (`attachSelections`, the drag MIME carries the list); the `writer:msg` comment already stored a list, so a reopened chat redraws each. Rejected: a single merged ref spanning the ranges (wrong lines, and it would quote the text between them).
- 2026-11-30 (range cap): `Mod-d` and `Mod-Shift-l` can make thousands of ranges, so one named cap, `MAX_SELECTION_RANGES` (20, `editor-api.ts`), bounds what a message carries, enforced once in the agent: `contextForSend` keeps at most 20 selection refs over live ranges plus pins (when they exceed it none of the live ones ride, the chip row says "25 ranges: none sent (max 20)", the send shows "At most 20 selections per message"; a huge live selection is refused by its range count before any line is computed), and `attachSelectionsToDraft` refuses a pin that would exceed it with the same notice. The sources pass everything through (the right-click item stays visible and its pin shows the notice); a drag of more ranges carries a marker flavour so the composer claims the drop, inserts nothing and shows the notice. Lines are counted in one forward pass (`selectionsOf`). The chip row subscribes to the selection list's identity (it changes only when the selection does), not to the document.
