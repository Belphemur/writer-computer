// The two ways a canvas fails without saying anything, watched in one place: a container with no
// width or height (sigma is told to allow it, `sigma-options.ts`, so this is the only path for it)
// and a canvas with a size and notes that never draws (a context that exists and shows nothing).
// Each is logged once and reported to the stage, which shows one terse line.
import { useEffect, useRef } from "react";
import { logger } from "@/lib/logger";
import { hasDrawnPixel } from "./canvas-diagnostics";

export const SIZE_GRACE_MS = 1000;
export const DRAW_WATCHDOG_MS = 5000;

export interface CanvasHealth {
  isActive: boolean;
  hasNotes: boolean;
  /** Notes in the drawn spec (a count for the log line of the first frame). */
  nodes?: number;
  /** Is any note inside the viewport? An empty frame is only suspect when one should show. */
  inView?: () => boolean;
  /** The container has had no size for `SIZE_GRACE_MS` while active (true), or has one again. */
  onSizeProblem: (empty: boolean) => void;
  /** Active, sized, with notes, and no frame after `DRAW_WATCHDOG_MS`. */
  onNeverDrew: () => void;
}

export interface Watched {
  getContainer(): HTMLElement;
  on(event: "afterRender", listener: () => void): unknown;
  off(event: "afterRender", listener: () => void): unknown;
  getGraph(): { order: number };
  getWebGLContext?(): WebGL2RenderingContext;
}

/** An error as the log may carry it: its class and top stack frame, never its message (graphology
 *  puts note keys, which are paths, in them). */
export function errorSource(e: unknown): string {
  const name = e instanceof Error ? e.name : typeof e;
  const frame = (e instanceof Error ? (e.stack ?? "") : "")
    .split("\n")
    .find((l) => /^\s*at\s|@/.test(l));
  return frame ? `${name} at ${frame.trim()}` : name;
}

/** Wraps the instance's `render` (sigma calls it from `requestAnimationFrame`, where a throw
 *  reaches only the window) so this canvas owns its errors: logged without the message and handed
 *  to `onError`, never to a global listener that every tab and every other library shares. */
export function guardRender(
  sigma: { render(): void },
  onError: (error: unknown) => void,
): () => void {
  const original = sigma.render;
  sigma.render = function (this: unknown) {
    try {
      original.call(sigma);
    } catch (e) {
      logger.error("app", `graph render error: ${errorSource(e)}`);
      onError(e);
    }
  };
  return () => {
    sigma.render = original;
  };
}

const isEmpty = (el: HTMLElement) => {
  const { width, height } = el.getBoundingClientRect();
  return width === 0 || height === 0;
};

export function useCanvasHealth(sigma: Watched, h: CanvasHealth): void {
  const latest = useRef(h);
  latest.current = h;
  const everDrew = useRef(false);

  const mounted = useRef(performance.now());
  useEffect(() => {
    const onDraw = () => {
      // A frame of an empty graph proves nothing: wait for the first one with notes.
      if (everDrew.current || sigma.getGraph().order === 0) return;
      everDrew.current = true;
      const ms = Math.round(performance.now() - mounted.current);
      // One bounded readback, inside the render (the buffer is not preserved).
      const gl = sigma.getWebGLContext?.();
      const drawn = gl ? hasDrawnPixel(gl) : null;
      const nodes = latest.current.nodes ?? 0;
      const pixels = drawn === null ? "" : `, canvas pixels drawn: ${drawn ? "yes" : "no"}`;
      logger.log("info", "app", `graph first frame drawn: ${nodes} nodes after ${ms} ms${pixels}`);
      if (drawn === false && nodes > 0 && latest.current.inView?.() !== false) {
        logger.warn("app", "graph first frame produced no pixels (WebGL drew nothing)");
      }
    };
    sigma.on("afterRender", onDraw);
    return () => {
      sigma.off("afterRender", onDraw);
    };
  }, [sigma]);

  useEffect(() => {
    const el = sigma.getContainer();
    let timer: ReturnType<typeof setTimeout> | null = null;
    let reported = false;
    const check = () => {
      if (!isEmpty(el) || !latest.current.isActive) {
        if (timer) clearTimeout(timer);
        timer = null;
        if (reported) latest.current.onSizeProblem(false);
        reported = false;
      } else if (timer === null && !reported) {
        timer = setTimeout(() => {
          timer = null;
          if (!isEmpty(el)) return;
          reported = true;
          logger.warn("app", "graph canvas area has no size");
          latest.current.onSizeProblem(true);
        }, SIZE_GRACE_MS);
      }
    };
    check();
    const ro = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(check);
    ro?.observe(el);
    return () => {
      ro?.disconnect();
      if (timer) clearTimeout(timer);
      // The problem belongs to this mount: a remount or a hidden tab must not leave it showing.
      if (reported) latest.current.onSizeProblem(false);
    };
  }, [sigma, h.isActive]);

  useEffect(() => {
    if (!h.isActive || !h.hasNotes || everDrew.current) return;
    if (isEmpty(sigma.getContainer())) return; // the size watcher owns that case
    const timer = setTimeout(() => {
      if (everDrew.current) return;
      logger.warn("app", "graph canvas never drew");
      latest.current.onNeverDrew();
    }, DRAW_WATCHDOG_MS);
    return () => clearTimeout(timer);
  }, [sigma, h.isActive, h.hasNotes]);
}
