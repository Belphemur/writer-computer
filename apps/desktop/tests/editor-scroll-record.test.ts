// The scroll position reaches the editor store once per animation frame, not once per scroll
// event, and the last position is never lost.
// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { recordScrollPerFrame } from "@/components/editor-area/editor-scroll";

let frames: FrameRequestCallback[] = [];
beforeEach(() => {
  frames = [];
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => frames.push(cb));
  vi.stubGlobal("cancelAnimationFrame", (id: number) => {
    frames[id - 1] = () => {};
  });
});
afterEach(() => vi.unstubAllGlobals());

const scrollTo = (el: HTMLElement, top: number) => {
  el.scrollTop = top;
  el.dispatchEvent(new Event("scroll"));
};

describe("recordScrollPerFrame", () => {
  it("reports once per frame however many scroll events fired, with the latest position", () => {
    const el = document.createElement("div");
    const record = vi.fn();
    recordScrollPerFrame(el, () => "/a.md", record);
    for (let i = 1; i <= 8; i++) scrollTo(el, i * 100);
    expect(record).not.toHaveBeenCalled();
    expect(frames).toHaveLength(1);
    frames[0]!(0);
    expect(record).toHaveBeenCalledOnce();
    expect(record).toHaveBeenCalledWith("/a.md", 800);
  });

  it("reports the note that scrolled, even when the path changed before the frame", () => {
    const el = document.createElement("div");
    const record = vi.fn();
    let path = "/a.md";
    recordScrollPerFrame(el, () => path, record);
    scrollTo(el, 300);
    path = "/b.md";
    frames[0]!(0);
    expect(record).toHaveBeenCalledWith("/a.md", 300);
  });

  it("stopping sends the pending position and stops listening", () => {
    const el = document.createElement("div");
    const record = vi.fn();
    const stop = recordScrollPerFrame(el, () => "/a.md", record);
    scrollTo(el, 450);
    stop();
    expect(record).toHaveBeenCalledWith("/a.md", 450);
    scrollTo(el, 900);
    expect(record).toHaveBeenCalledOnce();
  });
});
