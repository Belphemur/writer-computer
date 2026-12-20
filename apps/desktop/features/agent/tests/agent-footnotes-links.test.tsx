// @vitest-environment jsdom
// Footnote anchors in rendered agent markdown (issue #98, ADR 2026-12-07): clicks scroll within
// the message's own scroller through `scrollIntoScroller`, never navigating the app; links inside
// footnote text keep the chat's existing behaviour.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const h = vi.hoisted(() => ({
  openUrl: vi.fn(),
  navigate: vi.fn(),
  newTab: vi.fn(),
  resolve: vi.fn(async (): Promise<string | null> => "/v/Notes/Plan.md"),
  domScroll: vi.fn(),
}));
vi.mock("@/hooks/editor-api", () => ({
  navigateToFile: h.navigate,
  openFileFromLink: h.newTab,
  getActiveFilePath: () => "/v/Today.md",
}));
vi.mock("@/hooks/workspace-api", () => ({ getWorkspaceRoot: () => "/v" }));
vi.mock("@/lib/tauri", () => ({
  resolveWikiLinkTarget: h.resolve,
  openExternalUrl: h.openUrl,
}));

import { AssistantText } from "@features/agent/web/components/assistant-text";
import type { TextBlock } from "@features/agent/web/lib/transcript";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const rect = (top: number, height: number) =>
  ({ top, height, bottom: top + height, left: 0, right: 0, width: 0, x: 0, y: top }) as DOMRect;

const block = (text: string): TextBlock => ({
  kind: "text",
  id: "text:m:0",
  messageId: "m",
  blockIndex: 0,
  text,
  final: true,
});

describe("footnote anchors in the agent chat", () => {
  let scroller: HTMLElement;
  let root: Root;
  let protoRect: typeof Element.prototype.getBoundingClientRect;

  beforeEach(() => {
    Object.values(h).forEach((m) => m.mockClear());
    protoRect = Element.prototype.getBoundingClientRect;
    Element.prototype.scrollIntoView = h.domScroll;
    scroller = document.createElement("div");
    scroller.style.overflowY = "auto";
    document.body.append(scroller);
    root = createRoot(scroller);
  });

  afterEach(() => {
    act(() => root.unmount());
    Element.prototype.getBoundingClientRect = protoRect;
    scroller.remove();
  });

  const render = (markdown: string) => {
    act(() => root.render(<AssistantText block={block(markdown)} />));
  };

  it("clicking a reference scrolls its entry into the chat scroller, without navigating", () => {
    render("Claim[^1].\n\n[^1]: Smith 2020");
    const ref = scroller.querySelector<HTMLAnchorElement>("a#fnref-1-1")!;
    const entry = scroller.querySelector<HTMLElement>("li#fn-1")!;
    expect(ref.tagName).toBe("A");
    expect(ref.getAttribute("href")).toBe("#fn-1");
    ref.focus();
    expect(document.activeElement).toBe(ref);

    Element.prototype.getBoundingClientRect = function (this: Element) {
      if (this === scroller) return rect(0, 100);
      if (this === entry) return rect(500, 20);
      if (this === ref) return rect(10, 20);
      return protoRect.call(this);
    };
    let event!: MouseEvent;
    act(() => {
      event = new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 });
      ref.dispatchEvent(event);
    });
    expect(event.defaultPrevented).toBe(true);
    expect(scroller.scrollTop).toBe(460); // the entry's middle at the scroller's middle
    expect(h.domScroll).not.toHaveBeenCalled();
    expect(h.navigate).not.toHaveBeenCalled();
    expect(h.newTab).not.toHaveBeenCalled();
    expect(h.openUrl).not.toHaveBeenCalled();
  });

  it("a backref scrolls back to its own reference, and middle click does the same as a click", () => {
    render("Claim[^1] and again[^1].\n\n[^1]: Smith 2020");
    const back = scroller.querySelector<HTMLAnchorElement>(
      'a.footnote-backref[href="#fnref-1-2"]',
    )!;
    const secondRef = scroller.querySelector<HTMLElement>("a#fnref-1-2")!;
    Element.prototype.getBoundingClientRect = function (this: Element) {
      if (this === scroller) return rect(0, 100);
      if (this === secondRef) return rect(300, 20);
      return protoRect.call(this);
    };
    scroller.scrollTop = 200;
    let event!: MouseEvent;
    act(() => {
      event = new MouseEvent("auxclick", { bubbles: true, cancelable: true, button: 1 });
      back.dispatchEvent(event);
    });
    expect(event.defaultPrevented).toBe(true);
    expect(scroller.scrollTop).toBe(460); // 200 + (310 - 50)
    expect(h.newTab).not.toHaveBeenCalled();
    expect(h.navigate).not.toHaveBeenCalled();
  });

  it("each message scrolls to its own footnotes when two messages reuse the same ids", () => {
    act(() =>
      root.render(
        <>
          <AssistantText block={{ ...block("First[^1].\n\n[^1]: One"), id: "text:m:0" }} />
          <AssistantText block={{ ...block("Second[^1].\n\n[^1]: Two"), id: "text:m:1" }} />
        </>,
      ),
    );
    const hosts = scroller.querySelectorAll<HTMLElement>("[data-md-host]");
    expect(hosts).toHaveLength(2);
    const firstEntry = hosts[0]!.querySelector<HTMLElement>("li#fn-1")!;
    const secondRef = hosts[1]!.querySelector<HTMLAnchorElement>("a#fnref-1-1")!;
    const secondEntry = hosts[1]!.querySelector<HTMLElement>("li#fn-1")!;
    expect(secondEntry).not.toBe(firstEntry);
    Element.prototype.getBoundingClientRect = function (this: Element) {
      if (this === scroller) return rect(0, 100);
      if (this === firstEntry) return rect(100, 20);
      if (this === secondEntry) return rect(900, 20);
      return protoRect.call(this);
    };
    act(() => {
      secondRef.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    });
    expect(scroller.scrollTop).toBe(860); // the second message's entry, not the first message's
  });

  it("external links and wiki links keep their behaviour, including links inside footnote text", () => {
    render(
      "See [site](https://example.com), [[Plan]] and a claim[^1].\n\n[^1]: Source [ref](https://example.org)",
    );
    // external link in prose
    const site = scroller.querySelector<HTMLAnchorElement>('a[href="https://example.com"]')!;
    act(() => {
      site.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
    });
    expect(h.openUrl).toHaveBeenLastCalledWith("https://example.com");
    expect(h.navigate).not.toHaveBeenCalled();
    // link inside footnote text still opens normally
    const inside = scroller.querySelector<HTMLAnchorElement>(
      'li#fn-1 a[href="https://example.org"]',
    )!;
    act(() => {
      inside.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
    });
    expect(h.openUrl).toHaveBeenLastCalledWith("https://example.org");
    expect(scroller.scrollTop).toBe(0);
  });

  it("an ordinary in-page anchor is still swallowed without navigating", () => {
    render("See [local](#heading).");
    const a = scroller.querySelector<HTMLAnchorElement>("a")!;
    let event!: MouseEvent;
    act(() => {
      event = new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 });
      a.dispatchEvent(event);
    });
    expect(event.defaultPrevented).toBe(true);
    expect(h.openUrl).not.toHaveBeenCalled();
    expect(h.navigate).not.toHaveBeenCalled();
  });
});
