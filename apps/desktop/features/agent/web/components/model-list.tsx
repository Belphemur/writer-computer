import { useMemo, useState } from "react";
import { filterOptions, sectionsOf, type DropdownOption } from "@/components/dropdown/filter";
import { orderByProvider } from "@/lib/features/agent-backends";
import { ChipMenuRadio } from "./chip-menu";
import type { ModelChoice } from "@features/agent/web/lib/model-catalog";

/** Over this many models the menu has a search field. */
export const MODEL_SEARCH_THRESHOLD = 8;

/**
 * The model rows of the chip's menu, the same for every backend: a search field above
 * `MODEL_SEARCH_THRESHOLD` models (typing filters, Enter picks the first match), and provider
 * headers only when the models come from more than one provider (the Default row and models with
 * no provider stay above them). Claude's short, single-provider list is a plain list. The ranking
 * and the grouping are the Dropdown's (`filterOptions`, `sectionsOf`), in the one provider order.
 */
export function ModelList({
  models,
  selectedId,
  onPick,
}: {
  models: readonly ModelChoice[];
  selectedId: string;
  onPick: (m: ModelChoice) => void;
}) {
  const [query, setQuery] = useState("");
  const searchable = models.length > MODEL_SEARCH_THRESHOLD;
  const grouped = new Set(models.map((m) => m.provider).filter(Boolean)).size > 1;
  const byId = useMemo(() => new Map(models.map((m) => [m.id, m])), [models]);
  const options = useMemo(
    (): DropdownOption[] =>
      orderByProvider(models).map((m) => ({
        value: m.id,
        label: grouped && m.name ? m.name : m.label,
        group: grouped ? m.provider : undefined,
      })),
    [models, grouped],
  );
  const sections = useMemo(() => sectionsOf(filterOptions(options, query)), [options, query]);
  // the rows in the order they are drawn: Enter picks the first of them
  const first = sections[0]?.options[0];
  const row = (o: DropdownOption) => (
    <ChipMenuRadio
      key={o.value}
      checked={o.value === selectedId}
      onSelect={() => onPick(byId.get(o.value)!)}
    >
      {o.label}
    </ChipMenuRadio>
  );
  return (
    <>
      {searchable && (
        <input
          type="search"
          data-menu-nav
          data-agent-model-search
          aria-label="Search models"
          placeholder="Search"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && first) {
              e.preventDefault();
              onPick(byId.get(first.value)!);
            }
          }}
          className="mb-1 block w-full rounded-md border border-[var(--line-subtle)] bg-transparent px-2 py-1 text-[12.5px] outline-none"
        />
      )}
      {sections.map((s) =>
        s.group === undefined ? (
          s.options.map(row)
        ) : (
          <div key={s.group} role="group" aria-label={s.group} data-agent-model-group>
            <div aria-hidden="true" className="px-2 pt-1.5 text-[10.5px] text-text-muted">
              {s.group}
            </div>
            {s.options.map(row)}
          </div>
        ),
      )}
      {sections.length === 0 && (
        <div className="px-2 py-1.5 text-[12px] text-text-muted">No models match.</div>
      )}
    </>
  );
}
