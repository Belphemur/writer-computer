// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vite-plus/test";
import { NumberControl } from "../src/components/settings-panel/setting-control";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function mount(onChange: (v: number) => void, bounds: { min?: number; max?: number } = {}) {
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  act(() => root.render(<NumberControl value={80} onChange={onChange} {...bounds} />));
  return host.querySelector("input")!;
}

function type(input: HTMLInputElement, text: string) {
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  act(() => {
    set.call(input, text);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

test("typing writes nothing until blur or Enter", () => {
  const onChange = vi.fn();
  const input = mount(onChange);
  type(input, "8");
  type(input, "100");
  expect(onChange).not.toHaveBeenCalled();
  act(() => {
    input.focus();
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  });
  expect(onChange).toHaveBeenCalledExactlyOnceWith(100);
  type(input, "120");
  act(() => input.dispatchEvent(new FocusEvent("focusout", { bubbles: true })));
  expect(onChange).toHaveBeenLastCalledWith(120);
});

test("an invalid entry reverts on blur and an unchanged one writes nothing", () => {
  const onChange = vi.fn();
  const input = mount(onChange);
  type(input, "");
  act(() => input.dispatchEvent(new FocusEvent("focusout", { bubbles: true })));
  expect(input.value).toBe("80");
  type(input, "80");
  act(() => input.dispatchEvent(new FocusEvent("focusout", { bubbles: true })));
  expect(onChange).not.toHaveBeenCalled();
});

test("a value outside min and max is clamped, shown and written", () => {
  const onChange = vi.fn();
  const input = mount(onChange, { min: 40, max: 240 });
  expect(input.min).toBe("40");
  type(input, "5");
  act(() => input.dispatchEvent(new FocusEvent("focusout", { bubbles: true })));
  expect(onChange).toHaveBeenCalledExactlyOnceWith(40);
  expect(input.value).toBe("40");
});
