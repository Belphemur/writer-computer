import { useState, type ReactNode } from "react";
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";
import { openFileAsTextInNewTab } from "@/hooks/editor-api";
import { INDEX_BUILDING_TEXT } from "@/lib/content-search";
import { activateLink, linkHandlers, wikiLinkTarget, type LinkTarget } from "@/lib/link-activation";
import { parseWikiLinkValue, wikiLinkInner } from "@/lib/wiki-links";
import { getFileStem } from "@/lib/paths";
import type { ChartReady, Problem } from "../ipc";
import { chartLabel, formWarnings, isEmptyChart } from "../lib/chart-option";
import { useChart } from "../lib/use-chart";
import { quietButton, Retry } from "./buttons";
import { ChartCanvas } from "./chart-canvas";

/** How many problems a picture lists: a click opens the rest. */
const PICTURE_PROBLEMS = 4;

interface ChartProps {
  /** Absolute path of the `.chart` file. */
  path: string;
  isActive?: boolean;
  /** The picture of an embed: no toolbar, no zoom, no pointer. */
  picture?: boolean;
  /** Runs before the source opens (the full screen closes). */
  beforeOpen?: () => void;
}

/**
 * A chart and everything around it, the one component of the tab, the embed and the full screen:
 * its data (`useChart`), its states and, unless it is a picture, the source as a link, the warnings
 * and Reset zoom over the canvas. It fills its container.
 */
export function Chart({ path, isActive = true, picture = false, beforeOpen }: ChartProps) {
  const { state, retry } = useChart(path, isActive);
  if (state.status === "loading") return <Message>Loading chart</Message>;
  if (state.status === "building") {
    return (
      <Message action={picture ? null : <Retry onClick={retry} />}>{INDEX_BUILDING_TEXT}</Message>
    );
  }
  if (state.status === "error") {
    return (
      <Message alert action={picture ? null : <Retry onClick={retry} />}>
        {state.message}
      </Message>
    );
  }
  const { table } = state;
  if (table.state === "problems") {
    const openText = () => {
      beforeOpen?.();
      void openFileAsTextInNewTab(path);
    };
    return <Problems problems={table.problems} onOpenText={picture ? null : openText} />;
  }
  return <Drawn table={table} path={path} picture={picture} beforeOpen={beforeOpen} />;
}

function Drawn({
  table,
  path,
  picture,
  beforeOpen,
}: { table: ChartReady } & Pick<ChartProps, "path" | "picture" | "beforeOpen">) {
  const [reset, setReset] = useState<(() => void) | null>(null);
  const [open, setOpen] = useState(false);
  const warnings = [...table.warnings, ...formWarnings(table)];
  const count = `${warnings.length} ${warnings.length === 1 ? "warning" : "warnings"}`;
  const body = isEmptyChart(table) ? (
    <Message>No data</Message>
  ) : (
    <ChartCanvas
      table={table}
      label={chartLabel(table.look.title || getFileStem(path), table)}
      interactive={!picture}
      onZoomed={(next) => setReset(() => next)}
    />
  );
  if (picture) {
    return (
      <div className="relative h-full">
        {body}
        {warnings.length > 0 ? (
          <span
            data-testid="chart-warning-count"
            className="absolute top-1.5 right-2 bg-[var(--bg-base)] px-1 text-[11px] text-[var(--text-muted)]"
          >
            {count}
          </span>
        ) : null}
      </div>
    );
  }
  return (
    <div className="flex h-full flex-col">
      <div className="flex h-8 shrink-0 items-center gap-1 px-3 text-[12px] text-[var(--text-muted)]">
        <SourceLink link={table.source.link} path={path} beforeOpen={beforeOpen} />
        <span className="flex-1" />
        {reset ? (
          <button
            type="button"
            data-testid="chart-reset-zoom"
            className={quietButton}
            onClick={reset}
          >
            Reset zoom
          </button>
        ) : null}
        {warnings.length > 0 ? (
          <button
            type="button"
            data-testid="chart-warnings"
            aria-expanded={open}
            className={quietButton}
            onClick={() => setOpen((o) => !o)}
          >
            {count}
          </button>
        ) : null}
      </div>
      {open && warnings.length > 0 ? (
        <ul
          data-selectable
          data-testid="chart-warning-list"
          className="max-h-40 shrink-0 overflow-y-auto border-y border-[var(--line-subtler)] px-5 py-2 text-[12px] text-[var(--text-secondary)]"
        >
          {warnings.map((w, i) => (
            <li key={i}>{w}</li>
          ))}
        </ul>
      ) : null}
      <div className="min-h-0 flex-1">{body}</div>
    </div>
  );
}

/** Where the data comes from, a link like any other: the base at its view, the note at its table. */
function SourceLink({
  link,
  path,
  beforeOpen,
}: {
  link: string;
  path: string;
  beforeOpen?: () => void;
}) {
  const { alias, target } = parseWikiLinkValue(link);
  const source = wikiLinkTarget(
    wikiLinkInner(link),
    () => path,
    undefined,
    () => showEditorNotice("The source could not be opened"),
  );
  const opened: LinkTarget = {
    kind: "custom",
    open: (intent) => {
      beforeOpen?.();
      activateLink(source, intent);
    },
  };
  return (
    <button
      type="button"
      data-testid="chart-source"
      className={`${quietButton} min-w-0 shrink! truncate text-[var(--link-color)]`}
      {...linkHandlers(opened)}
    >
      {alias ?? target}
    </button>
  );
}

function Message({
  children,
  alert,
  action,
}: {
  children: ReactNode;
  alert?: boolean;
  action?: ReactNode;
}) {
  return (
    <div
      role={alert ? "alert" : "status"}
      data-testid="chart-message"
      className="flex h-full flex-col items-center justify-center gap-2 px-4 text-center text-[13px] text-[var(--text-muted)]"
    >
      {children}
      {action}
    </div>
  );
}

/** Every problem with the key of the file it is about and, unless it is a picture, the way to the
 *  file's text, where it is fixed. */
function Problems({
  problems,
  onOpenText,
}: {
  problems: Problem[];
  onOpenText: (() => void) | null;
}) {
  const picture = onOpenText === null;
  const shown = picture ? problems.slice(0, PICTURE_PROBLEMS) : problems;
  return (
    <div
      role="alert"
      data-selectable={picture ? undefined : true}
      data-testid="chart-problems"
      className={`h-full px-5 py-4 text-[13px] text-[var(--text-secondary)] ${picture ? "overflow-clip" : "overflow-y-auto"}`}
    >
      <ul className="flex flex-col gap-1.5">
        {shown.map((p, i) => (
          <li key={i}>
            <code className="mr-2 text-[12px] text-[var(--text-primary)]">{p.key}</code>
            {p.message}
          </li>
        ))}
      </ul>
      {problems.length > shown.length ? (
        <div className="mt-1.5 text-[var(--text-muted)]">{problems.length - shown.length} more</div>
      ) : null}
      {onOpenText ? (
        <button type="button" className={`${quietButton} -ml-2 mt-3`} onClick={onOpenText}>
          Open as text
        </button>
      ) : null}
    </div>
  );
}
