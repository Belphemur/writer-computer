import { useState, type ReactNode } from "react";

/** The work a form has under way and what went wrong with the last one. One at a time: a second
 *  click does nothing. The pending state ends on every path, as the work itself does. */
export function useWork() {
  const [pending, setPending] = useState<{ says: string | null } | null>(null);
  const [problem, setProblem] = useState<string | null>(null);

  /** Runs `work`; the confirming button says `says` meanwhile. Resolves true when it did not fail. */
  async function run(
    says: string | null,
    work: () => Promise<unknown>,
    textOf: (e: unknown) => string,
  ): Promise<boolean> {
    if (pending) return false;
    setPending({ says });
    setProblem(null);
    try {
      await work();
      return true;
    } catch (e) {
      setProblem(textOf(e));
      return false;
    } finally {
      setPending(null);
    }
  }
  return { busy: pending !== null, says: pending?.says ?? null, problem, setProblem, run };
}

/** What every form of the window has: a title, what went wrong, Cancel and one confirming button.
 *  Cancel and Escape never wait for work under way. */
export function EntryFrame({
  title,
  work,
  action,
  ready = true,
  onAction,
  onCancel,
  children,
}: {
  title: ReactNode;
  work: ReturnType<typeof useWork>;
  /** What the confirming button does, and whether it can be pressed yet. */
  action: string;
  ready?: boolean;
  onAction: () => void;
  onCancel: () => void;
  children: ReactNode;
}) {
  return (
    // focusable, so Escape is heard after a click beside the fields
    <main
      className="entry"
      tabIndex={-1}
      onKeyDown={(e) => {
        if (e.key === "Escape") onCancel();
      }}
    >
      <h1>{title}</h1>
      {children}
      {work.problem && (
        <p className="problem" role="alert" data-entry-problem>
          {work.problem}
        </p>
      )}
      <div className="actions">
        <button type="button" onClick={onCancel}>
          Cancel
        </button>
        <button type="button" className="primary" disabled={work.busy || !ready} onClick={onAction}>
          {work.says ?? action}
        </button>
      </div>
    </main>
  );
}

/** A rejection's text: Tauri rejects with the command's error as a string (never a value). */
export const messageOf =
  (fallback: string, text: (e: unknown) => string) =>
  (e: unknown): string =>
    typeof e === "string" && e ? text(e) : fallback;
