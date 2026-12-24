import { useEffect, useRef, useState, type RefObject } from "react";
import { useDateFormat } from "@/hooks/use-date-format";
import { onThemeChange } from "@/lib/canvas-colors";
import { formatWallDate } from "@/lib/stored-date";
import type { ChartReady } from "../ipc";
import { chartOption, fitOption, marksInView, structureKey, type Size } from "../lib/chart-option";
import type { ChartInstance } from "../lib/echarts-lib";
import { echartsLibrary } from "../lib/echarts-loader";
import { readChartTheme, type ChartTheme } from "../lib/theme";
import { chartTooltip } from "../lib/tooltip";
import { reportDrawFailure } from "../lib/use-chart";
import { Retry } from "./buttons";

/** The screen's pixel ratio, current when the window moves to another display. */
function usePixelRatio(): number {
  const [ratio, setRatio] = useState(() => window.devicePixelRatio || 1);
  useEffect(() => {
    const changed = () => setRatio(window.devicePixelRatio || 1);
    window.addEventListener("resize", changed);
    // another display can have the same size in CSS pixels: no resize then
    const query = window.matchMedia?.(`(resolution: ${ratio}dppx)`);
    query?.addEventListener("change", changed);
    return () => {
      window.removeEventListener("resize", changed);
      query?.removeEventListener("change", changed);
    };
  }, [ratio]);
  return ratio;
}

/** The chart's colours on `ref`, read again when the theme changes. */
function useChartTheme(ref: RefObject<HTMLElement | null>): ChartTheme | null {
  const [theme, setTheme] = useState<ChartTheme | null>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const apply = () =>
      setTheme((prev) => {
        const next = readChartTheme(el);
        return prev && JSON.stringify(prev) === JSON.stringify(next) ? prev : next;
      });
    apply();
    return onThemeChange(apply);
  }, [ref]);
  return theme;
}

const sizeOf = (el: HTMLElement): Size => ({ width: el.clientWidth, height: el.clientHeight });

/** What a live chart shows, for the events that come between two draws. */
interface Drawn {
  chart: ChartInstance;
  key: string;
  table: ChartReady;
  /** The legend's switches: a name that is false is off. */
  selected: Record<string, boolean>;
}

/** Keeps a date marked in what the zoom shows. After every draw too: it writes the marks of the whole
 *  chart and keeps the zoom. */
function markZoom(chart: ChartInstance, table: ChartReady) {
  const marks = marksInView(table, chart);
  if (marks) chart.setOption(marks);
}

/**
 * The one renderer of a chart: ECharts on a canvas that fills its box. `interactive` adds zoom and
 * pan on the axes, tooltips and the legend's switches; without it the chart is a picture that takes
 * no pointer or wheel, so the note under it scrolls. New data and new colours are merged into the
 * same chart, so the zoom and the hidden series stay; `resetZoom` is null while it shows
 * everything. When ECharts does not load or draw, Retry starts over with a new chart; a picture has
 * none, a click opens the full screen, which has.
 */
export function ChartCanvas({
  table,
  label,
  interactive,
  onZoomed,
}: {
  table: ChartReady;
  label: string;
  interactive: boolean;
  /** The zoom changed: how to undo it, or null when the whole chart shows. */
  onZoomed?: (reset: (() => void) | null) => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [chart, setChart] = useState<ChartInstance | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const drawn = useRef<Drawn | null>(null);
  const zoomed = useRef(onZoomed);
  const ratio = usePixelRatio();
  const theme = useChartTheme(box);
  const format = useDateFormat();
  useEffect(() => {
    zoomed.current = onZoomed;
  });

  useEffect(() => {
    let live = true;
    let instance: ChartInstance | null = null;
    let sizes: ResizeObserver | null = null;
    void echartsLibrary.loadOrError().then(({ lib, error }) => {
      const el = box.current;
      if (!live || !el) return;
      if (!lib) return setFailure(error);
      setFailure(null);
      const made = (instance = lib.createChart(el, ratio));
      made.on("datazoom", () => {
        if (drawn.current?.chart === made) markZoom(made, drawn.current.table);
        const zooms = (made.getOption().dataZoom ?? []) as { start?: number; end?: number }[];
        const whole = zooms.every((z) => (z.start ?? 0) <= 0 && (z.end ?? 100) >= 100);
        zoomed.current?.(
          whole
            ? null
            : () =>
                made.dispatchAction({
                  type: "dataZoom",
                  batch: zooms.map((_, i) => ({ dataZoomIndex: i, start: 0, end: 100 })),
                }),
        );
      });
      made.on("legendselectchanged", (e) => {
        if (drawn.current) drawn.current.selected = (e as Pick<Drawn, "selected">).selected;
      });
      if (typeof ResizeObserver !== "undefined") {
        sizes = new ResizeObserver(() => {
          // drawn once, by `resize`, and without sending the data again
          const now = drawn.current?.chart === made ? drawn.current : null;
          if (now) made.setOption(fitOption(now.table, sizeOf(el)), { lazyUpdate: true });
          made.resize();
        });
        sizes.observe(el);
      }
      setChart(made);
    });
    return () => {
      live = false;
      sizes?.disconnect();
      instance?.dispose();
      setChart(null);
      zoomed.current?.(null);
    };
  }, [ratio, attempt]);

  useEffect(() => {
    const el = box.current;
    if (!chart || !theme || !el) return;
    const formatDate = (iso: string) => formatWallDate(iso, format);
    const key = structureKey(table);
    const last = drawn.current;
    const same = last?.chart === chart && last.key === key;
    try {
      chart.setOption(
        chartOption(table, {
          theme,
          interactive,
          formatDate,
          size: sizeOf(el),
          tooltip: chartTooltip(table, {
            formatDate,
            palette: theme.palette,
            isOff: (name) => drawn.current?.selected[name] === false,
          }),
        }),
        { notMerge: !same },
      );
      markZoom(chart, table);
      drawn.current = { chart, key, table, selected: same ? last.selected : {} };
      setFailure(null);
      if (!same) zoomed.current?.(null);
    } catch (e) {
      drawn.current = null;
      reportDrawFailure(e);
      setFailure("The chart could not be drawn");
    }
  }, [chart, table, theme, interactive, format]);

  const retry = () => {
    setFailure(null);
    setAttempt((n) => n + 1);
  };

  return (
    <div className="relative h-full w-full">
      <div
        ref={box}
        role="img"
        aria-label={label}
        data-testid="chart-canvas"
        className={`h-full w-full overflow-clip ${interactive ? "" : "pointer-events-none"}`}
      />
      {failure ? (
        <div
          role="alert"
          className="absolute inset-0 flex flex-col items-center justify-center gap-2 bg-[var(--bg-base)] text-[12px] text-[var(--text-muted)]"
        >
          {failure}
          {interactive ? <Retry onClick={retry} /> : null}
        </div>
      ) : null}
    </div>
  );
}
