/**
 * The editor selection as `selection` refs (one per selected range): what "Add selection to chat"
 * quotes, and what a drag of editor text onto the composer quotes. The snapshot is taken from the live document (unsaved edits
 * count, the open-tabs decision); the lines are the 1-based ones the prompt footer names (the one
 * computation, `selectionsOf`, also run at dragstart). Pure; the vault root comes from the caller.
 */
import type { EditorView } from "@codemirror/view";
import { editorNotePath } from "@/lib/editor-views";
import {
  MAX_SELECTION_RANGES,
  nonEmptyRanges,
  selectionsOf,
  type ActiveSelection,
} from "@/hooks/editor-api";
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";
import {
  editorDragSourceOf,
  isTooManyEditorDrag,
  type ActiveEditorDrag,
} from "@/lib/editor-drag-source";
import { relativeInVault } from "@/lib/paths";
import type { SelectionRef } from "./events";

/** A selection (path as the tab has it) as a ref, null when it lies outside the vault. */
export function selectionRefOf(sel: ActiveSelection, root: string | null): SelectionRef | null {
  if (!root) return null;
  const rel = relativeInVault(sel.path, root);
  if (!rel) return null;
  return {
    kind: "selection",
    path: rel,
    text: sel.text,
    fromLine: sel.fromLine,
    toLine: sel.toLine,
  };
}

/** The selected ranges of `view` as refs, in document order: empty when it is collapsed or the
 *  view shows nothing inside the vault. A single range is a list of one. Every range passes
 *  through: the cap is enforced once, where refs are pinned or sent. */
export function selectionRefsOfView(view: EditorView, root: string | null): SelectionRef[] {
  const content = view.state.doc.toString();
  const path = view.state.facet(editorNotePath)();
  return refsOf(selectionsOf(path, content, nonEmptyRanges(view.state.selection)), root);
}

/** What a drop of note text carries: the refs of the dragged ranges, or the "too many" marker. */
export type SelectionDrop = { refs: SelectionRef[]; tooMany: boolean };

/** What a drop of editor text carries here: the refs of the dragged ranges (empty for any other
 *  drag, a foreign text drop, files, and a source outside the vault), or `tooMany` for the marker
 *  a drag of more than `MAX_SELECTION_RANGES` ranges sets. A drop with refs or `tooMany` is the
 *  composer's to claim; anything else stays plain text or a file. */
export function selectionDropOf(data: DataTransfer | null, root: string | null): SelectionDrop {
  return selectionDropOfDrag(
    { source: editorDragSourceOf(data), tooMany: isTooManyEditorDrag(data) },
    root,
  );
}

/** The same, for the drag the OS dispatcher reports by position only (`activeEditorDrag`). */
export function selectionDropOfDrag(drag: ActiveEditorDrag, root: string | null): SelectionDrop {
  return { refs: refsOf(drag.source, root), tooMany: drag.tooMany };
}

const refsOf = (sels: readonly ActiveSelection[], root: string | null): SelectionRef[] =>
  sels.flatMap((s) => selectionRefOf(s, root) ?? []);

/** The one notice for a selection set the message cannot carry. */
export function showSelectionLimitNotice(): void {
  showEditorNotice(`At most ${MAX_SELECTION_RANGES} selections per message`);
}
