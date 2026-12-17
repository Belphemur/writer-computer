// A path or note field of a Writer row is a link like every other in the pane
// (SPECs/link-activation-spec.md): middle click and Cmd/Ctrl+click open it in a new tab and show
// it, a plain click opens it in the current tab.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const h = vi.hoisted(() => ({
  navigate: vi.fn(),
  newTab: vi.fn(),
  resolve: vi.fn(async (): Promise<string | null> => "/v/Notes/Plan.md"),
}));
vi.mock("@/hooks/editor-api", () => ({
  navigateToFile: h.navigate,
  openFileFromLink: h.newTab,
  getActiveFilePath: () => "/v/Today.md",
}));
vi.mock("@/hooks/workspace-api", () => ({ getWorkspaceRoot: () => "/v" }));
vi.mock("@/lib/tauri", () => ({ resolveWikiLinkTarget: h.resolve, openExternalUrl: vi.fn() }));

import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import { ToolRow } from "@features/agent/web/components/tool-row";
import type { ToolBlock } from "@features/agent/web/lib/transcript";
import { dispatchMouse } from "@tests/helpers/events";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const block: ToolBlock = {
  kind: "tool",
  id: "t1",
  messageId: "m1",
  tool: "mcp__writer__property_set",
  parentToolCallId: null,
  inputText: "",
  input: { name: "status", value: "done", path: "Projects/Plan.md", file: "Plan" },
  hasInput: true,
  status: "ok",
  output: "Set status",
  truncated: false,
  permission: null,
};

describe("the links of a Writer row's fields", () => {
  let container: HTMLElement;
  let root: Root;
  beforeEach(() => {
    Object.values(h).forEach((m) => m.mockClear());
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    act(() =>
      root.render(
        <ChatIdContext.Provider value="chat-1">
          <ToolRow block={block} />
        </ChatIdContext.Provider>,
      ),
    );
    act(() => container.querySelector<HTMLButtonElement>("button[aria-expanded]")!.click());
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  const field = (name: string) =>
    container.querySelector<HTMLButtonElement>(`[data-writer-arg="${name}"] dd button`)!;
  const flush = async () => {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
  };

  it("a path field opens its vault file: middle and Cmd click in a new tab, a click here", () => {
    const link = field("path");
    act(() => {
      dispatchMouse(link, "auxclick", { button: 1 });
    });
    expect(h.newTab).toHaveBeenLastCalledWith("/v/Projects/Plan.md", { activate: true });
    act(() => {
      dispatchMouse(link, "click", { button: 0, metaKey: true, ctrlKey: true });
    });
    expect(h.newTab).toHaveBeenCalledTimes(2);
    act(() => {
      dispatchMouse(link, "click", { button: 0 });
    });
    expect(h.navigate).toHaveBeenLastCalledWith("/v/Projects/Plan.md");
  });

  // the command resolves `file=` from the vault root, so the link does too, whatever note is open
  it("a note field resolves as the command did and opens on middle click in a new tab", async () => {
    act(() => {
      dispatchMouse(field("file"), "auxclick", { button: 1 });
    });
    await flush();
    expect(h.resolve).toHaveBeenLastCalledWith("Plan", null);
    expect(h.newTab).toHaveBeenLastCalledWith("/v/Notes/Plan.md", { activate: true });
  });

  it("with another vault named, a path or note field is text, not a link into this vault", async () => {
    act(() =>
      root.render(
        <ChatIdContext.Provider value="chat-1">
          <ToolRow
            block={{
              ...block,
              tool: "Bash",
              input: { command: "writer vault=Work property:set name=status value=done" },
              writerCommand: {
                command: "property:set",
                input: { name: "status", value: "done", path: "Projects/Plan.md", file: "Plan" },
                streamed: [],
                vault: "Work",
              },
            }}
          />
        </ChatIdContext.Provider>,
      ),
    );
    for (const name of ["path", "file"]) {
      const dd = container.querySelector(`[data-writer-arg="${name}"] dd`)!;
      expect(dd.querySelector("button"), name).toBeNull();
      dispatchMouse(dd.firstElementChild as HTMLElement, "auxclick", { button: 1 });
      dispatchMouse(dd.firstElementChild as HTMLElement, "click", { button: 0 });
    }
    await flush();
    expect(h.newTab).not.toHaveBeenCalled();
    expect(h.navigate).not.toHaveBeenCalled();
    expect(h.resolve).not.toHaveBeenCalled();
  });

  // the command opens the value with its suffix (`ParamSpec::suffixes`): so does the link
  it("a suffixed field opens the file the command used, and still shows the value", async () => {
    const show = (b: ToolBlock) => {
      act(() =>
        root.render(
          <ChatIdContext.Provider value="chat-1">
            <ToolRow block={b} />
          </ChatIdContext.Provider>,
        ),
      );
    };
    show({ ...block, id: "t2", tool: "mcp__writer__create", input: { path: "Notes/New" } });
    // the row stays open from `beforeEach`: same component, new block
    expect(field("path").textContent).toBe("Notes/New");
    act(() => {
      dispatchMouse(field("path"), "click", { button: 0 });
    });
    expect(h.navigate).toHaveBeenLastCalledWith("/v/Notes/New.md");
    show({ ...block, id: "t3", tool: "mcp__writer__base_views", input: { file: "Tasks" } });
    act(() => {
      dispatchMouse(field("file"), "auxclick", { button: 1 });
    });
    await flush();
    expect(h.resolve).toHaveBeenLastCalledWith("Tasks.base", null);
  });
});
