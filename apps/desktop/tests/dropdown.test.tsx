// @vitest-environment jsdom
// The shared Dropdown: fuzzy filter, keyboard paths, pinned rows outside the filter, free entry
// behind a predicate, group headers, focus back on the trigger, the current value in view on open.
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { ModalShell } from "@/components/modal-shell";
import { Dropdown, type DropdownProps } from "@/components/dropdown/dropdown";
import { filterOptions, sectionsOf, type DropdownOption } from "@/components/dropdown/filter";
import { scrollIntoScroller } from "@/lib/scroll-into";
import {
  dropdownOptions,
  dropdownPopup,
  dropdownSearch,
  dropdownTrigger,
  openDropdown,
  pressInDropdown,
  typeInDropdown,
} from "./helpers/dropdown";

vi.mock("@/lib/scroll-into", () => ({ scrollIntoScroller: vi.fn(() => true) }));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const MODELS: DropdownOption[] = [
  { value: "opus", label: "Opus" },
  { value: "sonnet", label: "Sonnet", detail: "balanced" },
  { value: "haiku", label: "Haiku", badge: "fast" },
  { value: "claude-opus-5-5", label: "Opus 5.5" },
  { value: "gone", label: "Retired", disabled: true },
];

let container: HTMLElement;
let root: Root;
beforeEach(() => {
  vi.mocked(scrollIntoScroller).mockClear();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function Harness(props: Partial<DropdownProps> & { onPick?: (v: string) => void }) {
  const [value, setValue] = useState(props.value ?? "opus");
  return (
    <Dropdown
      ariaLabel="Model"
      options={MODELS}
      {...props}
      value={value}
      onChange={(v) => {
        setValue(v);
        props.onPick?.(v);
      }}
    />
  );
}
let renders = 0;
const render = (props: Parameters<typeof Harness>[0] = {}) =>
  act(() => root.render(<Harness key={renders++} {...props} />));
const labels = () => dropdownOptions().map((o) => o.textContent!.trim());
const activeLabel = () =>
  dropdownOptions()
    .find((o) => o.id === dropdownSearch()!.getAttribute("aria-activedescendant"))
    ?.textContent?.trim();

describe("filterOptions", () => {
  it("keeps the caller's order for a blank query", () => {
    expect(filterOptions(MODELS, "  ").map((o) => o.value)).toEqual(MODELS.map((o) => o.value));
  });

  it("ranks with the shared fuzzy matcher: a prefix beats a looser match, ties keep the order", () => {
    expect(filterOptions(MODELS, "opus").map((o) => o.value)).toEqual(["opus", "claude-opus-5-5"]);
    expect(filterOptions(MODELS, "son").map((o) => o.value)).toEqual(["sonnet"]);
  });

  it("matches the group, the detail and the value, and drops what does not match", () => {
    const rows: DropdownOption[] = [
      { value: "a", label: "GPT 5", group: "OpenAI" },
      { value: "b", label: "Sonnet", group: "Anthropic", detail: "balanced" },
    ];
    expect(filterOptions(rows, "openai").map((o) => o.value)).toEqual(["a"]);
    expect(filterOptions(rows, "balanced").map((o) => o.value)).toEqual(["b"]);
    expect(filterOptions(rows, "zzzz")).toEqual([]);
  });

  it("lays rows out by group in first-seen order, the ungrouped ones first", () => {
    const rows: DropdownOption[] = [
      { value: "1", label: "b1", group: "B" },
      { value: "2", label: "a1", group: "A" },
      { value: "3", label: "loose" },
      { value: "4", label: "b2", group: "B" },
    ];
    expect(sectionsOf(rows).map((s) => [s.group, s.options.map((o) => o.value)])).toEqual([
      [undefined, ["3"]],
      ["B", ["1", "4"]],
      ["A", ["2"]],
    ]);
  });
});

describe("Dropdown", () => {
  it("shows the current label, or the value itself when no row has it", () => {
    render();
    expect(dropdownTrigger("Model")!.textContent).toBe("Opus");
    render({ value: "claude-custom" });
    expect(dropdownTrigger("Model")!.textContent).toBe("claude-custom");
  });

  it("opens with the search field focused, combobox and listbox roles, and the value checked", () => {
    render({ value: "haiku" });
    openDropdown("Model");
    const input = dropdownSearch()!;
    expect(document.activeElement).toBe(input);
    expect(input.getAttribute("role")).toBe("combobox");
    expect(dropdownPopup()!.querySelector("[role=listbox]")).not.toBeNull();
    const selected = dropdownOptions().filter((o) => o.getAttribute("aria-selected") === "true");
    expect(selected.map((o) => o.textContent!.trim())).toEqual(["Haikufast"]);
    expect(selected[0]!.querySelector("svg")).not.toBeNull();
    // the active row is the current value
    expect(input.getAttribute("aria-activedescendant")).toBe(selected[0]!.id);
  });

  it("brings the current value into view through the scroller helper, centred, inside the list", () => {
    render({ value: "claude-opus-5-5" });
    openDropdown("Model");
    const calls = vi.mocked(scrollIntoScroller).mock.calls;
    const [target, opts] = calls[calls.length - 1]!;
    expect((target as HTMLElement).textContent).toBe("Opus 5.5");
    expect(opts).toMatchObject({ block: "center" });
    expect(opts!.scroller).toBe(dropdownPopup()!.querySelector("[role=listbox]"));
  });

  it("the pointer moves the active row without scrolling the list under it", () => {
    render();
    openDropdown("Model");
    vi.mocked(scrollIntoScroller).mockClear();
    act(() => {
      dropdownOptions()
        .find((o) => o.textContent!.startsWith("Haiku"))!
        .dispatchEvent(new MouseEvent("mousemove", { bubbles: true }));
    });
    expect(activeLabel()).toBe("Haikufast");
    expect(scrollIntoScroller).not.toHaveBeenCalled();
    pressInDropdown("ArrowDown"); // the keyboard does keep its row in view
    expect(scrollIntoScroller).toHaveBeenCalledTimes(1);
  });

  it("typing filters the list and the first match is active", () => {
    render();
    openDropdown("Model");
    typeInDropdown("hai");
    expect(labels()).toEqual(["Haikufast"]);
    expect(activeLabel()).toBe("Haikufast");
    typeInDropdown("nothing like it");
    expect(labels()).toEqual([]);
    expect(dropdownPopup()!.textContent).toContain("No matches");
  });

  it("arrows move over the enabled rows and wrap, Home and End jump, Enter picks", () => {
    const onPick = vi.fn();
    render({ onPick });
    openDropdown("Model");
    expect(activeLabel()).toBe("Opus");
    pressInDropdown("ArrowDown");
    expect(activeLabel()).toBe("Sonnetbalanced");
    pressInDropdown("End");
    expect(activeLabel()).toBe("Opus 5.5"); // the disabled row is skipped
    pressInDropdown("ArrowDown");
    expect(activeLabel()).toBe("Opus"); // wraps
    pressInDropdown("ArrowUp");
    expect(activeLabel()).toBe("Opus 5.5");
    pressInDropdown("Home");
    expect(activeLabel()).toBe("Opus");
    pressInDropdown("ArrowDown");
    pressInDropdown("Enter");
    expect(onPick).toHaveBeenCalledExactlyOnceWith("sonnet");
    expect(dropdownPopup()).toBeNull();
    expect(document.activeElement).toBe(dropdownTrigger("Model"));
    expect(dropdownTrigger("Model")!.textContent).toBe("Sonnet");
  });

  it("opens from the trigger with the arrow keys", () => {
    render();
    act(() => {
      dropdownTrigger("Model")!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }),
      );
    });
    expect(dropdownPopup()).not.toBeNull();
  });

  it("a click picks, a disabled row does not, and the same value is not a change", () => {
    const onPick = vi.fn();
    render({ onPick });
    openDropdown("Model");
    act(() =>
      dropdownOptions()
        .find((o) => o.textContent === "Retired")!
        .click(),
    );
    expect(onPick).not.toHaveBeenCalled();
    expect(dropdownPopup()).not.toBeNull();
    act(() =>
      dropdownOptions()
        .find((o) => o.textContent === "Opus")!
        .click(),
    );
    expect(onPick).not.toHaveBeenCalled(); // already the value
    expect(dropdownPopup()).toBeNull();
    openDropdown("Model");
    act(() =>
      dropdownOptions()
        .find((o) => o.textContent === "Opus 5.5")!
        .click(),
    );
    expect(onPick).toHaveBeenCalledExactlyOnceWith("claude-opus-5-5");
  });

  it("Escape closes and returns focus to the trigger", () => {
    render();
    openDropdown("Model");
    pressInDropdown("Escape");
    expect(dropdownPopup()).toBeNull();
    expect(document.activeElement).toBe(dropdownTrigger("Model"));
  });

  it("Tab closes without picking and leaves focus on the trigger", () => {
    const onPick = vi.fn();
    render({ onPick });
    openDropdown("Model");
    pressInDropdown("ArrowDown");
    pressInDropdown("Tab");
    expect(dropdownPopup()).toBeNull();
    expect(onPick).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(dropdownTrigger("Model"));
  });

  it("a press outside closes it, one inside does not", () => {
    render();
    openDropdown("Model");
    act(() => {
      dropdownPopup()!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    });
    expect(dropdownPopup()).not.toBeNull();
    act(() => {
      document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    });
    expect(dropdownPopup()).toBeNull();
  });

  it("a trigger click while open closes it; a disabled trigger never opens", () => {
    render();
    openDropdown("Model");
    act(() => dropdownTrigger("Model")!.click());
    expect(dropdownPopup()).toBeNull();
    render({ disabled: true });
    expect(dropdownTrigger("Model")!.disabled).toBe(true);
  });

  it("pinned rows stay on top, outside the filter, and can be picked", () => {
    const onPick = vi.fn();
    render({ pinned: [{ value: "", label: "Chat's own" }], value: "", onPick });
    expect(dropdownTrigger("Model")!.textContent).toBe("Chat's own");
    openDropdown("Model");
    expect(labels()[0]).toBe("Chat's own");
    typeInDropdown("hai");
    expect(labels()).toEqual(["Chat's own", "Haikufast"]);
    typeInDropdown("zzzz");
    expect(labels()).toEqual(["Chat's own"]);
    pressInDropdown("Enter"); // the pinned row is the one reachable row; it is the value already
    expect(onPick).not.toHaveBeenCalled();
    openDropdown("Model");
    typeInDropdown("son"); // the first real match is highlighted, not the pinned row
    pressInDropdown("Enter");
    expect(onPick).toHaveBeenCalledExactlyOnceWith("sonnet");
  });

  it("renders one sticky header per group and rows without a repeated suffix", () => {
    render({
      options: [
        { value: "a/1", label: "Big", group: "Anthropic" },
        { value: "a/2", label: "Small", group: "Anthropic" },
        { value: "o/1", label: "GPT", group: "OpenAI" },
      ],
      value: "o/1",
    });
    openDropdown("Model");
    const headers = [...document.querySelectorAll("[data-dropdown-header]")];
    expect(headers.map((h) => h.textContent)).toEqual(["Anthropic", "OpenAI"]);
    expect(headers.every((h) => h.className.includes("sticky"))).toBe(true);
    expect(labels()).toEqual(["Big", "Small", "GPT"]);
    const groups = [...document.querySelectorAll("[role=group][aria-label]")].map((g) =>
      g.getAttribute("aria-label"),
    );
    expect(groups).toContain("Anthropic");
    typeInDropdown("openai");
    expect(labels()).toEqual(["GPT"]);
    expect(document.querySelectorAll("[data-dropdown-header]")).toHaveLength(1);
  });

  describe("Enter after typing, with a pinned row and free entry", () => {
    const props = {
      pinned: [{ value: "", label: "Chat's own" }],
      value: "",
      freeEntry: { validate: (t: string) => /^[a-z0-9.-]+$/.test(t), always: true },
    };

    it("picks the first real match, not the pinned row", () => {
      const onPick = vi.fn();
      render({ ...props, onPick });
      openDropdown("Model");
      typeInDropdown("hai");
      expect(activeLabel()).toBe("Haikufast");
      pressInDropdown("Enter");
      expect(onPick).toHaveBeenCalledExactlyOnceWith("haiku");
    });

    it("picks the typed text when nothing matches", () => {
      const onPick = vi.fn();
      render({ ...props, onPick });
      openDropdown("Model");
      typeInDropdown("zzqx-9");
      pressInDropdown("Enter");
      expect(onPick).toHaveBeenCalledExactlyOnceWith("zzqx-9");
    });

    it("falls back to the pinned row when there is neither", () => {
      render({ ...props });
      openDropdown("Model");
      typeInDropdown("zzqx 9"); // no match and not a valid name
      expect(activeLabel()).toBe("Chat's own");
    });
  });

  it("names the trigger with its value, and points at its popup", () => {
    render();
    const trigger = dropdownTrigger("Model")!;
    expect(trigger.getAttribute("aria-label")).toBe("Model: Opus");
    expect(trigger.getAttribute("aria-haspopup")).toBe("dialog");
    openDropdown("Model");
    expect(trigger.getAttribute("aria-controls")).toBe(dropdownPopup()!.id);
    expect(dropdownPopup()!.getAttribute("data-dropdown-owner")).toBe(trigger.id);
  });

  it("keeps No matches and the hint out of the listbox", () => {
    render({ freeEntry: { validate: () => false, invalidHint: "Nope" } });
    openDropdown("Model");
    typeInDropdown("zzzz");
    const listbox = dropdownPopup()!.querySelector("[role=listbox]")!;
    expect(listbox.querySelector("[role=alert]")).toBeNull();
    expect(dropdownPopup()!.querySelector("[role=alert]")!.textContent).toBe("Nope");
  });

  describe("free entry", () => {
    const freeEntry = {
      validate: (t: string) => /^[a-z0-9.-]+$/.test(t),
      invalidHint: "Letters, digits, dots and dashes.",
    };
    const free = () => document.querySelector<HTMLElement>("[data-dropdown-free]");

    it('offers Use "text" when nothing matches, and Enter picks it', () => {
      const onPick = vi.fn();
      render({ freeEntry, onPick });
      openDropdown("Model");
      expect(free()).toBeNull();
      typeInDropdown("zzz-model");
      expect(free()!.textContent).toBe('Use "zzz-model"');
      expect(dropdownSearch()!.getAttribute("aria-activedescendant")).toBe(free()!.id);
      pressInDropdown("Enter");
      expect(onPick).toHaveBeenCalledExactlyOnceWith("zzz-model");
      expect(dropdownTrigger("Model")!.textContent).toBe("zzz-model");
    });

    it("shows it disabled with the hint when the predicate refuses, and Enter does nothing", () => {
      const onPick = vi.fn();
      render({ freeEntry, onPick });
      openDropdown("Model");
      typeInDropdown("-bad name");
      expect(free()!.getAttribute("aria-disabled")).toBe("true");
      expect(dropdownPopup()!.querySelector("[role=alert]")!.textContent).toBe(
        freeEntry.invalidHint,
      );
      pressInDropdown("Enter");
      act(() => free()!.click());
      expect(onPick).not.toHaveBeenCalled();
      expect(dropdownPopup()).not.toBeNull();
    });

    it("is a last row even with matches when `always`, never for text a row already is", () => {
      render({ freeEntry: { ...freeEntry, always: true } });
      openDropdown("Model");
      typeInDropdown("opus-x");
      expect(labels().length).toBeGreaterThan(0);
      expect(free()!.textContent).toBe('Use "opus-x"');
      expect(dropdownPopup()!.querySelector("[role=listbox]")!.lastElementChild).toBe(free());
      typeInDropdown("haiku");
      expect(free()).toBeNull();
    });

    it("the search field says it takes a typed name", () => {
      render({ freeEntry });
      openDropdown("Model");
      expect(dropdownSearch()!.placeholder).toBe("Search or type a name");
    });
  });
});

describe("Dropdown in a modal", () => {
  function Modal({ onClose }: { onClose: () => void }) {
    return (
      <ModalShell onClose={onClose} labelledBy="t" className="p-4">
        <h2 id="t">Title</h2>
        <button type="button" data-first>
          First
        </button>
        <Dropdown ariaLabel="Model" value="opus" options={MODELS} onChange={() => {}} />
      </ModalShell>
    );
  }

  it("Escape closes only the dropdown", () => {
    const onClose = vi.fn();
    act(() => root.render(<Modal onClose={onClose} />));
    openDropdown("Model");
    pressInDropdown("Escape");
    expect(dropdownPopup()).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("Tab from the popup of the last control wraps to the first control", () => {
    act(() => root.render(<Modal onClose={() => {}} />));
    openDropdown("Model");
    pressInDropdown("Tab");
    expect(dropdownPopup()).toBeNull();
    expect(document.activeElement).toBe(document.querySelector("[data-first]"));
  });
});
