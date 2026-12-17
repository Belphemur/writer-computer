// ADR 2026-12-02 (D3): a bare `writer <command> key=value` call in the agent's shell is the call of a
// Writer tool by the fallback route. Rust reads the command text and the tool event carries it
// (`writerCommand`); the row only renders it (the Writer row of ADR 2026-12-16, the cards the
// command opens under its row). There is no command parser here.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it } from "vite-plus/test";
import { agentToolCardContributions } from "@/lib/features/agent-tool-cards";
import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import { ToolRow } from "@features/agent/web/components/tool-row";
import { rowSpec } from "@features/agent/web/lib/tool-kinds";
import { appendUserTurn, createChat, reduceEvents } from "@features/agent/web/lib/reduce";
import type { ToolBlock } from "@features/agent/web/lib/transcript";
import type { AgentEvent, WriterShellCall } from "@features/agent/web/lib/events";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const call = (
  command: string,
  input: Record<string, string> = {},
  streamed: string[] = [],
): WriterShellCall => ({ command, input, streamed });

describe("what the web side makes of a command Rust classified", () => {
  it("takes the kind of the command from the registry's table, whatever route the call took", () => {
    const viaShell = (command: string) => ({ tool: "Bash", writerCommand: call(command) });
    expect(rowSpec(viaShell("run_python")).kind).toBe("execute");
    expect(rowSpec(viaShell("search")).kind).toBe("search");
    expect(rowSpec(viaShell("skill_run")).kind).toBe("execute");
    expect(rowSpec({ tool: "Bash" }).kind).toBe("execute");
  });

  it("the reducer keeps what the event carries and invents nothing", () => {
    const fold = (input: object) => {
      const chat = reduceEvents(
        appendUserTurn(createChat("c"), { messageId: "u", text: "go", context: [] }, 0, true),
        [
          {
            type: "tool-call-started",
            toolCallId: "t1",
            messageId: "m1",
            tool: "Bash",
            parentToolCallId: null,
          } as AgentEvent,
          {
            type: "tool-call-input",
            toolCallId: "t1",
            input: { command: "x" },
            ...input,
          } as AgentEvent,
        ],
        1,
      );
      return chat.turns[0]!.blocks.find((b): b is ToolBlock => b.kind === "tool")!;
    };
    expect(fold({ writerCommand: call("list_secrets") }).writerCommand).toEqual(
      call("list_secrets"),
    );
    expect("writerCommand" in fold({})).toBe(false);
  });
});

describe("the row of a shell call that runs a Writer command", () => {
  const seen: { command: string; input: unknown; chatId: string | null }[] = [];
  const roots: Root[] = [];
  afterEach(() => {
    // a mounted row hears the cards change (`useAgentToolCardsVersion`): unmount it first
    for (const r of roots.splice(0)) act(() => r.unmount());
    agentToolCardContributions.remove("test.card");
    seen.length = 0;
  });

  const block = (
    command: string,
    writerCommand?: WriterShellCall,
    output = "waiting for the user",
  ): ToolBlock => ({
    kind: "tool",
    id: "t1",
    messageId: "m1",
    tool: "Bash",
    parentToolCallId: null,
    inputText: "",
    input: { command },
    hasInput: true,
    status: "ok",
    output,
    truncated: false,
    permission: null,
    ...(writerCommand ? { writerCommand } : {}),
  });

  function render(b: ToolBlock) {
    agentToolCardContributions.add("test.card", {
      id: "test.card",
      owner: "test",
      commands: ["skill_run"],
      Card: (p) => {
        seen.push({ command: p.command, input: p.input, chatId: p.chatId });
        return <div data-test-card>{p.result}</div>;
      },
    });
    const host = document.createElement("div");
    const root = createRoot(host);
    roots.push(root);
    act(() =>
      root.render(
        <ChatIdContext.Provider value="chat-3">
          <ToolRow block={b} />
        </ChatIdContext.Provider>,
      ),
    );
    return host;
  }

  it("is the command's Writer row with its card under it", () => {
    const host = render(
      block(
        "writer skill_run skill=demo script=run.py",
        call("skill_run", { skill: "demo", script: "run.py" }),
      ),
    );
    expect(host.textContent).toContain("Ran skill demo · run.py");
    expect(host.querySelector("[data-test-card]")?.textContent).toBe("waiting for the user");
    // the card is told the command, its arguments as the tool takes them and the chat
    expect(seen).toEqual([
      { command: "skill_run", input: { skill: "demo", script: "run.py" }, chatId: "chat-3" },
    ]);
  });

  it("is the plain shell row when Rust classified no Writer command, whatever the text says", () => {
    // the compound command contains a `writer` call, but it is not one: no row, no card
    const host = render(block("writer skill_run skill=demo && rm -rf notes"));
    expect(host.textContent).not.toContain("Ran skill");
    expect(host.querySelector("[data-test-card]")).toBeNull();
    expect(seen).toEqual([]);
  });
});
