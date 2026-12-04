// The transient "search in a view" filter of a base tab (SPECs/obsidian-bases-spec.md "Search in a
// view"). Pure: it narrows a query result before any view renders it, so every view type (built-in
// or plugin) gets it.
import { prepareQuery } from "@/lib/search-rank";
import { indexRows } from "./row-index";
import type { BaseQueryResult, Cell, Group } from "./types";

/** The folded words of a typed query; none for a blank one. */
export function searchWords(query: string): string[] {
  return prepareQuery(query).map((w) => w.join(""));
}

/**
 * A search leaves summaries `null` (the engine computed them over all rows, so there is no honest
 * figure for the rows left) and marks the result. The table still draws its summary rows from the
 * columns' configured summaries, as a muted dash with `SUMMARIES_MASKED_TITLE`; a plugin view
 * simply sees no value.
 */
const maskedResults = new WeakSet<BaseQueryResult>();
export const summariesMasked = (result: BaseQueryResult): boolean => maskedResults.has(result);
export const SUMMARIES_MASKED_TITLE = "Summaries cover all rows";

const indexCache = new WeakMap<BaseQueryResult, { shown: number; texts: string[] }>();

function textsOf(result: BaseQueryResult, shown: number): string[] {
  const hit = indexCache.get(result);
  if (hit && hit.shown === shown) return hit.texts;
  const texts = indexRows(result, shown);
  indexCache.set(result, { shown, texts });
  return texts;
}

const nulls = (summaries: readonly (Cell | null)[]) => summaries.map(() => null);

function narrowGroups(groups: Group[], keep: readonly boolean[]): Group[] {
  const out: Group[] = [];
  let start = 0;
  for (const g of groups) {
    let len = 0;
    for (let i = g.start; i < g.start + g.len; i++) if (keep[i]) len += 1;
    if (len === 0) continue;
    out.push({ ...g, start, len, summaries: nulls(g.summaries) });
    start += len;
  }
  return out;
}

/**
 * The result with only the rows whose text holds every word of `query` (the same object for a
 * blank query, which builds no index). Groups follow their rows and empty ones go; summaries are
 * nulled and the result marked (`summariesMasked`).
 */
export function filterResult(
  result: BaseQueryResult,
  shown: number,
  query: string,
): BaseQueryResult {
  const words = searchWords(query);
  if (words.length === 0) return result;
  const texts = textsOf(result, shown);
  const keep = texts.map((t) => words.every((w) => t.includes(w)));
  const filtered: BaseQueryResult = {
    ...result,
    rows: result.rows.filter((_, i) => keep[i]),
    groups: result.groups ? narrowGroups(result.groups, keep) : result.groups,
    summaries: nulls(result.summaries),
  };
  maskedResults.add(filtered);
  return filtered;
}
