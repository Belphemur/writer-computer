/**
 * The one function that builds the prompt Claude receives (spec "What Writer sends"): the user's
 * text with each `@` reference kept inline in Claude Code's own syntax, then a compact
 * `<references>` block that ties the attached context to those tokens. Pure and golden-tested
 * (`shared/agent-prompt-golden.json`, also read by the Rust encoder test); the agent store sends
 * its result as `agent_send.text` and a "Preview exact text" view would show the same string.
 */
import shared from "@shared/agent-chat-files.json";
import type { ContextRef } from "./events";
import { formatQuote, isQuoteRef, mapQuotes, type Quote } from "./inline-quote";
import { isActiveNoteToken, mentionToken } from "./mentions";
import { openTabsBlock, type OpenTab } from "./open-tabs";
import { tokenizeMessage } from "./trigger";

/** The identity of a ref wherever refs are deduplicated (the send, the live chips, the footer): by
 *  path, except a selection, which is its file, line span and text. The text is part of it
 *  because a paragraph is one line, so two snippets of one paragraph differ by text alone; a pin
 *  and the live selection of the same range are equal and collapse. */
export function contextRefKey(r: ContextRef): string {
  if (r.kind === "selection") return `selection:${r.path}:${r.fromLine}-${r.toLine}:${r.text}`;
  if (r.kind === "branch-summary") return `branch-summary:${r.chatId}`;
  return `${r.kind}:${"path" in r ? r.path : JSON.stringify(r)}`;
}

export function contextRefLabel(ref: ContextRef): string {
  switch (ref.kind) {
    case "active-note":
    case "note":
    case "folder":
      return ref.path;
    case "selection":
      return `${ref.path}:${ref.fromLine}-${ref.toLine}`;
    case "branch-summary":
      return branchSummaryLabel(ref);
    case "tag":
      return `#${ref.tag.replace(/^#/, "")}`;
    case "property":
      return ref.value === null ? ref.name : `${ref.name}: ${ref.value}`;
    case "image":
    case "document":
    case "project-instructions":
      return ref.path;
    case "project-source":
      return ref.source.raw;
  }
}

/** The label of a branch summary chip and of its transcript quote: what it is, and whose. A
 *  replay says it is one (the agent could not write a summary). */
export function branchSummaryLabel(r: { title: string; replay: boolean }): string {
  return r.replay ? `Replay of ${r.title} (no summary)` : `Summary of ${r.title}`;
}

/** The file-name label of a vault-relative path (`Notes/a.md` → `a`), also what a chip shows for
 *  a note mention and the active note. The one label rule. */
export function selectionName(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1).replace(/\.md$/i, "");
}

/** `Name L12-18`: the label a selection chip and a transcript blockquote carry. */
export function selectionLabel(path: string, fromLine: number, toLine: number): string {
  return `${selectionName(path)} L${fromLine}-${toLine}`;
}

/** Rough size estimate: ceil(chars / 4), shown with "~", never as exact. */
export const estimateTokens = (chars: number): number => Math.ceil(chars / 4);

/** `path` (vault-relative) as the claude process sees it: relative to its cwd, which is the
 *  vault root or the chat's project folder. A path outside the project climbs with `../`
 *  (the vault root is an `--add-dir`), so an absolute home path is never sent. */
export function relativeToCwd(path: string, cwd: string | null): string {
  if (path.startsWith("/")) return path;
  const base = (cwd ?? "").split("/").filter(Boolean);
  const parts = path.split("/").filter(Boolean);
  let common = 0;
  while (common < base.length && common < parts.length && base[common] === parts[common]) common++;
  const out = [...Array<string>(base.length - common).fill(".."), ...parts.slice(common)].join("/");
  return out === "" ? "." : out;
}

export type PromptInput = {
  /** What the user typed (and what the transcript and the chat note keep). */
  text: string;
  refs: readonly ContextRef[];
  /** The chat's project folder (vault-relative), null at the vault root. */
  cwd: string | null;
  /** Skill names known for this chat; a `/name` in the middle of the text gets a line. */
  skills?: readonly string[];
  /** Editor tabs to report in an `<open-tabs>` footer (the store passes none when unchanged). */
  openTabs?: readonly OpenTab[];
};

// Private-use characters: no meaning to the tokenizer, never in a message.
const QUOTE_OPEN = "\uE100";
const QUOTE_CLOSE = "\uE101";

/** The block as the agent gets it: the header path relative to the cwd. A path that cannot be
 *  written again as a header (it could be read, so this is rare) keeps the block as typed: sending
 *  never throws. */
function quoteForPrompt(original: string, q: Quote, cwd: string | null): string {
  try {
    return formatQuote({ ...q, path: relativeToCwd(q.path, cwd) });
  } catch {
    return original;
  }
}

/** The footer's header and its two file lines, shared with Rust (`agent/files.rs`), which writes
 *  the same lines for a server's chats. */
const REFERENCES = shared.references;

/**
 * Text sent to claude. Without a reference worth reporting it is `text` unchanged.
 *
 * - A token that matches an attached note or folder (by the readable label its pick put in the
 *   text, or by path) is rewritten to the note's full path in the cwd-relative form Claude Code resolves itself (quoted when it has spaces); it is expanded by
 *   the CLI (verified: file contents, folder listing). `@activenote` becomes the active note's
 *   path, resolved now from `refs` (no active-note ref: it stays literal and has no entry).
 * - Then, unless the text starts with a `/command` (Claude Code expands it only at the very
 *   start, and a block after it would become its arguments), a `<references>` block lists every
 *   attached ref once by the same token, with its kind. Nothing is inlined in the footer except a
 *   selection's quoted text; an inline quote (`inline-quote.ts`) stays in the body where it was typed
 *   with a cwd-relative header and a blank line before the comment under it, and its footer entry
 *   (empty `text`) names the file and lines only. A mid-message `/skill` that is a known skill gets a line (the CLI does not
 *   expand it there).
 * - Then, with `openTabs`, an `<open-tabs>` block (see `open-tabs.ts`) under the same
 *   leading-command rule.
 */
export function buildPrompt({ text, refs, cwd, skills = [], openTabs = [] }: PromptInput): string {
  const sentToken = (path: string) => mentionToken(relativeToCwd(path, cwd));
  const tokenFor = new Map<string, string>();
  const entries = new Map<string, string>();
  let activeToken: string | null = null;
  const add = (key: string, line: string) => {
    if (!entries.has(key)) entries.set(key, line);
  };
  for (const r of refs) {
    switch (r.kind) {
      case "active-note": {
        const token = sentToken(r.path);
        activeToken ??= token;
        tokenFor.set(r.path, token);
        add(token, `- ${token} (active note: the note open in Writer)`);
        break;
      }
      case "note":
      case "folder": {
        const token = sentToken(r.path);
        // the token the pick put in the text (its readable label) and the plain path both map
        // to this ref; the label is never guessed from other refs
        if (r.label) tokenFor.set(r.label, token);
        if (!tokenFor.has(r.path)) tokenFor.set(r.path, token);
        add(token, `- ${token} (${r.kind})`);
        break;
      }
      case "selection": {
        const token = sentToken(r.path);
        if (isQuoteRef(r, text)) {
          // an inline quote: its text is in the body, the footer names the file and lines only
          add(
            contextRefKey(r),
            `- selection in ${token}, lines ${r.fromLine}-${r.toLine} (quoted in the message)`,
          );
          break;
        }
        const quoted = r.text.split("\n").map((l) => `  ${l}`);
        add(
          contextRefKey(r),
          [`- selection in ${token}, lines ${r.fromLine}-${r.toLine}:`, ...quoted].join("\n"),
        );
        break;
      }
      case "branch-summary": {
        // the parent's summary (or the replay that stands in for it): the one thing besides a
        // selection that is quoted in the footer, so the new agent starts with it
        const quoted = r.text.split("\n").map((l) => `  ${l}`);
        add(
          contextRefKey(r),
          [
            `- ${r.replay ? "replay" : "summary"} of the earlier chat "${r.title.replace(/"/g, "'")}" (this chat branched from it):`,
            ...quoted,
          ].join("\n"),
        );
        break;
      }
      case "image": {
        // sent natively as an image block too; the line is how the model (and a later turn, which
        // no longer carries the pixels) can name and re-read the file
        const token = sentToken(r.path);
        add(
          `image:${token}`,
          REFERENCES.image.replace("{token}", () => token),
        );
        break;
      }
      case "document": {
        // sent natively as a document block too; the line lets a later turn name and re-read it
        const token = sentToken(r.path);
        add(
          `document:${token}`,
          REFERENCES.document.replace("{token}", () => token),
        );
        break;
      }
      case "tag": {
        const tag = `#${r.tag.replace(/^#/, "")}`;
        add(`tag:${tag}`, `- ${tag} (notes with this tag)`);
        break;
      }
      case "property":
        add(`property:${contextRefLabel(r)}`, `- ${contextRefLabel(r)} (notes with this property)`);
        break;
      default:
        break; // project instructions and sources are attached by the system, not per message
    }
  }

  // Inline quotes are set aside behind a placeholder so the tokenizer never reads their text (a
  // `@` or `/` in a quoted line is not a reference), and come back with cwd-relative headers.
  const quotes: string[] = [];
  const masked = mapQuotes(text, (q) => {
    quotes.push(quoteForPrompt(text.slice(q.from, q.to), q, cwd));
    return `${QUOTE_OPEN}${quotes.length - 1}${QUOTE_CLOSE}`;
  });
  const known = new Set(skills.map((s) => s.toLowerCase()));
  const segments = tokenizeMessage(masked);
  let leadingCommand = false;
  const sent = segments
    .map((seg) => {
      if (seg.kind === "slash") {
        if (seg.atStart) leadingCommand = true;
        else if (known.has(seg.name.toLowerCase()))
          add(
            `skill:${seg.name.toLowerCase()}`,
            `- /${seg.name} (skill, not expanded mid-message: invoke it with the Skill tool)`,
          );
        return seg.raw;
      }
      if (seg.kind === "text") return seg.text;
      if (isActiveNoteToken(seg)) return activeToken ?? seg.raw;
      return tokenFor.get(seg.path) ?? tokenFor.get(seg.path.replace(/\/$/, "")) ?? seg.raw;
    })
    .join("")
    // a blank line separates a quote from the comment under it
    .replace(
      new RegExp(`${QUOTE_OPEN}(\\d+)${QUOTE_CLOSE}(\\n*)`, "g"),
      (_, i: string, nl: string) => `${quotes[Number(i)]}${nl ? "\n\n" : ""}`,
    );

  if (leadingCommand) return sent;
  const blocks: string[] = [];
  if (entries.size > 0)
    blocks.push(
      `<references>\n${REFERENCES.header}\n${[...entries.values()].join("\n")}\n</references>`,
    );
  const tabsBlock = openTabsBlock(openTabs);
  if (tabsBlock) blocks.push(tabsBlock);
  return blocks.length === 0 ? sent : `${sent}\n\n${blocks.join("\n\n")}`;
}
