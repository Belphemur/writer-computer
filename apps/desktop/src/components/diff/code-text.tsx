import { useState } from "react";
import { markedPieces, useLineHighlighter, type HighlightSpan } from "@/lib/code-highlight";
import { PAGE_ROWS } from "@/lib/text-diff";
import { splitHidden } from "@/lib/visible-chars";

/** A piece of text with its hidden characters made visible (`lib/visible-chars.ts`). */
function Revealed({ text }: { text: string }) {
  const pieces = splitHidden(text);
  if (pieces.every((p) => !p.mark)) return <>{text}</>;
  return (
    <>
      {pieces.map((p, i) =>
        p.mark ? (
          <span
            key={i}
            data-hidden-char
            title="Hidden character"
            className="rounded bg-[var(--danger-soft)] px-0.5 text-[10px] text-[var(--danger)]"
          >
            {p.mark}
          </span>
        ) : (
          p.text
        ),
      )}
    </>
  );
}

/** `text` with its syntax colour (the spans of `lib/code-highlight.ts` as classed pieces) and
 *  its hidden characters shown as marks. */
export function MarkedText({ text, spans }: { text: string; spans?: readonly HighlightSpan[] }) {
  if (!text) return <> </>;
  if (!spans || spans.length === 0) return <Revealed text={text} />;
  return (
    <>
      {markedPieces(text, spans).map((p, i) =>
        p.cls ? (
          <span key={i} className={p.cls}>
            <Revealed text={p.text} />
          </span>
        ) : (
          <Revealed key={i} text={p.text} />
        ),
      )}
    </>
  );
}

/** A file's text as is, in colour when its language is known (`fileName`): the view of a new
 *  file, the same colouring as the diff, none of its rows. At most `PAGE_ROWS` lines at a time
 *  behind "Show more", and only the lines shown are coloured. */
export function CodeText({
  text,
  fileName,
  label,
  className = "max-h-56",
}: {
  text: string;
  fileName: string;
  label: string;
  className?: string;
}) {
  const highlight = useLineHighlighter(fileName, text);
  const [limit, setLimit] = useState(PAGE_ROWS);
  const lines = (text.endsWith("\n") ? text.slice(0, -1) : text).split("\n");
  return (
    <div
      role="group"
      aria-label={label}
      data-code-text
      data-code-highlight
      tabIndex={0}
      className={`${className} overflow-auto rounded-md bg-[var(--surface-subtle)] px-2 py-1.5 font-[var(--mono-font)] text-[11.5px] leading-snug`}
    >
      {lines.slice(0, limit).map((line, i) => (
        <div key={i} className="break-words whitespace-pre-wrap">
          <MarkedText text={line} spans={highlight?.(i)} />
        </div>
      ))}
      {lines.length > limit && (
        <button
          type="button"
          onClick={() => setLimit((n) => n + PAGE_ROWS)}
          className="block w-full py-1 text-left text-[11px] text-text-muted underline hover:text-text-primary"
        >
          Show more
        </button>
      )}
    </div>
  );
}
