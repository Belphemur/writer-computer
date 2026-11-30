/**
 * The editor selection as a `selection` ref: what "Add selection to chat" pins. The snapshot is
 * taken from the live document (unsaved edits count, the open-tabs decision); the lines are the
 * 1-based ones the prompt footer names (the one computation, `selectionLines`). Pure over the
 * view; the vault root comes from the caller.
 */
import type { EditorView } from "@codemirror/view";
import { editorNotePath } from "@/lib/editor-views";
import { selectionLines } from "@/hooks/editor-api";
import { relativeInVault } from "@/lib/paths";
import type { SelectionRef } from "./events";

/** The selection of `view` as a ref, null when it is collapsed or the view shows nothing inside
 *  the vault. */
export function selectionRefOfView(view: EditorView, root: string | null): SelectionRef | null {
  const { from, to } = view.state.selection.main;
  if (from === to) return null;
  if (!root) return null;
  const rel = relativeInVault(view.state.facet(editorNotePath)(), root);
  if (!rel) return null;
  const content = view.state.doc.toString();
  const { fromLine, toLine } = selectionLines(content, from, to);
  return {
    kind: "selection",
    path: rel,
    text: content.slice(from, to),
    fromLine,
    toLine,
  };
}
