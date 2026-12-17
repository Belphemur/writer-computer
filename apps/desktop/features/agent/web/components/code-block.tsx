import { useState } from "react";

/** A text over this many lines shows its head with "Show all" (spec 3.5). */
const MAX_LINES = 2000;
const HEAD_LINES = 500;

/** Code block that shows the first 500 lines of a >2,000 line text with "Show all" (spec 3.5). */
export function CodeBlock({ text, label }: { text: string; label: string }) {
  const [all, setAll] = useState(false);
  const lines = text.split("\n");
  const cut = !all && lines.length > MAX_LINES;
  return (
    <div>
      <pre
        aria-label={label}
        tabIndex={0}
        className="max-h-64 overflow-auto rounded-md bg-[var(--surface-subtle)] p-2 font-[var(--mono-font)] text-[12px] leading-snug whitespace-pre-wrap break-words text-text-secondary"
      >
        {cut ? lines.slice(0, HEAD_LINES).join("\n") : text}
      </pre>
      {cut && (
        <button
          type="button"
          onClick={() => setAll(true)}
          className="mt-1 text-[11px] text-text-muted underline hover:text-text-primary"
        >
          Show all {lines.length} lines
        </button>
      )}
    </div>
  );
}
