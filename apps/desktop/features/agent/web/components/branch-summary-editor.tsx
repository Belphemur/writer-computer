import { useEffect, useRef, useState } from "react";

/** The inline editor of a branch summary chip: the whole text in a textarea, Save keeps the edit,
 *  Cancel (or Escape) keeps what the chip had. Read, edit, then send. */
export function BranchSummaryEditor({
  text,
  onSave,
  onCancel,
}: {
  text: string;
  onSave: (text: string) => void;
  onCancel: () => void;
}) {
  const [value, setValue] = useState(text);
  const ref = useRef<HTMLTextAreaElement>(null);
  useEffect(() => ref.current?.focus(), []);
  const empty = value.trim() === "";
  return (
    <div data-agent-branch-editor className="px-3 pt-2">
      <textarea
        ref={ref}
        value={value}
        aria-label="Summary"
        rows={10}
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            onCancel();
          }
        }}
        className="max-h-72 w-full resize-y rounded-md border border-[var(--line-subtle)] bg-[var(--surface-card)] p-2 text-[12.5px] leading-relaxed text-text-primary"
      />
      <div className="mt-1 flex justify-end gap-1.5 text-[11.5px]">
        <button
          type="button"
          onClick={onCancel}
          className="rounded-md px-2 py-0.5 text-text-secondary hover:bg-[var(--item-hover-bg)]"
        >
          Cancel
        </button>
        <button
          type="button"
          disabled={empty}
          onClick={() => onSave(value)}
          className="rounded-md bg-[var(--surface-subtle)] px-2 py-0.5 font-medium text-text-primary hover:bg-[var(--item-hover-bg)] disabled:opacity-50"
        >
          Save
        </button>
      </div>
    </div>
  );
}
