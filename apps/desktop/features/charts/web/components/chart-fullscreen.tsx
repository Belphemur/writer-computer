import type { EditorView } from "@codemirror/view";
import { createRoot } from "react-dom/client";
import { closeFullscreen, openFullscreen } from "@/lib/fullscreen-overlay";
import { getFileStem } from "@/lib/paths";
import { Chart } from "./chart";

/** A chart full screen, interactive, in core's one shell (`lib/fullscreen-overlay.ts`): Esc, Close
 *  or a backdrop press close it. Opening its source closes it first. */
export function openChartFullscreen(path: string, owner?: EditorView): void {
  const title = getFileStem(path);
  const handle = openFullscreen({
    label: `Chart ${title}`,
    title,
    className: "writer-chart-fullscreen",
    owner,
    onClose: () => root.unmount(),
  });
  handle.body.style.overflow = "clip"; // the chart fills it and takes the wheel
  const root = createRoot(handle.body);
  root.render(<Chart path={path} beforeOpen={closeFullscreen} />);
}
