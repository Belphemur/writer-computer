import { memo, useLayoutEffect, useMemo, useRef } from "react";
import {
  MD_RANGE_ATTR,
  mdRange,
  renderAgentMarkdownBlocks,
} from "@features/agent/web/lib/markdown";
import { syncBlocks } from "@features/agent/web/lib/sync-blocks";
import type { TextBlock } from "@features/agent/web/lib/transcript";
import { useMarkdownHost } from "./markdown-host";

const THROTTLE_MS = 120;
/** Live blocks: last markdown pass per block id (spec 3.5: at most one pass per 120 ms). */
const live = new Map<string, { at: number; len: number; blocks: string[] }>();
/** A finished block's rendered parts, kept for as long as the block object lives: leaving a chat
 *  tab and coming back (or scrolling an old page out and in) renders no Markdown again. Only
 *  sanitised output. */
const finished = new WeakMap<object, string[]>();

/** Empties the live-pass table: tests only. */
export const resetLiveBlocks = () => live.clear();

const escapeText = (s: string) =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

/** The pass for a streaming block, one sanitised string per top-level block (a finished block
 *  keeps its string from pass to pass, so its node is kept): markdown up to the last pass, plain
 *  pre-wrapped tail after. */
export function liveParts(block: Pick<TextBlock, "id" | "text">, now: number): string[] {
  let entry = live.get(block.id);
  if (!entry || (now - entry.at >= THROTTLE_MS && entry.len !== block.text.length)) {
    entry = { at: now, len: block.text.length, blocks: renderAgentMarkdownBlocks(block.text) };
    live.set(block.id, entry);
  }
  const tail = block.text.slice(entry.len);
  if (!tail) return entry.blocks;
  const span = `<span ${MD_RANGE_ATTR}="${mdRange(entry.len, block.text.length)}" style="white-space:pre-wrap">${escapeText(tail)}</span>`;
  const head = entry.blocks.slice(0, -1);
  const last = entry.blocks[entry.blocks.length - 1] ?? "";
  if (endsInOpenFence(block.text.slice(0, entry.len))) {
    const inCode = intoOpenCode(last, block.text.slice(0, entry.len), escapeText(tail));
    if (inCode !== null) return [...head, inCode];
  }
  return [...head, withTail(last, tail, span)];
}

/** [`liveParts`] as one string. */
export const liveHtml = (block: Pick<TextBlock, "id" | "text">, now: number): string =>
  liveParts(block, now).join("");

const FENCE = /^ {0,3}(`{3,}|~{3,})(.*)$/;

/** Whether `text` ends inside a fenced code block that is still open (CommonMark: a fence closes
 *  on a line of the same character, at least as long, with nothing after it). */
export function endsInOpenFence(text: string): boolean {
  let open: string | null = null;
  for (const line of text.split("\n")) {
    const m = FENCE.exec(line);
    if (!m) continue;
    const marker = m[1]!;
    if (open === null) {
      // a backtick fence's info string has no backtick
      if (marker[0] === "`" && m[2]!.includes("`")) continue;
      open = marker;
    } else if (marker[0] === open[0] && marker.length >= open.length && m[2]!.trim() === "") {
      open = null;
    }
  }
  return open !== null;
}

const OPEN_CODE_END = /\n<\/code><\/pre>\s*$/;

/** The tail of an open code block goes inside it, as code text: placed after the block, it showed
 *  under the block in prose type and jumped into it at the next pass (the stream jittered). marked
 *  ends code with a newline the source may not have yet, so the tail goes before that newline
 *  unless the rendered source already ended a line. `null` when the HTML has no such end. */
function intoOpenCode(html: string, rendered: string, escapedTail: string): string | null {
  const m = OPEN_CODE_END.exec(html);
  if (!m) return null;
  const at = rendered.endsWith("\n") ? m.index + 1 : m.index;
  return html.slice(0, at) + escapedTail + html.slice(at);
}

const OPEN_PARAGRAPH = /<\/p>\s*$/;
const OPEN_ITEM = /(<\/p>)?\s*<\/li>\s*<\/(?:ul|ol)>\s*$/;

/** Puts the plain tail inside the block it continues (the last paragraph or list item) instead
 *  of after it. `.agent-markdown > :last-child` has no bottom margin, so a tail placed after the
 *  block made that margin appear and vanish at every markdown pass: the stream bounced by 0.6em
 *  each 120 ms. Any other shape (a new block starts, a heading, a fence) keeps the tail after. */
function withTail(html: string, tail: string, span: string): string {
  const startsBlock = /^[ \t]*\n[ \t]*\n/.test(tail);
  if (!startsBlock) {
    const p = OPEN_PARAGRAPH.exec(html);
    if (p) return html.slice(0, p.index) + span + html.slice(p.index);
    const li = !tail.includes("\n") && OPEN_ITEM.exec(html);
    if (li) return html.slice(0, li.index) + span + html.slice(li.index);
  }
  return html + span;
}

/** The parts of a block of streamed text (assistant text, reasoning): throttled while it streams;
 *  final ones are rendered once per block object and forgotten by the live table. */
export function renderBlockParts(block: Pick<TextBlock, "id" | "text">, final: boolean): string[] {
  if (!final) return liveParts(block, Date.now());
  live.delete(block.id);
  let parts = finished.get(block);
  if (!parts) {
    parts = renderAgentMarkdownBlocks(block.text);
    finished.set(block, parts);
  }
  return parts;
}

/** [`renderBlockParts`] as one string. */
export const renderBlockHtml = (block: Pick<TextBlock, "id" | "text">, final: boolean): string =>
  renderBlockParts(block, final).join("");

/** Finished blocks render once per block object (`finished`) and are memoised through `memo`. The
 *  host's children are kept by block while text streams (`syncBlocks`): only the last block's node
 *  is replaced at each pass, so a table or code block above it is never rebuilt. */
export const AssistantText = memo(function AssistantText({ block }: { block: TextBlock }) {
  const parts = useMemo(() => renderBlockParts(block, block.final), [block]);
  const host = useRef<HTMLDivElement>(null);
  // before `useMarkdownHost`, which looks for the code blocks this puts in
  useLayoutEffect(() => {
    if (host.current) syncBlocks(host.current, parts);
  }, [parts]);
  const buttons = useMarkdownHost(host, block.text, parts);
  return (
    <>
      <div
        ref={host}
        data-agent-text
        data-streaming={!block.final || undefined}
        className="agent-markdown px-1 text-[14px] leading-relaxed text-text-primary"
      />
      {buttons}
    </>
  );
});
