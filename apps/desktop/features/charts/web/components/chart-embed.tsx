import type { EditorView } from "@codemirror/view";
import { useState } from "react";
import { embeddedFileText, useEmbeddedFile } from "@/hooks/use-embedded-file";
import { usePaneShown } from "@/hooks/use-pane-shown";
import { embedLinkProps } from "@/lib/link-activation";
import { CHART_EMBED_HEIGHT } from "../lib/embeds";
import { Chart } from "./chart";
import { openChartFullscreen } from "./chart-fullscreen";

/**
 * A chart shown in a note: a picture, redrawn when its data or its file changes, and only while its
 * tab is the one on screen. A plain click or Enter opens it full screen, middle click and
 * Cmd/Ctrl+click its tab, like any link; the note is never touched. The box has one height in every
 * state, so nothing below it moves while it loads.
 */
export function ChartEmbed({
  target,
  notePath,
  view,
}: {
  target: string;
  notePath: string;
  /** The editor that shows it: the full screen closes with it. */
  view: EditorView;
}) {
  const file = useEmbeddedFile(target, notePath);
  const [box, setBox] = useState<HTMLElement | null>(null);
  const isActive = usePaneShown(box);
  const frame = {
    ref: setBox,
    "data-chart-embed": true,
    className: "overflow-clip rounded-md border border-[var(--line-subtler)]",
    // a figure in the text, set in the app's font, not the note's
    style: { height: CHART_EMBED_HEIGHT, fontFamily: "var(--ui-font)" },
  };
  if (file.status !== "ready") {
    return (
      <div {...frame} role="status">
        <div className="px-3 py-2 text-[12px] text-[var(--text-muted)]">
          {embeddedFileText(file, "Chart", target)}
        </div>
      </div>
    );
  }
  const { path } = file;
  return (
    <div
      {...frame}
      className={`${frame.className} cursor-pointer`}
      aria-label={`Chart ${target}`}
      {...embedLinkProps({ kind: "file", path }, () => openChartFullscreen(path, view))}
    >
      <Chart path={path} isActive={isActive} picture />
    </div>
  );
}
