// The base tab takes a pending view name on mount (`[[x.base#View]]`) and, while mounted, claims
// a new anchor by switching its view — so a deduped link open (`openPathAtAnchor` on an
// already-open base, `SPECs/link-activation-spec.md`) switches the view instead of parking the
// anchor for a later open (`lib/pending-anchor.ts`'s reveal seam).
// @vitest-environment jsdom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

import { useEditorStore } from "@/stores/editor-store";
import { openPathAtAnchor } from "@/lib/link-activation";
import { revealAnchorInPlace, setPendingAnchor, takePendingAnchor } from "@/lib/pending-anchor";
import { usePendingBaseView } from "../web/view/use-pending-view";

const PATH = "/v/t.base";

let root: Root;
let host: HTMLElement;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  useEditorStore.setState({
    openFiles: new Map(),
    tabs: [{ id: "t1", location: { kind: "base", path: PATH }, back: [], forward: [] }],
    closedTabs: [],
    activeTabId: "t1",
    activeFilePath: PATH,
    revealedTab: null,
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  takePendingAnchor(PATH);
});

function mount() {
  act(() => root.render(createElement(HookHost)));
}

function HookHost() {
  usePendingBaseView(PATH, "t1");
  return null;
}

const tab = () => useEditorStore.getState().tabs[0]!;

describe("usePendingBaseView", () => {
  it("on mount the tab takes the parked view name as its selected view", () => {
    setPendingAnchor(PATH, "Board");
    mount();
    expect(tab().location).toEqual({ kind: "base", path: PATH, view: "Board" });
    expect(takePendingAnchor(PATH)).toBeUndefined(); // taken exactly once
  });

  it("while mounted the tab claims a new anchor: the deduped open switches its view", async () => {
    mount();
    await openPathAtAnchor(PATH, "Board", "new-tab-background", { quiet: true });
    expect(useEditorStore.getState().tabs).toHaveLength(1); // the base is already open: no second tab
    expect(tab().location).toEqual({ kind: "base", path: PATH, view: "Board" });
    expect(takePendingAnchor(PATH)).toBeUndefined();
  });

  it("anchors of other paths and unmounted tabs are not claimed", () => {
    mount();
    expect(revealAnchorInPlace("/v/other.base", "Board")).toBe(false);
    expect(tab().location).toEqual({ kind: "base", path: PATH });
    act(() => root.unmount());
    expect(revealAnchorInPlace(PATH, "Board")).toBe(false); // the registration goes with the view
  });
});
