// @vitest-environment jsdom
// The pickers that moved onto the shared Dropdown still write the value the native select wrote:
// an enum setting (its stored option string), the tasks priority, and the labelled settings select.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { SettingControl } from "@/components/settings-panel/setting-control";
import { SelectControl } from "@/components/settings-panel/select-control";
import { PrioritySelect } from "@features/tasks/web/components/fields";
import { SETTINGS_SCHEMA } from "@/lib/settings-schema";
import {
  closeDropdown,
  dropdownText,
  dropdownValues,
  openDropdown,
  pickDropdown,
} from "./helpers/dropdown";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLElement;
let root: Root;
beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("enum settings", () => {
  const def = SETTINGS_SCHEMA.find((d) => d.key === "appearance.theme")!;

  it("list the schema's options, show the stored one and write the chosen option string", () => {
    const onChange = vi.fn();
    act(() =>
      root.render(
        <SettingControl
          def={def}
          value="light"
          onChange={onChange}
          onReset={() => {}}
          isModified={false}
        />,
      ),
    );
    expect(dropdownText(def.label)).toBe("light");
    openDropdown(def.label);
    expect(dropdownValues()).toEqual(def.options);
    closeDropdown();
    pickDropdown(def.label, "dark");
    expect(onChange).toHaveBeenCalledExactlyOnceWith("dark");
  });
});

describe("SelectControl", () => {
  it("shows the label of the value and writes the value, not the label", () => {
    const onChange = vi.fn();
    act(() =>
      root.render(
        <SelectControl
          ariaLabel="Terminal"
          value="a"
          options={["a", "b"]}
          labels={{ a: "Alpha", b: "Beta" }}
          onChange={onChange}
        />,
      ),
    );
    expect(dropdownText("Terminal")).toBe("Alpha");
    pickDropdown("Terminal", "Beta");
    expect(onChange).toHaveBeenCalledExactlyOnceWith("b");
  });
});

describe("task priority", () => {
  it("offers None to Lowest and writes the priority word, or an empty string for None", () => {
    const onChange = vi.fn();
    act(() => root.render(<PrioritySelect value="high" onChange={onChange} />));
    expect(dropdownText("Priority")).toBe("High");
    openDropdown("Priority");
    expect(dropdownValues()).toEqual(["", "highest", "high", "medium", "low", "lowest"]);
    closeDropdown();
    pickDropdown("Priority", "Lowest");
    expect(onChange).toHaveBeenLastCalledWith("lowest");
    pickDropdown("Priority", "None");
    expect(onChange).toHaveBeenLastCalledWith("");
  });
});
