// ADR 2026-12-02 (D3): a bare `writer <command> key=value` call in the agent's shell is the call of a
// Writer tool by the fallback route. Rust reads the command text and the tool event carries it
// (`writerCommand`); the row only renders it ("Writer (via shell)", the kind the shared table gives
// the command, the cards the command opens under its row). There is no command parser here.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it } from "vite-plus/test";
import { agentToolCardContributions } from "@/lib/features/agent-tool-cards";
import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import { ToolRow } from "@features/agent/web/components/tool-row";
import { viaShellLabel } from "@features/agent/web/lib/shell-writer";
import { writerCommandKind } from "@features/agent/web/lib/tool-kinds";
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
  it("labels the row with the command and its short arguments, never a script", () => {
    expect(viaShellLabel(call("run_python", { code: "print(1)" }, ["code"]), false)).toBe(
      "Writer (via shell): run_python",
    );
    expect(viaShellLabel(call("read", { file: "Plan" }), true)).toBe(
      "Writer (via shell): read file=Plan…",
    );
    // a flag shows by name, a long value or a multi-line one not at all
    expect(viaShellLabel(call("search", { query: "x", score: "true", note: "a\nb" }), false)).toBe(
      "Writer (via shell): search query=x score",
    );
  });

  it("takes the kind of the command from the shared table, whatever route the call took", () => {
    expect(writerCommandKind("run_python")).toBe("execute");
    expect(writerCommandKind("search")).toBe("search");
    expect(writerCommandKind("skill_run")).toBe("other");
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
  afterEach(() => {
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
    act(() =>
      createRoot(host).render(
        <ChatIdContext.Provider value="chat-3">
          <ToolRow block={b} />
        </ChatIdContext.Provider>,
      ),
    );
    return host;
  }

  it("is a Writer (via shell) row with the command's card under it", () => {
    const host = render(
      block(
        "writer skill_run skill=demo script=run.py",
        call("skill_run", { skill: "demo", script: "run.py" }),
      ),
    );
    expect(host.textContent).toContain("Writer (via shell): skill_run skill=demo script=run.py");
    expect(host.querySelector("[data-test-card]")?.textContent).toBe("waiting for the user");
    // the card is told the command, its arguments as the tool takes them and the chat
    expect(seen).toEqual([
      { command: "skill_run", input: { skill: "demo", script: "run.py" }, chatId: "chat-3" },
    ]);
  });

  it("is the plain shell row when Rust classified no Writer command, whatever the text says", () => {
    // the compound command contains a `writer` call, but it is not one: no row, no card
    const host = render(block("writer skill_run skill=demo && rm -rf notes"));
    expect(host.textContent).not.toContain("via shell");
    expect(host.querySelector("[data-test-card]")).toBeNull();
    expect(seen).toEqual([]);
  });
});
