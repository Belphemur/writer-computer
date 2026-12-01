import { EditorView } from "@codemirror/view";
import type { Extension } from "@codemirror/state";
import { MAX_SELECTION_RANGES, nonEmptyRanges, selectionsOf } from "@/hooks/editor-api";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import {
  EDITOR_DRAG_MIME,
  beginEditorDrag,
  endEditorDrag,
  EDITOR_DRAG_TOO_MANY_MIME,
  encodeEditorDragSource,
} from "@/lib/editor-drag-source";
import { editorNotePath } from "@/lib/editor-views";
import { relativeInVault } from "@/lib/paths";

/** Puts the source of dragged text (the note's path and, per selected range, its 1-based lines and
 *  text) on the drag next to the plain text CodeMirror sets itself, so a target that knows it (the
 *  agent composer) gets exact lines. Only where a target can use it: a note inside the vault, and
 *  never when the drag is a draggable element (an image widget: CodeMirror drags the widget, not
 *  the selection). It only adds a flavour (returns false), so a drop into an editor still moves or
 *  copies as before. */
export function editorSelectionDragExtension(): Extension {
  return EditorView.domEventHandlers({
    dragstart(event, view) {
      const { dataTransfer, target } = event;
      beginEditorDrag(null);
      if (!dataTransfer || (target instanceof HTMLElement && target.draggable)) return false;
      const ranges = nonEmptyRanges(view.state.selection);
      const path = view.state.facet(editorNotePath)();
      const root = getWorkspaceRoot();
      if (ranges.length === 0 || !root || !relativeInVault(path, root)) return false;
      if (ranges.length > MAX_SELECTION_RANGES) {
        dataTransfer.setData(EDITOR_DRAG_TOO_MANY_MIME, String(ranges.length));
        beginEditorDrag({ source: [], tooMany: true });
        return false;
      }
      const content = view.state.doc.toString();
      const source = selectionsOf(path, content, ranges);
      dataTransfer.setData(EDITOR_DRAG_MIME, encodeEditorDragSource(source));
      beginEditorDrag({ source, tooMany: false });
      return false;
    },
    dragend(event) {
      endEditorDrag(event.dataTransfer?.dropEffect ?? "none");
      return false;
    },
  });
}
