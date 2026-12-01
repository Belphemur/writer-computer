// @vitest-environment jsdom
import { describe, expect, it } from "vite-plus/test";
import { wheelScrollX, useWheelScrollX } from "../src/hooks/use-wheel-scroll-x";
import { createElement, createRef } from "react";
import { createRoot } from "react-dom/client";
import { act } from "react";

function strip(scrollLeft = 0) {
  const el = document.createElement("div");
  Object.defineProperty(el, "scrollWidth", { value: 500, configurable: true });
  Object.defineProperty(el, "clientWidth", { value: 200, configurable: true });
  el.scrollLeft = scrollLeft;
  return el;
}
const wheel = (init: WheelEventInit) => new WheelEvent("wheel", { cancelable: true, ...init });

describe("wheelScrollX", () => {
  it("scrolls sideways on a vertical wheel", () => {
    const el = strip();
    expect(wheelScrollX(el, wheel({ deltaY: 40 }))).toBe(true);
    expect(el.scrollLeft).toBe(40);
  });
  it("leaves a mostly horizontal gesture alone", () => {
    const el = strip();
    expect(wheelScrollX(el, wheel({ deltaX: 40, deltaY: 5 }))).toBe(false);
    expect(el.scrollLeft).toBe(0);
  });
  it("does nothing without overflow", () => {
    const el = strip();
    Object.defineProperty(el, "scrollWidth", { value: 200 });
    expect(wheelScrollX(el, wheel({ deltaY: 40 }))).toBe(false);
  });
  it("does nothing at the end in that direction", () => {
    expect(wheelScrollX(strip(300), wheel({ deltaY: 40 }))).toBe(false);
    expect(wheelScrollX(strip(0), wheel({ deltaY: -40 }))).toBe(false);
  });
  it("normalises line mode to pixels", () => {
    const el = strip();
    wheelScrollX(el, wheel({ deltaY: 3, deltaMode: 1 }));
    expect(el.scrollLeft).toBe(48);
  });
  it("ignores Ctrl and Cmd wheel (zoom)", () => {
    expect(wheelScrollX(strip(), wheel({ deltaY: 40, ctrlKey: true }))).toBe(false);
    expect(wheelScrollX(strip(), wheel({ deltaY: 40, metaKey: true }))).toBe(false);
  });
});

describe("useWheelScrollX", () => {
  it("attaches a non-passive listener that prevents the default", async () => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    const el = strip();
    const add = el.addEventListener.bind(el);
    const options: unknown[] = [];
    el.addEventListener = ((type: string, fn: never, opt?: unknown) => {
      if (type === "wheel") options.push(opt);
      add(type, fn, opt as boolean);
    }) as typeof el.addEventListener;
    const ref = createRef<HTMLElement>();
    (ref as { current: HTMLElement | null }).current = el;
    function Probe() {
      useWheelScrollX(ref);
      return null;
    }
    const root = createRoot(document.createElement("div"));
    await act(async () => root.render(createElement(Probe)));
    expect(options).toEqual([{ passive: false }]);
    const event = wheel({ deltaY: 30 });
    el.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(true);
    expect(el.scrollLeft).toBe(30);
    await act(async () => root.unmount());
  });
});
