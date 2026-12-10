/**
 * Which turns of a chat the transcript mounts (spec 3.5). A chat opens with its last turns; older
 * ones are mounted a page at a time when the user scrolls to the top, and a mounted page stays
 * mounted. A page is `PAGE_TURNS` turns or about `TEXT_BUDGET` characters of text, whichever is
 * reached first (a turn is always taken whole, and at least one is).
 */
import type { Turn } from "./transcript";

export const PAGE_TURNS = 20;
export const TEXT_BUDGET = 150_000;
/** Every other turn than the last this many skips layout and paint until near the viewport. */
export const LIVE_TURNS = 2;
/** What a block that is not text counts for in the budget (a tool row, a card). */
const ROW_WEIGHT = 200;

/** What a turn costs to mount: its text, plus a flat amount per other block. */
export function turnWeight(turn: Turn): number {
  let n = turn.user?.text.length ?? 0;
  for (const b of turn.blocks) n += b.kind === "text" ? b.text.length : ROW_WEIGHT;
  return n;
}

/** The index of the first turn of the page that ends before `end` (an index into `turns`). */
export function pageStart(turns: readonly Turn[], end: number): number {
  let start = end;
  let spent = 0;
  while (start > 0 && end - start < PAGE_TURNS) {
    const w = turnWeight(turns[start - 1]!);
    if (start < end && spent + w > TEXT_BUDGET) break;
    spent += w;
    start--;
  }
  return start;
}

/** Where a chat starts when it opens: the last page. */
export const initialStart = (turns: readonly Turn[]): number => pageStart(turns, turns.length);
