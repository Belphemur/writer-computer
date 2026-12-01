// The Dropdown's filter and layout, pure: typing ranks the options with the app's one fuzzy matcher
// (`src/lib/search-rank.ts`, twin of the Rust `rank.rs`), and the ranked list is laid out in groups.

import { matchPath, prepare, prepareQuery, type Prepared } from "@/lib/search-rank";

export interface DropdownOption {
  /** The stored value; unique in the list. */
  value: string;
  label: string;
  /** Muted secondary text after the label. */
  detail?: string;
  /** Rows with the same group sit under one sticky header (a provider). */
  group?: string;
  disabled?: boolean;
  /** A short tag after the label (`new`, `beta`). */
  badge?: string;
}

/** What a row is searched by: its label, group and label together, its detail and its value. */
function haystacks(o: DropdownOption): Prepared[] {
  const texts = [o.label, o.group ? `${o.group} ${o.label}` : "", o.detail ?? "", o.value];
  return texts.filter(Boolean).map(prepare);
}

// folded once per options list, not once per keystroke
const folded = new WeakMap<readonly DropdownOption[], Prepared[][]>();
const haystacksOf = (options: readonly DropdownOption[]): Prepared[][] => {
  let cached = folded.get(options);
  if (!cached) {
    cached = options.map(haystacks);
    folded.set(options, cached);
  }
  return cached;
};

/** The options that match `query`, best first (ties keep the caller's order); all of them, in the
 *  caller's order, when the query is blank. */
export function filterOptions(options: readonly DropdownOption[], query: string): DropdownOption[] {
  const q = prepareQuery(query);
  if (q.length === 0) return [...options];
  const scored: { option: DropdownOption; score: number; index: number }[] = [];
  const prepared = haystacksOf(options);
  options.forEach((option, index) => {
    let best: number | null = null;
    for (const h of prepared[index]!) {
      const m = matchPath(q, h);
      if (m && (best === null || m.score > best)) best = m.score;
    }
    if (best !== null) scored.push({ option, score: best, index });
  });
  scored.sort((a, b) => b.score - a.score || a.index - b.index);
  return scored.map((s) => s.option);
}

export interface DropdownSection {
  /** `undefined`: the rows with no group, above the headers. */
  group: string | undefined;
  options: DropdownOption[];
}

/** The rows in sections by group, in the order each group first appears (so the best match's
 *  group is first while typing, and the caller's order stands when not). */
export function sectionsOf(options: readonly DropdownOption[]): DropdownSection[] {
  const sections = new Map<string | undefined, DropdownOption[]>();
  for (const o of options) {
    const list = sections.get(o.group);
    if (list) list.push(o);
    else sections.set(o.group, [o]);
  }
  const ungrouped = sections.get(undefined);
  const out: DropdownSection[] = ungrouped ? [{ group: undefined, options: ungrouped }] : [];
  for (const [group, list] of sections) if (group !== undefined) out.push({ group, options: list });
  return out;
}
