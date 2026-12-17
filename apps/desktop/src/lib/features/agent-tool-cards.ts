// Cards for a tool call of Writer's own MCP server, contributed by a feature (`agentToolCards`,
// SPECs/builtin-plugins-spec.md 6.5): the agent pane asks which card a command has and mounts it
// under the call's row, so it names no feature that provides one (docs/consolidation.md: registry
// over per-case branches). Skills contributes the cards of `skill_create`, `skill_update` and
// `skill_run`; the entries go away with the feature, and the row is then the generic one.
import { useSyncExternalStore, type ComponentType } from "react";
import { OwnedRegistry } from "@/lib/owned-registry";

export interface ToolCardProps {
  /** The command of Writer's server the call is (`skill_create`), never a backend's spelling. */
  command: string;
  /** The call's input as the agent wrote it. */
  input: unknown;
  /** The tool's result text once the call finished, else `null`. */
  result: string | null;
  /** The chat the call is in, when the row knows it. */
  chatId: string | null;
  /** The card waits for the user and is shown pinned at the bottom of the chat (one instance: the
   *  row shows the contribution's `waitingLabel` instead). Absent: under its row. */
  pinned?: boolean;
  /** How the user answered, once they did (an opaque word of the card's own, kept by the pane per
   *  chat and wait key): the card then shows its answered form under its row. `null` or absent
   *  while waiting, and for a card that never waits. */
  answer?: string | null;
  /** What the card waits on while the call still blocks (a review's id, from the app's pending card:
   *  `result` is `null` then); the same key the result's marker gives later. */
  waitKey?: string | null;
  /** The call is blocked on this card (the agent is waiting for the answer). */
  agentWaiting?: boolean;
  /** The card reports the user's answer, or that there is nothing left to answer: it leaves the
   *  pinned stack and every row of the same wait shows the answered form. */
  onAnswer?: (answer: string) => void;
}

export interface AgentToolCardContribution {
  /** `<feature id>.<name>`. */
  id: string;
  /** The commands of Writer's server this card is for. */
  commands: readonly string[];
  Card: ComponentType<ToolCardProps>;
  /** The command a tool result is the answer of, read from the structured data the result ends
   *  with, `undefined` when it is none of this card's. It is how a call the pane could not tie to a
   *  command (a shell call that is not a bare `writer <command>`: a multi-line value, a pipe) still
   *  gets its card: the card is never invisible for the route the call took. */
  commandOfResult?: (result: string) => string | undefined;
  /** What a result waits on the user for, as a key, or `null` when it waits for nothing (a review:
   *  its id). Read from the result alone. While a key waits and the user has not answered it, the
   *  pane pins one card for it at the bottom of the chat and leaves `waitingLabel` under each row
   *  that carries it; after the answer the card is under every such row. Two rows with one key are
   *  one wait. */
  waiting?: (result: string) => string | null;
  /** The line under a row whose card is pinned (a short noun phrase, shown as is). */
  waitingLabel?: string;
  /** The commands of Writer's server whose call may end with another command's answer, so this
   *  card is found under their rows too (`run_python` hands a skill's script to `skill_run`).
   *  Declared here, by the card that answers, because it is the one that knows which commands
   *  can carry it; a command no card names never gets a card from its output. */
  resultCommands?: readonly string[];
  /** The marker line this feature's results end with (protocol, not content): the agent pane's
   *  Writer row takes it out of the shown text and puts its facts in the row's footer. */
  resultMarker?: ResultMarker;
}

/** One marker line of a tool result (ADR 2026-12-16), read by the feature that writes it. */
export interface ResultMarker {
  /** The index of the marker line in `lines` by the feature's own position rule (the skills
   *  marker: the last marker line, when it reads), `-1` when there is none. Never every line that
   *  starts like one: a script may print such a line and it stays. */
  lineOf: (lines: readonly string[]) => number;
  /** What the line adds to the row's footer: short facts, as label and value. */
  facts: (line: string) => readonly MarkerFact[];
}

export interface MarkerFact {
  label: string;
  value: string;
}

export type OwnedAgentToolCard = AgentToolCardContribution & { owner: string };

export const agentToolCardContributions = new OwnedRegistry<OwnedAgentToolCard>();

// how many times the cards changed (a feature switched on or off): what a cache of something read
// from them keys on, so a switch is never answered from before it
let version = 0;
agentToolCardContributions.subscribe(() => version++);
export const agentToolCardsVersion = (): number => version;
const subscribeCards = (listener: () => void) => agentToolCardContributions.subscribe(listener);

/** `agentToolCardsVersion` for a component: it renders again when a feature's cards change,
 *  so what it read from them (a result's marker, a row's card) is read again. */
export function useAgentToolCardsVersion(): number {
  return useSyncExternalStore(subscribeCards, agentToolCardsVersion);
}

const contributionFor = (command: string): OwnedAgentToolCard | undefined =>
  agentToolCardContributions.list().find((c) => c.commands.includes(command));

/** The card for a command of Writer's server, `undefined` when no feature has one (or its feature
 *  is off). */
export function toolCardFor(command: string): ComponentType<ToolCardProps> | undefined {
  return contributionFor(command)?.Card;
}

/** The card of a row: by the command it is known to be (an MCP call, a bare shell call); else, for
 *  a row the pane could not tie to a command (a plain shell row) or whose command a card names in
 *  `resultCommands`, by what its result says it answered (`commandOfResult`). Output is text
 *  anything can print: a card found that way must show only what the app holds (a review read by
 *  its id), never act on facts taken from the text. */
export function resolveToolCard(
  command: string | undefined,
  result: string | null,
): ResolvedToolCard | undefined {
  if (command) {
    const c = contributionFor(command);
    if (c) return resolved(command, c);
  }
  if (result === null) return undefined;
  for (const c of agentToolCardContributions.list()) {
    if (command !== undefined && !c.resultCommands?.includes(command)) continue;
    const found = c.commandOfResult?.(result);
    if (found && c.commands.includes(found)) return resolved(found, c);
  }
  return undefined;
}

export interface ResolvedToolCard {
  command: string;
  Card: ComponentType<ToolCardProps>;
  /** What this result waits on the user for (`null`: nothing, and for no result). */
  waitKey: (result: string | null) => string | null;
  /** The line a row shows while its card is pinned. */
  waitingLabel: string;
}

function resolved(command: string, c: AgentToolCardContribution): ResolvedToolCard {
  return {
    command,
    Card: c.Card,
    waitKey: (result) => (result === null ? null : (c.waiting?.(result) ?? null)),
    waitingLabel: c.waitingLabel ?? "Waiting for you",
  };
}

/** The markers of the features that are on whose results `command` is: a card's own `commands`
 *  only. A command a card merely names in `resultCommands` (`run_python`) runs a script, which can
 *  print any line: its row shows its whole output and no footer, so no script can forge one. */
export const resultMarkers = (command: string): ResultMarker[] =>
  agentToolCardContributions
    .list()
    .flatMap((c) => (c.resultMarker && c.commands.includes(command) ? [c.resultMarker] : []));
