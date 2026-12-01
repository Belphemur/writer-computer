// Drives the shared `Dropdown` (src/components/dropdown) in jsdom tests: the trigger is a button
// named by its aria-label, the popover is portalled to the body with a search field and options.
import { act } from "react";

export const dropdownTrigger = (label: string, root: ParentNode = document) =>
  root.querySelector<HTMLButtonElement>(`button[data-dropdown-trigger="${label}"]`);

export const dropdownPopup = () => document.querySelector<HTMLElement>("[data-dropdown-popup]");

export const dropdownSearch = () =>
  document.querySelector<HTMLInputElement>("[data-dropdown-popup] input[role=combobox]");

export const dropdownOptions = () => [
  ...document.querySelectorAll<HTMLElement>("[data-dropdown-popup] [role=option]"),
];

/** The text of the trigger: the current label. */
export const dropdownText = (label: string, root: ParentNode = document) =>
  dropdownTrigger(label, root)?.textContent?.trim() ?? null;

/** A dropdown is named by its label, or is given as its trigger button. */
export type DropdownRef = string | HTMLElement | null;

const triggerOf = (ref: DropdownRef, root: ParentNode) => {
  const trigger = typeof ref === "string" ? dropdownTrigger(ref, root) : ref;
  if (!trigger) throw new Error(`no dropdown ${String(ref)}`);
  return trigger;
};

export function openDropdown(ref: DropdownRef, root: ParentNode = document) {
  const trigger = triggerOf(ref, root);
  act(() => trigger.click());
}

/** The values of the rows now listed (pinned rows included, the free-entry row not). */
export const dropdownValues = () =>
  dropdownOptions()
    .map((o) => o.dataset.dropdownOption)
    .filter((v): v is string => v !== undefined);

export function typeInDropdown(text: string) {
  const input = dropdownSearch();
  if (!input) throw new Error("the dropdown is not open");
  act(() => {
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    set.call(input, text);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

export function pressInDropdown(key: string, init: KeyboardEventInit = {}) {
  const input = dropdownSearch();
  if (!input) throw new Error("the dropdown is not open");
  act(() => {
    input.dispatchEvent(
      new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }),
    );
  });
}

/** Opens the dropdown named `label` and picks the row whose text is `optionText`. */
export function pickDropdown(ref: DropdownRef, optionText: string, root: ParentNode = document) {
  openDropdown(ref, root);
  const row = dropdownOptions().find((o) => o.textContent?.trim().startsWith(optionText));
  if (!row) throw new Error(`no option "${optionText}" in ${String(ref)}`);
  act(() => row.click());
}

/** Opens the dropdown and picks the row whose value is `value`. */
export function pickDropdownValue(ref: DropdownRef, value: string, root: ParentNode = document) {
  openDropdown(ref, root);
  const row = dropdownOptions().find((o) => o.dataset.dropdownOption === value);
  if (!row) throw new Error(`no option with value "${value}" in ${String(ref)}`);
  act(() => row.click());
}

/** Closes an open dropdown without picking, as the user does with Escape. */
export function closeDropdown() {
  pressInDropdown("Escape");
}

/** Opens `label`, types `text` and presses Enter on the first match (free entry or a model). */
export function enterInDropdown(ref: DropdownRef, text: string) {
  openDropdown(ref);
  typeInDropdown(text);
  pressInDropdown("Enter");
}
