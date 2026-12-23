import { EditorView } from "@codemirror/view";
import type { KeyboardEvent } from "react";
import { useEmbeddedFile } from "@/hooks/use-embedded-file";
import { activateLink, keyIntent, linkHandlers, type LinkTarget } from "@/lib/link-activation";
import { CHART_EMBED_HEIGHT } from "../lib/embeds";
import { Chart } from "./chart";
import { openChartFullscreen } from "./chart-fullscreen";

/**
 * A chart shown in a note: a picture, redrawn when its data or its file changes. A plain click or
 * Enter opens it full screen, middle click and Cmd/Ctrl+click its tab, like any link; the note is
 * never touched. The box has one height in every state, so nothing below it moves while it loads.
 */
export function ChartEmbed({
  target,
  notePath,
  host,
}: {
  target: string;
  notePath: string;
  /** The widget's element: how the full screen finds the editor that owns it. */
  host: HTMLElement;
}) {
  const file = useEmbeddedFile(target, notePath);
  const frame = {
    "data-chart-embed": true,
    className: "overflow-clip rounded-md border border-[var(--line-subtler)]",
    // a figure in the text, set in the app's font, not the note's
    style: { height: CHART_EMBED_HEIGHT, fontFamily: "var(--ui-font)" },
  };
  if (file.status !== "ready") {
    return (
      <div {...frame} role="status">
        <div className="px-3 py-2 text-[12px] text-[var(--text-muted)]">
          {file.status === "loading"
            ? `Loading ${target}`
            : file.status === "missing"
              ? `Chart not found: ${target}`
              : file.message}
        </div>
      </div>
    );
  }
  const link: LinkTarget = { kind: "file", path: file.path };
  const open = () => {
    const root = host.closest<HTMLElement>(".cm-editor");
    openChartFullscreen(file.path, root ? (EditorView.findFromDOM(root) ?? undefined) : undefined);
  };
  // a plain click opens the full screen; every other gesture is the shared link's
  const onKeyDown = (e: KeyboardEvent) => {
    const intent = keyIntent(e.nativeEvent);
    if (!intent) return;
    e.preventDefault();
    if (intent === "current") open();
    else activateLink(link, intent);
  };
  return (
    <div
      {...frame}
      className={`${frame.className} cursor-pointer`}
      role="link"
      tabIndex={0}
      aria-label={`Chart ${target}`}
      {...linkHandlers(link, { onCurrent: open })}
      onKeyDown={onKeyDown}
    >
      <Chart path={file.path} picture />
    </div>
  );
}
