// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { RuleList, type RuleRow } from "@/components/rule-list";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLElement;
let root: Root;
beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const ROWS: RuleRow[] = [
  { key: "a", label: "Allow", text: "git status:*" },
  { key: "b", label: "Deny", text: "rm:*" },
];
const show = (props: Partial<Parameters<typeof RuleList>[0]> = {}) =>
  act(async () =>
    root.render(
      <RuleList rowAttribute="data-row" rows={ROWS} error={null} onRemove={() => {}} {...props} />,
    ),
  );
const rows = () => [...container.querySelectorAll("[data-row]")].map((r) => r.textContent);

describe("RuleList", () => {
  it("lists label and text with a Remove that names the row's key", async () => {
    const onRemove = vi.fn();
    await show({ onRemove });
    expect(rows()).toEqual(["Allowgit status:*Remove", "Denyrm:*Remove"]);
    await act(async () => container.querySelectorAll("button")[1].click());
    expect(onRemove).toHaveBeenCalledWith("b");
  });

  it("readOnly hides Remove", async () => {
    await show({ readOnly: true });
    expect(container.querySelector("button")).toBeNull();
  });

  it("says loading, empty and the error, and keeps an error visible under rows", async () => {
    await show({ rows: null });
    expect(container.textContent).toBe("Loading…");
    await show({ rows: [] });
    expect(container.textContent).toBe("No saved rules.");
    await show({ rows: [], error: "boom" });
    expect(container.textContent).toBe("Could not read the rules: boom");
    await show({ error: "boom" });
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("boom");
  });
});
