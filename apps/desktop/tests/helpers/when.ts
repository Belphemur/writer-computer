// A `when` table where every keybinding context holds, for tests that exercise the registry
// without a tab or focus. Derived from the real table, so a new context needs no edit here.
import { WHEN, type WhenName } from "@/lib/keybindings/when";

export const allWhen = (): Record<WhenName, (e: Event) => boolean> =>
  Object.fromEntries(Object.keys(WHEN).map((k) => [k, () => true])) as unknown as Record<
    WhenName,
    (e: Event) => boolean
  >;
