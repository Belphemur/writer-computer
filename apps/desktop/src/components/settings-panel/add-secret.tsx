import { useState } from "react";
import { BUTTON, INPUT } from "./secret-form";

/** The name of a new secret. Its value is typed in the secret-entry window, which opens from here:
 *  nothing in this page ever holds a value. */
export function AddSecret({
  busy,
  placeholder,
  problemOf,
  onEnter,
}: {
  busy: boolean;
  placeholder: string;
  /** Why the name cannot be used, or null. */
  problemOf: (name: string) => string | null;
  onEnter: (name: string) => Promise<boolean>;
}) {
  const [name, setName] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  async function go() {
    const bad = problemOf(name);
    setProblem(bad);
    if (bad === null && (await onEnter(name))) setName("");
  }
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-2">
        <input
          type="text"
          value={name}
          placeholder={placeholder}
          aria-label="Secret name"
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => setName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void go();
          }}
          className={`${INPUT} w-48`}
        />
        <button type="button" className={BUTTON} disabled={busy} onClick={() => void go()}>
          Enter value…
        </button>
      </div>
      {problem && (
        <div role="alert" className="text-[13px] text-red-500">
          {problem}
        </div>
      )}
    </div>
  );
}
