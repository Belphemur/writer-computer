// @vitest-environment jsdom
// The notes a branch summary links open like browser links, in the draft card and in the sent block
// (SPECs/link-activation-spec.md): a click opens in place, a middle click in a tab behind.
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

import { BranchSummaryCard } from "@features/agent/web/components/branch-summary-card";
import { dispatchMouse } from "@tests/helpers/events";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const summary = {
  chatId: "parent",
  title: "Plan the review",
  text: "Worked on [[Plan]].\n\n## Notes\n\n**Changed**\n- [[Plan]]",
  replay: false,
};

describe("links in the branch summary card", () => {
  let container: HTMLElement;
  let root: Root;
  beforeEach(() => {
    Object.values(h).forEach((m) => m.mockClear());
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });
  const mouse = (el: Element, type: string, button: number) =>
    act(() => void dispatchMouse(el, type, { button }));
  const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))));

  for (const state of [
    { kind: "draft" as const, onSave: () => {}, onDrop: () => {} },
    { kind: "sent" as const },
  ]) {
    it(`a [[link]] in the ${state.kind} card opens like a browser link`, async () => {
      act(() =>
        root.render(
          <BranchSummaryCard
            parentId="parent"
            title="Plan the review"
            summary={summary}
            state={state}
          />,
        ),
      );
      const links = [...container.querySelectorAll<HTMLAnchorElement>("[data-agent-text] a")];
      expect(links).toHaveLength(2);
      mouse(links[1]!, "click", 0);
      await flush();
      expect(h.navigate).toHaveBeenLastCalledWith("/v/Notes/Plan.md");
      mouse(links[1]!, "auxclick", 1);
      await flush();
      expect(h.newTab).toHaveBeenLastCalledWith("/v/Notes/Plan.md", { activate: false });
    });
  }
});
