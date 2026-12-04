// The one search field: Escape clears the text, then blurs the empty field.
// @vitest-environment jsdom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { SearchField } from "../src/components/search-field";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;
const left = vi.fn();
const parentKey = vi.fn();

function Harness({ size }: { size?: "compact" }) {
  const [v, setV] = useState("abc");
  return (
    <div onKeyDown={parentKey}>
      <SearchField
        label="Find it"
        value={v}
        onChange={setV}
        size={size}
        onLeave={left}
        data-x="1"
      />
    </div>
  );
}
const input = () => host.querySelector<HTMLInputElement>("input")!;
const escape = () =>
  act(async () => {
    input().dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
  });

beforeEach(async () => {
  vi.clearAllMocks();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
});

describe.each([undefined, "compact" as const])("SearchField (size %s)", (size) => {
  it("labels the input, passes data attributes and shows the placeholder", async () => {
    await act(async () => root.render(<Harness size={size} />));
    expect(input().getAttribute("aria-label")).toBe("Find it");
    expect(input().placeholder).toBe("Search");
    expect(input().getAttribute("data-x")).toBe("1");
  });

  it("Escape clears first, then blurs and calls onLeave, without reaching the parent", async () => {
    await act(async () => root.render(<Harness size={size} />));
    input().focus();
    await escape();
    expect(input().value).toBe("");
    expect(document.activeElement).toBe(input());
    expect(left).not.toHaveBeenCalled();
    await escape();
    expect(document.activeElement).not.toBe(input());
    expect(left).toHaveBeenCalledTimes(1);
    expect(parentKey).not.toHaveBeenCalled();
  });
});
