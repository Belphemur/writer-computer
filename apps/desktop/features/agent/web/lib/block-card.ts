import type { ToolBlock } from "@features/agent/web/lib/transcript";
import { toolKind, toolRole, writerCommandOf } from "@features/agent/web/lib/tool-kinds";
import {
  agentToolCardContributions,
  resolveToolCard,
  type ResolvedToolCard,
} from "@/lib/features/agent-tool-cards";

/** A tool row's card and what it waits on: both read from the call and its result. */
export interface BlockCard {
  card: ResolvedToolCard;
  /** What the card waits on the user for (a review's id), `null` when it waits for nothing. */
  waitKey: string | null;
}

// Per block: the transcript re-renders on every streamed event, and the resolution parses the
// result. A block is replaced, never edited, when it changes; the result and the registry (a
// feature switched on or off) are checked anyway.
let registryVersion = 0;
agentToolCardContributions.subscribe(() => registryVersion++);
const cache = new WeakMap<
  ToolBlock,
  {
    output: string | null;
    waiting: ToolBlock["waitingCard"];
    version: number;
    value: BlockCard | undefined;
  }
>();

/** The card of a tool row, if a feature's is on: by the command the call is known to be (an MCP
 *  call, a bare shell call), else, for a plain shell row or a command a card names in
 *  `resultCommands`, by what its result answered (`resolveToolCard` decides; another tool's output
 *  is not Writer's). One resolution for the row and the pinned stack. */
export function blockCard(block: ToolBlock): BlockCard | undefined {
  const hit = cache.get(block);
  if (
    hit &&
    hit.output === block.output &&
    hit.waiting === block.waitingCard &&
    hit.version === registryVersion
  ) {
    return hit.value;
  }
  const known =
    writerCommandOf(block.tool) ?? block.writerCommand?.command ?? block.waitingCard?.command;
  // a codemode row is a script: its output aggregates the calls it made (OpenCode gives the
  // inner rows none of their own), so a card can be answered there like an execute row's
  const aggregate = toolKind(block.tool) === "execute" || toolRole(block.tool) === "codemode";
  const card = resolveToolCard(known, known !== undefined || aggregate ? block.output : null);
  // a call still blocking waits on the card the app has pending (its id); once it has a result,
  // the result says what it waits on (the same id for a review that outlived the wait)
  const value = card && {
    card,
    waitKey: block.output === null ? (block.waitingCard?.key ?? null) : card.waitKey(block.output),
  };
  cache.set(block, {
    output: block.output,
    waiting: block.waitingCard,
    version: registryVersion,
    value,
  });
  return value;
}

/** The call's input as the card shows it: the shell command's own arguments for a bare `writer`
 *  call, else the tool input. */
export function cardInputOf(block: ToolBlock): unknown {
  return block.writerCommand ? block.writerCommand.input : block.input;
}
