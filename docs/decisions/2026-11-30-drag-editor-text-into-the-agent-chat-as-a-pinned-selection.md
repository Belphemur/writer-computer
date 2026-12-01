---
status: accepted
date: 2026-11-30
decision-makers: Writer maintainers
---

# Drag editor text into the agent chat as a pinned selection

> Note 2026-12-01: the pin-as-chip part (a dropped or added selection becomes a chip in `draft.mentions`) is superseded in part by [Quote editor text inline in the chat composer, with a comment under each quote](2026-12-01-quote-editor-text-inline-in-the-chat-composer-with-a-comment-under-each-quote.md); the rest of this ADR stands.

## Context and Problem Statement

The maintainer asked (2026-11-30): "being able to drag and drop text from the file, and have them appear as blockquote with the chip that give the model the exact line number." This extends [2026-11-30-send-the-editors-selection-to-the-agent-as-message-context.md](2026-11-30-send-the-editors-selection-to-the-agent-as-message-context.md), which made "Add selection to chat" pin a selection (a chip before send, a labeled blockquote after, `selection in @path, lines X-Y:` plus the text in the message). Dragging selected text from a note onto the composer should do exactly that, with the same exact lines.

Today a text drag from a note carries only `text/plain`, so the composer's CodeMirror inserts the bare text: no path, no lines. The drop cannot recover them, since the drag leaves the editor with no note identity and the selection can change or the tab can switch before the drop is read.

## Decision Drivers

- DRY > SOLID > KISS: one pin path (`attachSelectionsToDraft`), one line computation (`selectionsOf`), one ref builder; the drop only calls them.
- Exact lines: the lines must be those of the document at the moment the drag began.
- Core stays ignorant of the agent; the agent stays free of editor internals; a drop into an editor must behave as before.
- Foreign drops (another app, plain text) and file drops keep today's behaviour.

## Considered Options

- A. **Chosen**: a custom MIME type set at dragstart by a small CodeMirror extension (`application/x-writer-editor-selection`: a list, one entry per selected range, each with path, 1-based lines from `selectionsOf` and the text), read at drop by the composer.
- B. Read the live selection at drop time (`getActiveSelections()`). Rejected: the selection is not the dragged range once the pointer has moved over another tab or window (CodeMirror may collapse it on dragend), a drag from a non-active pane has no active-selection to read, and a drop from another app would wrongly pin whatever is selected in the editor.
- C. A plain-text-only drop with no source. Rejected: the model gets no line numbers, which is the point of the request; the user would also lose the chip and the blockquote.
- D. A module-level "current drag" variable set at dragstart. Rejected: hidden shared state that leaks when the drag ends elsewhere; the drag's own `dataTransfer` is the payload that already travels with it.

## Decision Outcome

Chosen: **A**, with the user (2026-11-30).

- **Source on the drag.** `editorSelectionDragExtension` (`src/components/editor-area/editor-selection-drag.ts`, in `createEditorExtensions` next to `storeSyncExtension`) adds the `EDITOR_DRAG_MIME` flavour on `dragstart` for the non-empty ranges, computing lines with the one `selectionsOf` and reading the path from the `editorNotePath` facet. Over `MAX_SELECTION_RANGES` ranges it sets a marker flavour instead of the list: the composer claims the drop, inserts nothing and shows "At most 20 selections per message". It sets nothing when the note is outside the vault (a drop there could not pin it, so it stays a plain text drop) or when the drag target is a draggable element such as an image widget (CodeMirror then drags the widget, not the selection). It returns false, so CodeMirror still sets `text/plain` and moves or copies inside and between editors as before. The type, encoder and the validating reader live in `src/lib/editor-drag-source.ts` (core; the payload is core's `ActiveSelection`). Only note editors get it; the code editor has its own extension set, so a code file drag stays a plain text drop.
- **One pin path.** The agent's `selectionRefOf(sel, root)` (`features/agent/web/lib/selection.ts`) is the one ref builder behind the right-click pin (`selectionRefsOfView`) and the drop (`selectionRefsOfTransfer`); both end in `attachSelectionsToDraft`, one pin per range, the pin entry the `agent.context` service calls. Same chip, same blockquote, same message text; pinning the same snapshot twice is one pin.
- **The drop.** The composer box handles `dragover`/`drop` for a drag that carries the MIME (highlight through the existing `data-drop-active`), and the composer editor's drop handler claims such a drop so CodeMirror does not insert the text. A drop that cannot be pinned (a source from another vault) is not claimed: the text is inserted as plain text. The highlight counts dragenter/dragleave pairs so it does not flicker over children.
- **Foreign and file drops.** A drag without the MIME is untouched: text from another app or plain text is inserted by the composer editor as today; browser file drops go through the existing image handler, Finder files through `os-drop` and vault files from the sidebar through `vault-drop-target.ts` into `chat-image-target.ts`. None of those paths changed.

### Consequences

- Good: exact lines with no new store or shared state; the drop adds a reader, not a second pin model.
- Good: dropping into another note's editor still moves or copies, since the extra flavour is ignored there.
- Bad: dragging editor text onto the composer no longer inserts it as text; the user who wants the bare text copies and pastes (the pin is the intent here).
- Bad: the pin is a snapshot of the document at dragstart (like every pin); edits after are not followed.

## Implementation Plan

- `src/lib/editor-drag-source.ts` (MIME, encode, validating decode, `hasEditorDragSource`), `src/components/editor-area/editor-selection-drag.ts` and its registration in `editor-extensions.ts`.
- `features/agent/web/lib/selection.ts` (`selectionRefOf`, `selectionDropOf`), `components/composer.tsx` (drop handlers on the composer box, highlight) and `components/composer-extensions.ts` (claim the drop in the editor).
- Spec `SPECs/native-agent-spec.md` section 3.11; `CHANGELOG.md` one line; test `features/agent/tests/agent-selection-drop.test.tsx`.

## Verification

- [x] A drag from the editor carries path, 1-based lines and text, mid-line starts included; a collapsed selection adds nothing.
- [x] A drop on the composer pins with the exact lines (multi-line, mid-line start), through `attachSelectionsToDraft`; sending shows the blockquote and the `selection in @path, lines X-Y:` text.
- [x] A foreign text drop inserts plain text; a file drop is not a pin.
- [x] `vp check` and `vp test run features/agent tests/editor-selection.test.tsx` green.
- [ ] A real window: drag from a note to the composer (chip, highlight, no inserted text), drag within a note and into a second note (move and copy), drag from another app.

## More Information

- Several ranges (Cmd/Ctrl): the payload is a list; see the multiple ranges note in the selection ADR (More Information).
- Extends (does not supersede) [2026-11-30-send-the-editors-selection-to-the-agent-as-message-context.md](2026-11-30-send-the-editors-selection-to-the-agent-as-message-context.md).
- Spec: [`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md) section 3.11.

## Addendum 2026-12-01: the drop arrives by position, not as an HTML5 event

The first version read the drop from an HTML5 `drop` on the composer. In a real window that never happens: the window's native drag-drop is on, and wry's macOS webview answers every `draggingEntered` / `performDragOperation` itself (the Tauri handler always returns true), so the page gets no `dragenter`, `dragover` or `drop` for any drag, internal ones included (`SPECs/os-drop-spec.md` says the same for Finder files). Tauri reports such a drag as a drag-drop event with a position and no paths. Decision: keep `dragDropEnabled` (Finder drops need it) and route the drag by position. The source keeps the drag in flight (`activeEditorDrag`, set at dragstart, cleared at dragend); the OS drop dispatcher (`lib/os-drop.ts`), on a drop with no paths, hands it to the target under the point through an optional `dropEditorText`; the composer pins it with the same `pinDroppedSelections` the HTML5 handler calls. The order of WebKit's `dragend` and Tauri's drop event is not guaranteed (the drop is posted to the event loop, AppKit ends the source session in the same pass), so the drag outlives `dragend`: it is cleared at once only when `dropEffect` is "none" (Escape, a refused drop), every OS drop consumes it (one drag, one drop), and a 1.5 s timer after `dragend` clears it for a drop accepted outside the window. One debug log line per step (`editor drag: dragstart`, `dragend(effect)`, `os drop(paths:n)`; no text, no paths) shows the real order in the log. The HTML5 handlers stay for a webview that delivers them. Not seen in a real window.

Follow-up (TODOS.md): the root fix is a patched `tauri-runtime-wry` whose handler returns false for a pathless internal drag, which would also restore moving text inside a note; it needs its own ADR and the maintainer's approval.
