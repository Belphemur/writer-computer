import { percent } from "@/lib/viewer-zoom";

const iconButton =
  "flex h-6 w-6 items-center justify-center rounded text-[var(--text-muted)] hover:bg-[var(--item-hover-bg)] hover:text-[var(--text-primary)]";

/** What the middle button is. A viewer with a Fit mode reads Fit-or-percent and a click returns
 *  to Fit (`fitted`: at Fit the control reads `label`, not the percent); a value with no Fit (the
 *  note text) always reads the percent and a click resets it. */
export type ZoomMiddle =
  | { kind: "fit"; fitted: boolean; onFit: () => void; label?: string; title?: string }
  | { kind: "reset"; onReset: () => void; title?: string };

/** The footer zoom control: − middle + . `testId` prefixes the three buttons' test ids
 *  (`<testId>-out`, `-fit` or `-reset`, `-in`). */
export function ZoomControl({
  scale,
  middle,
  testId,
  onZoomIn,
  onZoomOut,
}: {
  scale: number;
  middle: ZoomMiddle;
  testId: string;
  onZoomIn: () => void;
  onZoomOut: () => void;
}) {
  const shown =
    middle.kind === "reset"
      ? {
          title: middle.title ?? "Reset zoom",
          label: `${percent(scale)}%`,
          onClick: middle.onReset,
        }
      : {
          title: middle.title ?? "Fit to page",
          label: middle.fitted ? (middle.label ?? "Fit") : `${percent(scale)}%`,
          onClick: middle.onFit,
        };
  return (
    <span className="flex items-center gap-0.5">
      <button
        type="button"
        aria-label="Zoom out"
        data-testid={`${testId}-out`}
        className={iconButton}
        onClick={onZoomOut}
      >
        −
      </button>
      <button
        type="button"
        title={shown.title}
        data-testid={`${testId}-${middle.kind}`}
        className="min-w-12 rounded px-1 text-center tabular-nums hover:bg-[var(--item-hover-bg)] hover:text-[var(--text-primary)]"
        onClick={shown.onClick}
      >
        {shown.label}
      </button>
      <button
        type="button"
        aria-label="Zoom in"
        data-testid={`${testId}-in`}
        className={iconButton}
        onClick={onZoomIn}
      >
        +
      </button>
    </span>
  );
}
