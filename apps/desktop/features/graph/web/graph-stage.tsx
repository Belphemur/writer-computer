// The drawing area of the graph tab: the WebGL canvas, the list fallback (WebGL unavailable, a
// lost context with "Reload graph", or the Nodes toggle for screen readers), the truncated banner,
// the info card of the selected node and the edge tooltip.
import {
  Component,
  type ErrorInfo,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import type { GraphCamera } from "@/components/editor-area/page-kinds";
import type { LinkIntent } from "@/lib/link-activation";
import { logger } from "@/lib/logger";
import { openNode } from "./actions";
import { describeWebgl } from "./canvas-diagnostics";
import { errorSource } from "./canvas-health";
import { GraphCanvas, webglAvailable, type CanvasApi, type GraphCanvasProps } from "./graph-canvas";
import { graphStats, type GraphStats } from "./ipc";
import { NodeCard } from "./node-card";
import type { NodeAttrs, NodeSpec } from "./model";
import { NodeList } from "./node-list";
import { GraphProgress } from "./graph-progress";
import { visiblePhase } from "./progress";
import { type GraphSettings } from "./settings";
import type { GraphSurface } from "./use-graph-surface";

export interface GraphStageProps {
  surface: GraphSurface;
  settings: GraphSettings;
  center: string | null;
  isActive: boolean;
  matches?: ReadonlySet<string> | null;
  camera?: GraphCamera;
  pins?: Record<string, [number, number]>;
  onCameraChange?: (c: GraphCamera) => void;
  onPinsChange?: (p: Record<string, [number, number]>) => void;
  focusHere?: (path: string) => void;
  apiRef?: React.MutableRefObject<CanvasApi | null>;
  centerRequest?: { key: string; n: number } | null;
  /** The Nodes list toggle is on (also the fallback when WebGL is missing). */
  listOpen: boolean;
}

function useTruncatedStats(truncated: boolean): GraphStats | null {
  const [stats, setStats] = useState<GraphStats | null>(null);
  useEffect(() => {
    if (!truncated) return;
    let stale = false;
    graphStats().then(
      (s) => !stale && setStats(s),
      () => undefined,
    );
    return () => {
      stale = true;
    };
  }, [truncated]);
  return stats;
}

/** Sigma throws while it mounts when the webview cannot make a WebGL context after all (the probe
 *  passed, the real attributes did not): caught here so the tab shows the list and says why, never
 *  a blank. */
class CanvasBoundary extends Component<
  { onError: (error: Error) => void; children: ReactNode },
  { failed: boolean }
> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  componentDidCatch(error: Error, info: ErrorInfo) {
    // Class and top frame only: a message can carry a note key (a path).
    logger.error("react", `graph canvas failed: ${errorSource(error)}`, {
      stack: `component stack:${info.componentStack ?? ""}`,
    });
    this.props.onError(error);
  }
  render() {
    return this.state.failed ? null : this.props.children;
  }
}

export function GraphStage(p: GraphStageProps) {
  const { surface, settings } = p;
  const [unavailable] = useState(() => !webglAvailable());
  /** Why the canvas is not drawing (context lost, a render error, a zero-size area), or null. */
  const [failure, setFailure] = useState<string | null>(null);
  const lost = failure !== null;
  // Once per mount: what the webview offers (tells apart the Linux failure modes in the log).
  useEffect(() => {
    logger.log(
      "info",
      "app",
      `graph mount: webgl probe ${unavailable ? "failed" : "passed"}, ${describeWebgl()}`,
    );
    if (unavailable)
      logger.error("app", "graph needs WebGL 2: the webview returned no webgl2 context");
  }, [unavailable]);
  // The boundary logged the cause (source `react`, with the stack); the view says only that.
  const canvasFailed = () => setFailure("The graph could not draw.");
  const [size0, setSize0] = useState(false);
  const [reloadKey, setReloadKey] = useState(0);
  const [edgeHover, setEdgeHover] = useState<{ title: string; x: number; y: number } | null>(null);
  const [selection, setSelection] = useState<string[]>([]);
  const selectionRef = useRef(selection);
  selectionRef.current = selection;
  const truncated = surface.data.slice?.truncated ?? false;
  const limit = surface.data.slice?.limit ?? 0;
  const stats = useTruncatedStats(truncated);

  const open = (node: NodeAttrs | NodeSpec, intent: LinkIntent) => {
    if ("anchor" in node) return;
    if (node.kind === "cluster")
      return void (node.cluster && surface.drill?.openCluster(node.cluster));
    void openNode(node, intent);
  };

  const [, redraw] = useState(0);
  const ownApi = useRef<CanvasApi | null>(null);
  const apiRef = p.apiRef ?? ownApi;
  const selected =
    selection.length === 1
      ? (surface.spec.nodes.find((n) => n.path === selection[0]) ?? null)
      : null;

  const menuHandlers = useMemo(() => ({ focusHere: p.focusHere }), [p.focusHere]);
  const showList = unavailable || lost || p.listOpen;

  const canvasProps: GraphCanvasProps = {
    spec: surface.spec,
    groups: surface.canvasGroups,
    hubThreshold: surface.config.display.hubThreshold,
    forces: settings.forces,
    animate: settings.animate,
    labelRatio: settings.labelRatio,
    labelMode: surface.config.display.labels,
    overview: surface.overview,
    center: p.center,
    propertyLabels: surface.labels,
    matches: p.matches ?? null,
    isActive: p.isActive,
    camera: p.camera,
    pins: p.pins,
    onCameraChange: p.onCameraChange,
    onPinsChange: p.onPinsChange,
    onOpenNode: (node, intent) => open(node, intent),
    menuHandlers,
    onEdgeHover: setEdgeHover,
    onSelection: setSelection,
    onContextLost: () => {
      logger.error("app", "graph WebGL context lost");
      setFailure("The graphics context was lost.");
    },
    onNeverDrew: () => setFailure("The graph could not draw."),
    onSizeProblem: setSize0,
    apiRef,
    centerRequest: p.centerRequest,
    onFrame: surface.onFrame,
  };

  return (
    <div className="relative h-full w-full overflow-hidden" data-testid="graph-stage">
      {!unavailable && (
        <div
          className={showList ? "invisible absolute inset-0" : "absolute inset-0"}
          aria-hidden={showList}
        >
          {!lost && (
            <CanvasBoundary key={reloadKey} onError={canvasFailed}>
              <GraphCanvas {...canvasProps} />
            </CanvasBoundary>
          )}
        </div>
      )}
      {showList && (
        <div className="absolute inset-0 z-10 bg-[var(--surface-primary)]">
          {lost && (
            <div
              className="flex items-center gap-2 px-3 pt-2 text-[12px] text-[var(--text-muted)]"
              role="alert"
            >
              {failure}
              <button
                type="button"
                className="rounded-md border border-[var(--line-subtle)] px-2 py-0.5 text-[var(--text-primary)]"
                onClick={() => {
                  setFailure(null);
                  setReloadKey((k) => k + 1);
                }}
              >
                Reload graph
              </button>
            </div>
          )}
          {unavailable && (
            <p className="px-3 pt-2 text-[12px] text-[var(--text-muted)]">
              WebGL 2 is unavailable. Showing a list.
            </p>
          )}
          <NodeList nodes={surface.spec.nodes} onOpen={(n, i) => void openNode(n, i)} />
        </div>
      )}
      {size0 && !showList && (
        <p
          role="alert"
          className="absolute left-1/2 top-2 z-10 -translate-x-1/2 text-[12px] text-[var(--danger)]"
        >
          The graph area has no size.
        </p>
      )}
      {truncated && (
        <div
          role="status"
          className="absolute left-1/2 top-2 z-10 -translate-x-1/2 rounded-md border border-[var(--line-subtle)] bg-[var(--surface-card)] px-3 py-1 text-[12px] text-[var(--text-secondary)]"
        >
          Showing {limit.toLocaleString()} of {(stats?.notes ?? limit).toLocaleString()} notes,
          refine with filters
        </div>
      )}
      {selected && !showList && (
        <NodeCard
          node={selected}
          pinned={apiRef.current?.isPinned(selected.key) ?? false}
          onFocus={p.focusHere ? () => p.focusHere!(selected.path) : undefined}
          onUnpin={() => {
            apiRef.current?.unpin(selected.key);
            redraw((n) => n + 1);
          }}
        />
      )}
      {edgeHover && !showList && (
        <div
          className="pointer-events-none absolute z-10 rounded-md bg-[var(--surface-card)] px-2 py-0.5 text-[11px] text-[var(--text-primary)] shadow"
          style={{ left: edgeHover.x + 12, top: edgeHover.y + 12 }}
        >
          {edgeHover.title}
        </div>
      )}
      <GraphProgress
        phase={visiblePhase(surface.phase, !unavailable && !lost)}
        drawn={surface.drawn}
        nodes={surface.spec.nodes.length}
        links={surface.spec.edges.length}
        error={surface.data.error}
        onRetry={surface.data.refetch}
      />
    </div>
  );
}
