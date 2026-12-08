import { ZoomControl } from "@/components/zoom-control";
import { useSetting } from "@/hooks/use-settings";
import { resetZoom, zoomIn, zoomOut } from "@/hooks/zoom-api";
import { normalizeZoom } from "@/lib/zoom";

/** The note text's zoom in the status bar: − percent + , the percent resets to 100. */
export function NoteZoomItem() {
  const zoom = normalizeZoom(useSetting("editor.zoom"));
  return (
    <ZoomControl
      scale={zoom / 100}
      middle={{ kind: "reset", onReset: resetZoom }}
      testId="note-zoom"
      onZoomIn={zoomIn}
      onZoomOut={zoomOut}
    />
  );
}
