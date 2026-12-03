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
}

export type OwnedAgentToolCard = AgentToolCardContribution & { owner: string };

export const agentToolCardContributions = new OwnedRegistry<OwnedAgentToolCard>();

/** The card for a command of Writer's server, `undefined` when no feature has one (or its feature
 *  is off). */
export function toolCardFor(command: string): ComponentType<ToolCardProps> | undefined {
  return agentToolCardContributions.list().find((c) => c.commands.includes(command))?.Card;
}
