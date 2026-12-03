// Cards for a tool call of Writer's own MCP server, contributed by a feature (`agentToolCards`,
// SPECs/builtin-plugins-spec.md 6.5): the agent pane asks which card a command has and mounts it
// under the call's row, so it names no feature that provides one (docs/consolidation.md: registry
// over per-case branches). Skills contributes the cards of `skill_create`, `skill_update` and
// `skill_run`; the entries go away with the feature, and the row is then the generic one.
import type { ComponentType } from "react";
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
}

export type OwnedAgentToolCard = AgentToolCardContribution & { owner: string };

export const agentToolCardContributions = new OwnedRegistry<OwnedAgentToolCard>();

/** The card for a command of Writer's server, `undefined` when no feature has one (or its feature
 *  is off). */
export function toolCardFor(command: string): ComponentType<ToolCardProps> | undefined {
  return agentToolCardContributions.list().find((c) => c.commands.includes(command))?.Card;
}

/** The card of a row: by the command it is known to be (an MCP call, a bare shell call), else by
 *  what its result says it answered (`commandOfResult`). The caller passes a result only for a
 *  plain shell row, whose output anything can print: a card found that way must show only what
 *  the app holds (a review read by its id), never act on facts taken from the text. */
export function resolveToolCard(
  command: string | undefined,
  result: string | null,
): { command: string; Card: ComponentType<ToolCardProps> } | undefined {
  if (command) {
    const Card = toolCardFor(command);
    return Card && { command, Card };
  }
  if (result === null) return undefined;
  for (const c of agentToolCardContributions.list()) {
    const found = c.commandOfResult?.(result);
    if (found && c.commands.includes(found)) return { command: found, Card: c.Card };
  }
  return undefined;
}
