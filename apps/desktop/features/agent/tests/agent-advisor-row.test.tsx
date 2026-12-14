// The advisor is a server tool with no arguments: its row has its own words and icon, shows the
// advice when opened, and never an empty `{}` input.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, it } from "vite-plus/test";
import { ToolRow } from "@features/agent/web/components/tool-row";
import {
  groupTitle,
  inputJson,
  isEmptyInput,
  toolKind,
  toolLabel,
} from "@features/agent/web/lib/tool-kinds";
import type { ToolBlock } from "@features/agent/web/lib/transcript";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const block = (over: Partial<ToolBlock>): ToolBlock => ({
  kind: "tool",
  id: "srv_1",
  messageId: "m1",
  tool: "advisor",
  parentToolCallId: null,
  inputText: "",
  input: {},
  hasInput: true,
  status: "ok",
  output: "Split the change in two.",
  truncated: false,
  permission: null,
  ...over,
});

function render(b: ToolBlock) {
  const host = document.createElement("div");
  act(() => createRoot(host).render(<ToolRow block={b} />));
  return host;
}

describe("the advisor row", () => {
  it("has its own kind and words", () => {
    expect(toolKind("advisor")).toBe("advise");
    expect(toolLabel("advisor", {}, true)).toBe("Consulting advisor");
    expect(toolLabel("advisor", {}, false)).toBe("Consulted advisor");
    expect(groupTitle(["advisor"], false)).toBe("Consulted 1 advisor");
  });

  it("shows the advice when opened and no empty input", () => {
    const host = render(block({}));
    expect(host.textContent).toContain("Consulted advisor");
    act(() => host.querySelector("button")!.click());
    expect(host.querySelector('pre[aria-label="advisor input"]')).toBeNull();
    expect(host.querySelector('pre[aria-label="advisor output"]')?.textContent).toBe(
      "Split the change in two.",
    );
  });

  it("a redacted result says so in one line", () => {
    const host = render(block({ output: "" }));
    act(() => host.querySelector("button")!.click());
    expect(host.querySelector('pre[aria-label="advisor output"]')?.textContent).toBe(
      "Advice not shown",
    );
  });

  it("says so under a sub-agent's call too, where an empty output is otherwise hidden", () => {
    const open = (b: ToolBlock) => {
      const host = render(b);
      act(() => host.querySelector("button")!.click());
      return host;
    };
    const nested = { output: "", parentToolCallId: "launch-1" };
    expect(open(block(nested)).querySelector('pre[aria-label="advisor output"]')?.textContent).toBe(
      "Advice not shown",
    );
    expect(
      open(block({ ...nested, tool: "Read" })).querySelector('pre[aria-label="Read output"]'),
    ).toBeNull();
  });

  it("an empty object input is nothing to show, a real one still is", () => {
    expect(isEmptyInput({})).toBe(true);
    expect(isEmptyInput({ a: 1 })).toBe(false);
    expect(inputJson({}, "")).toBe("{}");
    expect(inputJson({ a: 1 }, "")).toContain('"a": 1');
  });
});
