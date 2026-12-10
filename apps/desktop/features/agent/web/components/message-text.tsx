import { useLayoutEffect, useMemo, useRef } from "react";
import type { ContextRef } from "@features/agent/web/lib/events";
import { renderAgentMarkdown } from "@features/agent/web/lib/markdown";
import { pillFor, type PillModel } from "@features/agent/web/lib/pill";
import { tokenizeMessage } from "@features/agent/web/lib/trigger";
import { useMarkdownHost } from "./markdown-host";
import { mountPill } from "./pill-view";

// Private-use characters carry a token through the Markdown pass (no Markdown meaning, not
// punctuation, so emphasis around a pill still pairs up).
const OPEN = "";
const CLOSE = "";
const MARKER = new RegExp(`${OPEN}(\\d+)${CLOSE}`, "g");
const escapeHtml = (s: string) =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

export type UserMessageHtml = { html: string; pills: PillModel[] };

/**
 * The user's message as sanitised Markdown HTML with an empty `<span data-pill-slot="n">` where
 * each `@ref` / `/skill` token was (found by the composer's own tokenizer). The tokens never go
 * through Markdown, so a path with `_` or `*` stays intact; a token inside bold, a list item, a
 * quote or a code span is still a pill (the same textual rule the composer uses). A single newline
 * is a line break, as typed.
 */
export function renderUserMessage(text: string, context: readonly ContextRef[]): UserMessageHtml {
  const pills: PillModel[] = [];
  const raws: string[] = [];
  let source = "";
  // [offset in `source`, offset in `text`, length in `source`, length in `text`] per segment
  const spans: [number, number, number, number][] = [];
  let original = 0;
  for (const seg of tokenizeMessage(text)) {
    const from = source.length;
    if (seg.kind === "text") {
      source += seg.text;
      spans.push([from, original, seg.text.length, seg.text.length]);
      original += seg.text.length;
    } else {
      source += `${OPEN}${pills.length}${CLOSE}`;
      pills.push(pillFor(seg, { refs: context }));
      raws.push(seg.raw);
      spans.push([from, original, source.length - from, seg.raw.length]);
      original += seg.raw.length;
    }
  }
  /** An offset in the rendered source back to `text` (a pill is one unit). */
  const sourceOffset = (n: number) => {
    const span = spans.filter(([from]) => from <= n).pop();
    if (!span) return n;
    const [from, orig, len, origLen] = span;
    return len === origLen ? orig + (n - from) : orig + (n > from ? origLen : 0);
  };
  const html = renderAgentMarkdown(source, { breaks: true, sourceOffset })
    .split(/(<[^>]*>)/)
    .map((part) =>
      part.startsWith("<")
        ? part.replace(MARKER, (_, i: string) => escapeHtml(raws[Number(i)] ?? ""))
        : part.replace(
            MARKER,
            (_, i: string) =>
              `<span data-pill-slot="${i}" data-md-raw="${escapeHtml(raws[Number(i)] ?? "")}"></span>`,
          ),
    )
    .join("");
  return { html, pills };
}

const USER_CACHE_MAX = 120;
/** Rendered user messages, kept across remounts (a chat tab switched away and back): keyed by the
 *  text and the refs it resolved against, sanitised output only, oldest out first. */
const rendered = new Map<string, UserMessageHtml>();

/** Empties the cache: tests only. */
export const resetUserMessageCache = () => rendered.clear();

export function renderUserMessageCached(
  text: string,
  context: readonly ContextRef[],
): UserMessageHtml {
  const key = `${JSON.stringify(context)}\u0000${text}`;
  const hit = rendered.get(key);
  if (hit) return hit;
  const out = renderUserMessage(text, context);
  if (rendered.size >= USER_CACHE_MAX) rendered.delete(rendered.keys().next().value!);
  rendered.set(key, out);
  return out;
}

/**
 * The user's message with Markdown rendered in the transcript's typography (`.agent-markdown`,
 * the editor's heading scale, code, quote, list and link looks) and its `@refs` and `/skills` as
 * inline pills, drawn by the composer's own pill (`pillFor` + `createPillElement`), so the sent
 * message looks like the draft did. A note pill opens the note, `@activenote` the note that was
 * active when the message was sent (the chat note's `active-note` ref). A folder or a token
 * without a note to open is not a button.
 */
export function MessageText({ text, context }: { text: string; context: readonly ContextRef[] }) {
  const { html, pills } = useMemo(() => renderUserMessageCached(text, context), [text, context]);
  const host = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    host.current?.querySelectorAll<HTMLElement>("[data-pill-slot]").forEach((slot) => {
      const model = pills[Number(slot.dataset.pillSlot)];
      if (model) mountPill(slot, model, true);
    });
  }, [html, pills]);
  const buttons = useMarkdownHost(host, text, html);
  return (
    <>
      <div
        ref={host}
        className="agent-markdown"
        // Sanitised by renderAgentMarkdown; the only markup added after is the pill slots.
        dangerouslySetInnerHTML={{ __html: html }}
      />
      {buttons}
    </>
  );
}
