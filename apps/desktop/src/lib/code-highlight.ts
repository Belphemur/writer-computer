import { useEffect, useState } from "react";
import { getService } from "@/lib/features/services";

/**
 * Syntax colour for text shown outside an editor (the diff component, a file on a review card).
 * The languages are the `code-files` feature's (`@codemirror/language-data`, picked by file
 * name): it registers the `code-files.highlight` service and loads the parsers lazily, so core
 * asks here and never imports it, and this module is light enough for the startup chunk. With
 * the feature off there is no service and the text stays plain.
 */

/** The service id the feature registers (`provides` in its manifest). */
export const CODE_HIGHLIGHT = "code-files.highlight";

/** A coloured stretch of one line (`from`/`to` are offsets in the line); `cls` is a `tok-*`
 *  class (`@lezer/highlight`'s `classHighlighter`) styled in `App.css` from the editor's tokens. */
export interface HighlightSpan {
  from: number;
  to: number;
  cls: string;
}

/** The spans of one line (0-based), worked out when asked: only the lines shown cost anything. */
export type LineHighlighter = (line: number) => readonly HighlightSpan[];

/** What the feature offers core. `null`: no language for that file name. */
export interface CodeHighlight {
  highlighter(fileName: string, text: string): Promise<LineHighlighter | null>;
}

/** The highlighter of `text`, `null` until it is ready and for good when there is no language or
 *  the feature is off. Starts when `fileName` is given; keyed on the text itself, never on a copy
 *  of it. */
export function useLineHighlighter(
  fileName: string | undefined,
  text: string,
): LineHighlighter | null {
  const [made, setMade] = useState<{ fileName: string; text: string; fn: LineHighlighter } | null>(
    null,
  );
  useEffect(() => {
    const service = fileName ? getService<CodeHighlight>(CODE_HIGHLIGHT) : undefined;
    if (!fileName || !service) return;
    let live = true;
    service
      .highlighter(fileName, text)
      .then((fn) => {
        if (live && fn) setMade({ fileName, text, fn });
      })
      // a parser that fails to load leaves the text plain, which is still correct
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [fileName, text]);
  return made && made.fileName === fileName && made.text === text ? made.fn : null;
}

/** `text` split on the spans of its line: `[text, class]` pieces covering all of it. Spans are
 *  clipped to `text` (a row of a diff may be cut shorter than its line). */
export function markedPieces(
  text: string,
  spans: readonly HighlightSpan[],
): { text: string; cls: string }[] {
  const out: { text: string; cls: string }[] = [];
  let at = 0;
  for (const s of spans) {
    const from = Math.max(s.from, at);
    const to = Math.min(s.to, text.length);
    if (to <= from) continue;
    if (from > at) out.push({ text: text.slice(at, from), cls: "" });
    out.push({ text: text.slice(from, to), cls: s.cls });
    at = to;
  }
  if (at < text.length) out.push({ text: text.slice(at), cls: "" });
  return out;
}
