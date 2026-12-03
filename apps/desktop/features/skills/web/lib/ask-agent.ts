// "Ask the agent to write it" and "Ask the agent to add one": start a chat with a request, through
// the agent's `agent.chats` service (a type-only import: no runtime edge to the agent). Absent
// while the agent is off, which the callers hide the buttons for.
import { getService } from "@/lib/features/services";
import type { AgentChatsService } from "@features/agent/web/api";

const AGENT_CHATS = "agent.chats";

export function canAskAgent(): boolean {
  return getService<AgentChatsService>(AGENT_CHATS) !== undefined;
}

/** Opens a new chat and sends `request`; `project` is the project folder the chat belongs to. */
export async function askAgent(request: string, project?: string | null): Promise<void> {
  await getService<AgentChatsService>(AGENT_CHATS)?.startChat(request, project ?? null);
}

/** The request "Ask the agent to write it" starts a chat with: the form's content, in words. */
export function askAgentPrompt(f: {
  name: string;
  description: string;
  place: string;
  instructions: string;
  secrets: readonly string[];
}): string {
  const where =
    f.place.trim() === "" || f.place === "vault" ? "the vault" : `the project ${f.place}`;
  const lines = [
    `Make a skill${f.name ? ` called ${f.name}` : ""} in ${where}.`,
    f.description ? `What it does: ${f.description}` : "",
    f.instructions ? `Notes on how it should work:\n${f.instructions}` : "",
    f.secrets.length > 0 ? `It needs these secrets, by name: ${f.secrets.join(", ")}.` : "",
    "Put the work in a script and test it before creating the skill.",
  ];
  return lines.filter(Boolean).join("\n\n");
}
