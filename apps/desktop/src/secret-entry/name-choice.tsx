import { useState } from "react";
import type { EntryInfo } from "./client";

/** Which of the window's names are ticked, at first the ones Rust says. */
export function useNameChoice({ names, ticked }: EntryInfo) {
  const [on, setOn] = useState<ReadonlySet<string>>(() => new Set(ticked));
  const chosen = names.filter((name) => on.has(name));
  return { names, on, setOn, chosen };
}

/** The names to choose from, and all of them at once. */
export function NameChoice({ names, on, setOn, chosen }: ReturnType<typeof useNameChoice>) {
  const all = chosen.length === names.length;

  function toggle(name: string) {
    const next = new Set(on);
    if (!next.delete(name)) next.add(name);
    setOn(next);
  }

  return (
    <>
      <label className="check">
        <input
          type="checkbox"
          checked={all}
          data-entry-all
          onChange={() => setOn(new Set(all ? [] : names))}
        />
        All secrets
      </label>
      <ul className="names">
        {names.map((name) => (
          <li key={name}>
            <label className="check">
              <input
                type="checkbox"
                checked={on.has(name)}
                data-entry-choose={name}
                onChange={() => toggle(name)}
              />
              <code>{name}</code>
            </label>
          </li>
        ))}
      </ul>
    </>
  );
}
