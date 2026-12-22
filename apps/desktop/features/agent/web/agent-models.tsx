import { useMemo, useState } from "react";
import { HugeiconsIcon } from "@hugeicons/react";
import { ArrowDown01Icon, ArrowRight01Icon, Search01Icon } from "@hugeicons/core-free-icons";
import { BUTTON } from "@/components/rule-list";
import { BooleanControl } from "@/components/settings-panel/setting-control";
import { INPUT } from "@/components/settings-panel/select-row";
import { isModelOn, matchesQuery, type BackendModel } from "@/lib/features/agent-backends";
import { switchedAfter } from "@/lib/switches";
import { DEFAULT_MODEL_ID, isValidModelId } from "@features/agent/web/lib/model-ids";

/** The model list of Settings > Agent > Claude: what the CLI lists (refreshed each time the page
 *  opens, the last list shown meanwhile), a switch per model (which ones the composer offers; on
 *  unless switched off, so a new model needs no visit here), the names the user added and "Add
 *  custom model…". `models` holds the listed models and the custom ones after them. */
export function AgentModels({
  backendLabel,
  models,
  disabled,
  custom,
  loading,
  failure,
  onDisabledChange,
  onCustomChange,
  onRetry,
}: {
  backendLabel: string;
  models: readonly BackendModel[];
  disabled: readonly string[];
  custom: readonly string[];
  /** The list is being fetched (shown as a quiet line; the rows stay). */
  loading: boolean;
  /** Why the last fetch failed, or null: the rows are then the last list known. */
  failure: string | null;
  onDisabledChange: (next: string[]) => void;
  onCustomChange: (next: string[]) => void;
  onRetry: () => void;
}) {
  const [query, setQuery] = useState("");
  const [open, setOpen] = useState(true);
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);
  // with no list at all (never loaded) the default is still there
  const rows = useMemo(
    () =>
      models.some((m) => m.id === DEFAULT_MODEL_ID)
        ? models
        : [
            {
              id: DEFAULT_MODEL_ID,
              label: "Default",
              variants: [],
              available: true,
            } satisfies BackendModel,
            ...models,
          ],
    [models],
  );
  const on = (m: BackendModel) => m.id === DEFAULT_MODEL_ID || isModelOn(m, disabled, []);
  const shown = rows.filter((m) => matchesQuery(query, m.label, m.id, m.description));
  const count = rows.filter(on).length;

  function addCustom() {
    const id = name.trim();
    if (!id) return;
    if (!isValidModelId(id)) {
      setError("Use letters, digits and . _ : [ ] / - only, not starting with a dash.");
      return;
    }
    setError(null);
    if (!rows.some((m) => m.id === id)) {
      onCustomChange([...custom, id]);
      forgetOff(id);
    }
    setName("");
  }

  /** A name taken out of the switched-off list: a custom model added again, or removed, never
   *  comes back (or stays) off with no sign of why. */
  function forgetOff(id: string) {
    if (disabled.includes(id)) onDisabledChange(disabled.filter((d) => d !== id));
  }

  return (
    <div data-agent-models className="border-t border-[var(--line-subtler)] px-4 py-3.5">
      <label className="relative block">
        <span className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-[var(--text-icon-muted)]">
          <HugeiconsIcon icon={Search01Icon} size={14} strokeWidth={1.75} aria-hidden="true" />
        </span>
        <input
          type="search"
          aria-label={`Search ${backendLabel} models`}
          placeholder={`Search ${backendLabel} models…`}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          className={`${INPUT} pl-8`}
        />
      </label>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
        className="mt-3 flex w-full items-center gap-2 text-left text-[13px] font-medium text-[var(--text-primary)]"
      >
        <HugeiconsIcon
          icon={open ? ArrowDown01Icon : ArrowRight01Icon}
          size={14}
          strokeWidth={1.75}
          aria-hidden="true"
        />
        {backendLabel}
        <span
          data-agent-models-count
          className="rounded-full bg-[var(--accent)] px-1.5 text-[11px] leading-5 font-medium text-white"
        >
          {count}
        </span>
        {loading && (
          <span
            role="status"
            data-agent-models-loading
            className="text-[12px] font-normal text-[var(--text-muted)]"
          >
            Refreshing…
          </span>
        )}
      </button>
      {failure && (
        <div role="alert" data-agent-models-error className="mt-1 flex items-center gap-3">
          <span className="min-w-0 flex-1 break-words text-[12px] text-[var(--danger)]">
            Could not load models: {failure}
          </span>
          <button type="button" className={BUTTON} onClick={onRetry}>
            Retry
          </button>
        </div>
      )}
      {open && (
        <ul className="mt-1">
          {shown.map((m) => (
            <li
              key={m.id}
              data-agent-model={m.id}
              className="flex items-center justify-between gap-4 py-2"
            >
              <div className="min-w-0 flex-1">
                <div className="text-[13px] text-[var(--text-primary)]">{m.label}</div>
                <div className="text-[12px] text-[var(--text-muted)]">
                  {m.custom ? "Custom model." : m.description}
                </div>
              </div>
              {m.custom && (
                <button
                  type="button"
                  aria-label={`Remove ${m.id}`}
                  onClick={() => {
                    onCustomChange(custom.filter((c) => c !== m.id));
                    forgetOff(m.id);
                  }}
                  className="shrink-0 rounded-md px-1.5 text-[12px] text-[var(--text-muted)] hover:bg-[var(--item-hover-bg)]"
                >
                  Remove
                </button>
              )}
              <BooleanControl
                label={`Show ${m.label} in the model picker`}
                value={on(m)}
                disabled={m.id === DEFAULT_MODEL_ID}
                onChange={(next) => onDisabledChange(switchedAfter(disabled, m.id, next, true))}
              />
            </li>
          ))}
          {shown.length === 0 && (
            <li className="py-2 text-[13px] text-[var(--text-muted)]">No models match.</li>
          )}
        </ul>
      )}
      <form
        className="mt-2 flex gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          addCustom();
        }}
      >
        <input
          type="text"
          aria-label="Add custom model"
          placeholder="Add custom model…  (an alias or full model name)"
          value={name}
          onChange={(e) => setName(e.target.value)}
          className={INPUT}
        />
        <button
          type="submit"
          className="shrink-0 rounded-lg border border-[var(--line-subtle)] px-3 text-[13px] text-[var(--text-primary)] hover:bg-[var(--surface-subtle-strong)]"
        >
          Add
        </button>
      </form>
      {error && (
        <div role="alert" className="mt-1 text-[12px] text-[var(--danger)]">
          {error}
        </div>
      )}
    </div>
  );
}
