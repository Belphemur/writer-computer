// The target of a rendered link inside a table cell that lives outside the editor's own DOM (the
// fullscreen overlay): the inline widget is covered by the editor's link extensions, and core's
// `renderedLinkTargetAt` maps the same cell markup (`table-inline.ts`: `data-wiki-target`,
// `data-href`) onto the same openers, so a link opens identically wherever the cell is shown.
import type { EditorView } from "@codemirror/view";
import { renderedLinkTargetAt } from "@/components/editor-area/link-navigation";
import type { LinkTarget } from "@/lib/link-activation";

export interface CellLink {
  target: LinkTarget;
  /** An http(s)/mailto URL: it opens in the system browser and leaves the note where it is. */
  external: boolean;
}

export function cellLinkAt(el: Element, view: EditorView): CellLink | null {
  return renderedLinkTargetAt(el, view);
}
