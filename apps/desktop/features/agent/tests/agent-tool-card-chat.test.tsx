// The card a feature contributes under a tool call is told the chat the transcript belongs to
// (the Skills review binds its approval to it); outside a chat it is told none.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it } from "vite-plus/test";
import { agentToolCardContributions } from "@/lib/features/agent-tool-cards";
import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import table from "@shared/agent-tools/claude.json";
import { mcpPrefix } from "@features/agent/web/lib/tool-kinds";
import { ToolRow } from "@features/agent/web/components/tool-row";
import type { ToolBlock } from "@features/agent/web/lib/transcript";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const seen: (string | null)[] = [];
const roots: Root[] = [];
afterEach(() => {
  // a mounted row hears the cards change (`useAgentToolCardsVersion`): unmount it first
  for (const r of roots.splice(0)) act(() => r.unmount());
  agentToolCardContributions.remove("test.card");
  seen.length = 0;
});

const block = (): ToolBlock => ({
  kind: "tool",
  id: "t1",
  messageId: "m1",
  tool: `${mcpPrefix(table.mcp, "writer")}skill_create`,
  parentToolCallId: null,
  inputText: "",
  input: {},
  hasInput: true,
  status: "ok",
  output: "ok",
  truncated: false,
  permission: null,
});

function render(chatId: string | null) {
  agentToolCardContributions.add("test.card", {
    id: "test.card",
    owner: "test",
    commands: ["skill_create"],
    Card: (p) => {
      seen.push(p.chatId);
      return null;
    },
  });
  const host = document.createElement("div");
  const root = createRoot(host);
  roots.push(root);
  act(() =>
    root.render(
      <ChatIdContext.Provider value={chatId}>
        <ToolRow block={block()} />
      </ChatIdContext.Provider>,
    ),
  );
}

describe("a contributed tool card", () => {
  it("gets the id of the chat its transcript belongs to", () => {
    render("chat-7");
    expect(seen).toContain("chat-7");
  });

  it("gets none outside a chat", () => {
    render(null);
    expect(seen).toEqual([null]);
  });
});
