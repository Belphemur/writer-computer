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
