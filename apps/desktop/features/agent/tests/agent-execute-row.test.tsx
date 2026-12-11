// A codemode `execute` call in the pane (2026-12-07; revised 2026-12-10): the execute row is
// the script's header, and the calls it made always stay in view under it, each with a disclosure
// arrow; clicking a call shows its input and output, clicking the execute row shows the exact code
// and the script's result. Direct calls are unchanged.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vite-plus/test";
import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import { TimelineGroup } from "@features/agent/web/components/timeline-group";
import { executeCode, toolLabel } from "@features/agent/web/lib/tool-kinds";
import type { ToolBlock } from "@features/agent/web/lib/transcript";
import opencodeTools from "../../opencode/tools.json";
import { registerFixtureBackend } from "./helpers/fixture-backend";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const CODE = "const r = await tools.shell({ command: 'ls' });\nreturn r.stdout;";

function tool(partial: Partial<ToolBlock> & Pick<ToolBlock, "id" | "tool">): ToolBlock {
  return {
    kind: "tool",
    messageId: "m1",
    parentToolCallId: null,
    inputText: "",
    input: undefined,
    hasInput: false,
    status: "ok",
    output: null,
    truncated: false,
    permission: null,
    ...partial,
  };
}

const blocks: ToolBlock[] = [
  tool({
    id: "call_exec",
    tool: "execute",
    input: { code: CODE },
    hasInput: true,
    output: "script result",
  }),
  tool({
    id: "call_exec:0",
    tool: "shell",
    parentToolCallId: "call_exec",
    input: { command: "ls" },
    hasInput: true,
    output: null,
  }),
  tool({
    id: "call_exec:1",
    tool: "read",
    parentToolCallId: "call_exec",
    input: { path: "notes/a.md" },
    hasInput: true,
    output: null,
  }),
];

const hosts: { root: ReturnType<typeof createRoot>; el: HTMLElement }[] = [];

function renderGroup(bs: ToolBlock[] = blocks) {
  const el = document.createElement("div");
  document.body.append(el);
  const root = createRoot(el);
  hosts.push({ root, el });
  act(() =>
    root.render(
      <ChatIdContext.Provider value="chat-1">
        <TimelineGroup blocks={bs} running />
      </ChatIdContext.Provider>,
    ),
  );
  return el;
}

function click(el: Element | null | undefined) {
  act(() => {
    (el as HTMLButtonElement | undefined)?.click();
  });
}

let removeBackend: (() => void) | undefined;

beforeEach(() => {
  // The codemode row is OpenCode's tool: register its table the way the feature does, so the
  // neutral code classifies `execute` (and its inner shell/read) from the shared table.
  removeBackend = registerFixtureBackend({ toolTable: opencodeTools });
});

afterEach(() => {
  removeBackend?.();
  for (const h of hosts.splice(0)) {
    act(() => h.root.unmount());
    h.el.remove();
  }
});

describe("a codemode execute call in the pane", () => {
  it("labels the execute row by its verb and reads its exact code", () => {
    expect(toolLabel("execute", { code: CODE }, false)).toBe("Ran code");
    expect(toolLabel("execute", { code: CODE }, true)).toBe("Running code");
    expect(executeCode({ code: CODE })).toBe(CODE);
    expect(executeCode({})).toBeNull();
    expect(executeCode(undefined)).toBeNull();
  });

  it("keeps the calls it made in view under the row, each opening to its own input", () => {
    const el = renderGroup();
    // at rest: the execute row and its calls are all visible, with no script code yet
    expect(el.querySelectorAll("[data-agent-tool]")).toHaveLength(3);
    expect(el.textContent).toContain("Ran code");
    expect(el.querySelector('[aria-label="execute code"]')).toBeNull();
    expect(el.textContent).not.toContain("(no output)");
    const calls = el.querySelector("[data-agent-codemode-calls]");
    expect(calls).not.toBeNull();
    expect(calls!.querySelectorAll("[data-agent-tool]")).toHaveLength(2);
    expect(calls!.textContent).toContain("Ran ls");
    expect(calls!.textContent).toContain("Read a.md");

    // clicking an inner call opens its input and output, like any row
    const inner = calls!.querySelectorAll("[data-agent-tool]")[0]!;
    const innerButton = inner.querySelector("button")!;
    expect(innerButton.getAttribute("aria-expanded")).toBe("false");
    click(innerButton);
    expect(innerButton.getAttribute("aria-expanded")).toBe("true");
    expect(inner.textContent).toContain('"ls"');
    // there is no invented output (the script's result is the execute row's, and the mapper
    // settles inner rows with none of their own)
    expect(inner.textContent).not.toContain("(no output)");
  });

  it("opens the exact code and the script result on a click of the execute row", () => {
    const el = renderGroup();
    click(el.querySelector("[data-agent-tool] button"));
    const code = el.querySelector('[aria-label="execute code"]');
    expect(code?.getAttribute("data-code-highlight")).toBe("true");
    expect(code?.textContent).toContain("const r = await tools.shell({ command: 'ls' });");
    expect(code?.textContent).toContain("return r.stdout;");
    // the calls stay under the code, and the result reads under them
    expect(el.querySelectorAll("[data-agent-tool]")).toHaveLength(3);
    expect(el.textContent).toContain("script result");
  });

  it("labels the script result and colours it when it is JSON", () => {
    const output = JSON.stringify([{ exitCode: 0, output: "ok" }], null, 2);
    const el = renderGroup([{ ...blocks[0]!, output }, ...blocks.slice(1)]);
    click(el.querySelector("[data-agent-tool] button"));
    expect(el.textContent).toContain("Output");
    const shown = el.querySelector('[aria-label="execute output"]');
    expect(shown?.getAttribute("data-code-highlight")).toBe("true");
    expect(shown?.textContent).toContain("exitCode");
    expect(shown?.textContent).toContain("ok");
  });
});
