---
status: accepted
date: 2026-12-01
decision-makers: Writer maintainers
---

# Quote editor text inline in the chat composer, with a comment under each quote

## Context and Problem Statement

Dragging note text onto the composer (or "Add selection to chat") put a chip in the chip row ([2026-11-30 drag ADR](2026-11-30-drag-editor-text-into-the-agent-chat-as-a-pinned-selection.md), [2026-11-30 selection ADR](2026-11-30-send-the-editors-selection-to-the-agent-as-message-context.md)). The maintainer, on trying it (2026-12-01): "the dropping still not following the spec. It needs to be shown inline as a block in the chat so I can put a comment under it, so the agent know what part of the text has what comment for correction"; "right now it only adds a pill with the selected text, not the verbatim text with possibility to comment on it"; and "we're getting double selection then, because it keep the selection as part of the chip and when I drop I can see twice the same line number".

A chip names a selection but carries no place for a remark about it, so with several quotes the agent cannot tell which comment is about which part. The chip also doubled with the automatic chip of the live selection (same lines, twice).

## Decision Drivers

- A comment must sit next to the part it is about, in the order typed, and reach the agent in that order.
- One source of truth for the shape, shared by the composer, the prompt, the transcript, the chat note and the titles (DRY).
- A reopened chat renders the same message; older chats keep working.
- The text reaches the agent once, not once in the body and once in the footer.

## Considered Options

1. **Keep the pin chip, add a per-chip comment field.** A second input model beside the text; the order between comments and free text is lost.
2. **An inline quote: a blockquote in the draft text, drawn as a block widget in the composer.** The text carries the quote and the comment; the document is the one model.
3. **Insert the plain text of the selection with a header and no widget.** Works, but the user edits a raw `>` block, and nothing marks it as atomic.

## Decision Outcome

Chosen: **option 2.** A drop or "Add selection to chat" inserts one block per range into the composer text, at the drop point (else the caret of a focused composer, else the end):

```
> [from @Notes/a.md, lines 12-18]
> verbatim line
>
> verbatim line
<empty line, the caret lands here>
```

- **One module** `features/agent/web/lib/inline-quote.ts` (parse, split, format, insertion, map, strip, footer refs). A block ends at the first line that does not start with `>`; a second header starts a new block; a `>` line outside a block is the user's own Markdown quote. The header path is a mention token, so a path with spaces is quoted.
- **Composer.** A block widget (label that opens the note at the lines, the text clamped and scrollable, a remove button), atomic like a pill; tokens inside a block are never pills and never "not attached".
- **Prompt.** The body keeps the quotes where they were typed, headers made cwd-relative, a blank line between a quote and the comment under it; quote text is hidden from the tokenizer by a placeholder. The `<references>` footer gets one entry per block with path and lines and no text (`quoteRefs`), so the text reaches the agent once.
- **Transcript, chat note, titles.** The card splits the stored text with `splitQuotes` and interleaves quotes and comments. The note stores the text as typed (no new key); refs without text store no `selections` copy. Titles and previews strip the quotes (TS `stripQuotes`, Rust `title.rs`).
- **Duplicates and cap.** One dedupe in `liveSelections`: the live selection chip is dropped when a block or a pin carries the same path and lines. `MAX_SELECTION_RANGES` counts the blocks, the pins and the live ranges together.
- **Unchanged.** The automatic chip for the active note's live selection; pins already in a draft or a note still render and send as before.

### Consequences

- Good: the comment is next to its quote, in order; no doubled lines; one definition of the shape.
- Good: no new storage key, no Rust contract change (an empty `text` is a valid `selection` ref).
- Bad: the quote lives in the text, so editing the `>` lines by hand (only possible outside the widget, e.g. in the sent message copy) changes what is sent; a verbatim line that itself reads like a header (`[from @x, lines 1-2]`) opens a new block (known limit, noted in the module).

## Verification

Unit tests: `agent-inline-quote.test.ts` (format, parse, insertion), `agent-selection-drop.test.tsx` (drop point, caret, comment line, atomic delete, remove, interleaved card, cap, dedupe), the prompt golden `shared/agent-prompt-golden.json` (TS and Rust), `agent-chat-note.test.ts`, `agent-store.test.ts`, Rust `title.rs`. A real window checks the drop point, focus and the widget's look (TODOS.md).

## More Information

Supersedes the pin-as-chip part of both 2026-11-30 ADRs linked above (the pinned chip and `mentions` pins for dropped and "added" selections). Spec: [`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md) "Dragging editor text onto the composer", section 5 and 3.11.
