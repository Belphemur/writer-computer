// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vite-plus/test";
import { NumberControl, settledNumber } from "../src/components/settings-panel/setting-control";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let unmount: () => void = () => {};

function mount(
  onChange: (v: number) => void,
  bounds: { min?: number; max?: number; step?: number } = {},
) {
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  act(() => root.render(<NumberControl value={80} onChange={onChange} {...bounds} />));
  unmount = () => act(() => root.unmount());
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

test("a whole step rounds the entry, so the saved count is the one the layout uses", () => {
  expect(settledNumber("80.5", { min: 40, max: 240, step: 1 })).toBe(81);
  expect(settledNumber("1.5", { step: undefined })).toBe(1.5);
  const onChange = vi.fn();
  const input = mount(onChange, { min: 40, max: 240, step: 1 });
  type(input, "90.4");
  act(() => input.dispatchEvent(new FocusEvent("focusout", { bubbles: true })));
  expect(onChange).toHaveBeenCalledExactlyOnceWith(90);
});

test("a draft still open when the field unmounts is written once", () => {
  const onChange = vi.fn();
  const input = mount(onChange, { min: 40, max: 240 });
  type(input, "100");
  unmount();
  expect(onChange).toHaveBeenCalledExactlyOnceWith(100);
});

test("a committed draft is not written again by the remount that follows", () => {
  const onChange = vi.fn();
  const input = mount(onChange);
  type(input, "100");
  act(() => input.dispatchEvent(new FocusEvent("focusout", { bubbles: true })));
  unmount();
  expect(onChange).toHaveBeenCalledExactlyOnceWith(100);
});

test("the Enter that confirms an IME composition does not commit", () => {
  const onChange = vi.fn();
  const input = mount(onChange);
  input.focus();
  type(input, "1");
  act(() => {
    input.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true }),
    );
  });
  expect(document.activeElement).toBe(input);
  expect(onChange).not.toHaveBeenCalled();
});
