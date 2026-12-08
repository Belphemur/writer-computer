import { useSettingsStore } from "@/stores/settings-store";
import {
  DEFAULT_ZOOM,
  ZOOM_SETTING_KEY,
  normalizeZoom,
  zoomByFactor,
  zoomInFrom,
  zoomOutFrom,
} from "@/lib/zoom";
import { debounce } from "@/lib/debounce";
import { logger } from "@/lib/logger";
import { registerBeforeWindowClose } from "@/lib/features/before-window-close";
import { holdReadingPosition } from "@/components/editor-area/note-zoom";
import type { Point } from "@/lib/viewer-zoom";
import type { ZoomGestureHandlers } from "@/hooks/use-zoom-gestures";

// The one write path of the note text zoom, for the keys, the palette, the status bar buttons and
// the gestures (an image tab's viewer has its own chords, `features/images`). Every path changes
// the `editor.zoom` setting; the settings store pushes it to `--writer-editor-zoom` through the
// generic cssVar binding, so there is no zoom-specific side effect. A key or a button writes the
// value; a gesture previews it (memory and CSS, no disk) and commits it once when it settles.

/** The quiet time after the last wheel notch or pinch frame before the value is saved. */
export const ZOOM_COMMIT_DELAY_MS = 300;

const currentZoom = () => normalizeZoom(useSettingsStore.getState().settings[ZOOM_SETTING_KEY]);

// The unrounded value of a wheel burst, so notches too small to move a whole percent add up.
let burst: number | null = null;
const commitSoon = debounce(commitZoom, ZOOM_COMMIT_DELAY_MS);

// Every zoom write on its way, until they settle: a close waits for it, queued behind an earlier one or not.
let outstanding: Promise<void> = Promise.resolve();
function track(write: Promise<void>): Promise<void> {
  const settled = write.catch((error) =>
    logger.warn("zoom", `saving the zoom failed: ${String(error)}`),
  );
  outstanding = Promise.all([outstanding, settled]).then(() => {});
  return settled;
}

function writeZoom(next: number) {
  commitSoon.cancel();
  burst = null;
  const { settings, setSetting, hasDraft } = useSettingsStore.getState();
  // `setSetting` skips the optimistic update for an equal value but still queues the disk write;
  // at a bound (300% and Cmd+=) that would be churn. A draft is not on disk yet, so it is
  // written even when memory already shows the value.
  if (!hasDraft(ZOOM_SETTING_KEY) && settings[ZOOM_SETTING_KEY] === next) return;
  holdReadingPosition(() => void track(setSetting(ZOOM_SETTING_KEY, next)));
}

/** Show `next` now without saving it; `commitZoom` saves it. */
export function previewZoom(next: number, anchor?: Point) {
  if (next === currentZoom()) return;
  holdReadingPosition(
    () => useSettingsStore.getState().previewSetting(ZOOM_SETTING_KEY, next),
    anchor,
  );
}

/** Save the previewed value, once. The store commits only a draft that is still current and moved
 *  from where it began (a Preferences write or reset meanwhile replaced it). Resolves when the
 *  write settled; a failed write is logged and the store rolls back. */
export function commitZoom(): Promise<void> {
  commitSoon.cancel();
  burst = null;
  return track(useSettingsStore.getState().commitDraft(ZOOM_SETTING_KEY));
}

// A window closing saves a pending gesture and waits for any zoom write still on its way.
registerBeforeWindowClose("core.note-zoom", async () => {
  await commitZoom();
  await outstanding;
});

export function zoomIn() {
  writeZoom(zoomInFrom(useSettingsStore.getState().settings[ZOOM_SETTING_KEY]));
}

export function zoomOut() {
  writeZoom(zoomOutFrom(useSettingsStore.getState().settings[ZOOM_SETTING_KEY]));
}

export function resetZoom() {
  writeZoom(DEFAULT_ZOOM);
}

let pinchStartZoom = DEFAULT_ZOOM;

/** The note page's gesture handlers for `useZoomGestures`; no `scroll`, so a plain wheel scrolls. */
export const noteZoomGestures: ZoomGestureHandlers = {
  zoomBy(factor, anchor) {
    // A burst the shown value left (Preferences, a reload) starts over from the shown value.
    if (burst !== null && Math.round(burst) !== currentZoom()) burst = null;
    burst = normalizeZoom((burst ?? currentZoom()) * factor);
    previewZoom(Math.round(burst), anchor);
    commitSoon();
  },
  pinchStart() {
    burst = null;
    pinchStartZoom = currentZoom();
  },
  pinchTo(scale, anchor) {
    previewZoom(zoomByFactor(pinchStartZoom, scale), anchor);
    commitSoon();
  },
};
