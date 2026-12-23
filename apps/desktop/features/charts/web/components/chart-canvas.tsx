import { useEffect, useRef, useState, type RefObject } from "react";
import { useDateFormat } from "@/hooks/use-date-format";
import { onThemeChange } from "@/lib/canvas-colors";
import { formatWallDate } from "@/lib/stored-date";
import type { ChartReady } from "../ipc";
import { chartOption, structureKey } from "../lib/chart-option";
import type { ChartInstance } from "../lib/echarts-lib";
import { echartsLibrary } from "../lib/echarts-loader";
import { readChartTheme, type ChartTheme } from "../lib/theme";
import { chartTooltip } from "../lib/tooltip";
import { reportDrawFailure } from "../lib/use-chart";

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

/**
 * The one renderer of a chart: ECharts on a canvas that fills its box. `interactive` adds zoom and
 * pan on the axes, tooltips and the legend's switches; without it the chart is a picture that takes
 * no pointer or wheel, so the note under it scrolls. New data and new colours are merged into the
 * same chart, so the zoom and the hidden series stay; `resetZoom` is null while it shows
 * everything.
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
  const drawn = useRef<{ chart: ChartInstance; key: string } | null>(null);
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
      if (typeof ResizeObserver !== "undefined") {
        sizes = new ResizeObserver(() => made.resize());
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
  }, [ratio]);

  useEffect(() => {
    if (!chart || !theme) return;
    const formatDate = (iso: string) => formatWallDate(iso, format);
    const key = structureKey(table);
    const same = drawn.current?.chart === chart && drawn.current.key === key;
    try {
      chart.setOption(
        chartOption(table, {
          theme,
          interactive,
          formatDate,
          tooltip: chartTooltip(table, formatDate),
        }),
        { notMerge: !same },
      );
      drawn.current = { chart, key };
      setFailure(null);
      if (!same) zoomed.current?.(null);
    } catch (e) {
      drawn.current = null;
      reportDrawFailure(e);
      setFailure("The chart could not be drawn");
    }
  }, [chart, table, theme, interactive, format]);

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
          className="absolute inset-0 flex items-center justify-center bg-[var(--bg-base)] text-[12px] text-[var(--text-muted)]"
        >
          {failure}
        </div>
      ) : null}
    </div>
  );
}
