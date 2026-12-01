/**
 * The source of text dragged out of a note's editor: its own MIME type on the drag, set at
 * dragstart (`components/editor-area/editor-selection-drag.ts`) and read by whatever takes the drop
 * (the agent composer pins each range as a selection). The payload is a list of the selected
 * ranges in document order (one for a plain selection, several for Cmd/Ctrl-added ranges), each
 * with the 1-based lines of the document at dragstart (`selectionsOf`) and the note's path as its
 * tab has it. The plain-text flavour CodeMirror sets stays on the drag, so a foreign target and
 * another editor behave as before.
 */
import type { ActiveSelection } from "@/hooks/editor-api";
import { logger } from "@/lib/logger";

export const EDITOR_DRAG_MIME = "application/x-writer-editor-selection";

/** Set instead of the list when the drag holds more ranges than a message carries
 *  (`MAX_SELECTION_RANGES`): the composer claims the drop, inserts nothing and says why. */
export const EDITOR_DRAG_TOO_MANY_MIME = "application/x-writer-editor-selection-too-many";

export type EditorDragSource = readonly ActiveSelection[];

export function encodeEditorDragSource(source: EditorDragSource): string {
  return JSON.stringify(source);
}

function validRange(v: unknown): ActiveSelection | null {
  if (typeof v !== "object" || v === null) return null;
  const { path, fromLine, toLine, text } = v as Record<string, unknown>;
  if (
    typeof path !== "string" ||
    typeof text !== "string" ||
    typeof fromLine !== "number" ||
    typeof toLine !== "number" ||
    !Number.isInteger(fromLine) ||
    !Number.isInteger(toLine) ||
    fromLine < 1 ||
    toLine < fromLine ||
    text === "" ||
    // the lines must be the text's own
    text.split("\n").length !== toLine - fromLine + 1
  )
    return null;
  return { path, fromLine, toLine, text };
}

/** The source on a drag: its ranges, empty when there is none or any part is malformed. */
export function editorDragSourceOf(data: DataTransfer | null): ActiveSelection[] {
  if (!data) return [];
  try {
    const raw = data.getData(EDITOR_DRAG_MIME);
    if (!raw) return [];
    const v: unknown = JSON.parse(raw);
    if (!Array.isArray(v) || v.length === 0) return [];
    const ranges = v.map(validRange);
    return ranges.every((r) => r !== null) ? ranges : [];
  } catch {
    return [];
  }
}

/** Does the drag carry a source? (`getData` is empty during dragover; `types` is not.) */
export function hasEditorDragSource(data: DataTransfer | null): boolean {
  return (
    !!data &&
    Array.from(data.types).some((t) => t === EDITOR_DRAG_MIME || t === EDITOR_DRAG_TOO_MANY_MIME)
  );
}

/** Is the drag the "too many ranges" marker (no list)? */
export function isTooManyEditorDrag(data: DataTransfer | null): boolean {
  return !!data && Array.from(data.types).includes(EDITOR_DRAG_TOO_MANY_MIME);
}

/**
 * The drag in flight, kept beside the one on `dataTransfer`. While the window's drag-drop is on,
 * the webview delivers no HTML5 `dragenter`/`dragover`/`drop` for any drag (wry answers the OS
 * itself, so a drag of note text never reaches the page), and Tauri reports only a position. The
 * OS drop dispatcher (`lib/os-drop`) takes the drag from here on a drop with no paths.
 *
 * Order is not guaranteed: WebKit's `dragend` may fire before Tauri's drop event reaches JS. So
 * `dragend` keeps the drag unless nothing took it (`dropEffect` "none": Escape, a refused drop);
 * the first OS drop consumes it (`takeEditorDrag`); a timer clears it when the drop went outside
 * the window and no OS drop ever came. Set at dragstart (`editor-selection-drag.ts`).
 */
export type ActiveEditorDrag = { source: EditorDragSource; tooMany: boolean };

/** How long a drag outlives its `dragend`, for an OS drop that comes after it. */
export const END_BACKSTOP_MS = 1500;

let activeDrag: ActiveEditorDrag | null = null;
let backstop: ReturnType<typeof setTimeout> | null = null;

function clearActive(): void {
  activeDrag = null;
  if (backstop !== null) clearTimeout(backstop);
  backstop = null;
}

// A press anywhere means no drag is in flight (the OS sends no pointer events during one): the
// backstop for a drag whose source node was detached mid-drag, so no `dragend` ever came. Once.
if (typeof window !== "undefined") window.addEventListener("pointerdown", clearActive, true);

/** Dragstart: this drag replaces any older one. */
export function beginEditorDrag(drag: ActiveEditorDrag | null): void {
  clearActive();
  activeDrag = drag;
  if (drag) logger.log("debug", "app", "editor drag: dragstart");
}

/** Dragend with the drag's `dropEffect`. */
export function endEditorDrag(dropEffect: string): void {
  if (!activeDrag) return;
  logger.log("debug", "app", `editor drag: dragend(${dropEffect})`);
  if (dropEffect === "none") {
    clearActive();
    return;
  }
  if (backstop !== null) clearTimeout(backstop);
  backstop = setTimeout(clearActive, END_BACKSTOP_MS);
}

/** The drag in flight, left in place (the hover highlight). */
export function activeEditorDrag(): ActiveEditorDrag | null {
  return activeDrag;
}

/** An OS drop arrived (`paths` of them): the drag in flight, consumed so one drag is one drop. */
export function takeEditorDrag(paths: number): ActiveEditorDrag | null {
  const drag = activeDrag;
  logger.log("debug", "app", `editor drag: os drop(paths:${paths})${drag ? "" : " no drag"}`);
  clearActive();
  return drag;
}
