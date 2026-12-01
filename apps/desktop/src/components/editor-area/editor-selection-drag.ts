import { EditorView, ViewPlugin } from "@codemirror/view";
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
import { detectPlatform, type Platform } from "@/lib/platform";

/** Whether a press, judged after CodeMirror's own `mousedown` ran, starts a drag of the selection.
 *  CodeMirror prevents the default exactly when the press is not a drag of the primary selection
 *  (outside it, a double click, an extending or range-adding click), and so do the handlers that
 *  claim a press (links, list markers), so its verdict decides; the rest only keeps the arming off
 *  where CodeMirror's verdict does not reach: another button, a modifier, a draggable widget. */
export function pressArmsSelectionDrag(view: EditorView, event: MouseEvent): boolean {
  if (event.defaultPrevented || event.button !== 0 || event.detail > 1) return false;
  if (event.shiftKey || event.ctrlKey) return false;
  const addsRange = view.state.facet(EditorView.clickAddsSelectionRange);
  if (addsRange.length ? addsRange.some((f) => f(event)) : event.metaKey) return false;
  if (view.state.selection.main.empty) return false;
  const target = event.target instanceof Element ? event.target : null;
  if (!target || !view.contentDOM.contains(target)) return false;
  const draggable = target.closest("[draggable='true']");
  return !draggable || draggable === view.contentDOM;
}

/** macOS WebKit starts a drag of selected text only once the button has been held still for a
 *  moment (its text-drag delay); a mouse that moves at once starts a new selection instead, so only
 *  a slow trackpad press could drag. A press that is a drag of the selection therefore makes the
 *  content element draggable for that press: WebKit takes its element-drag path, which has no delay,
 *  and CodeMirror still drags the selection (the target is not a widget). Every press re-decides;
 *  release, a pointer moving with no button, blur and the drag's end clear it. */
const armSelectionDrag = ViewPlugin.fromClass(
  class {
    /** The last press CodeMirror itself took (its handlers skip a press inside a widget that
     *  ignores events); only such a press can be a drag of the selection. */
    seen: MouseEvent | null = null;
    private readonly onPress = (e: MouseEvent) => {
      this.view.contentDOM.draggable = e === this.seen && pressArmsSelectionDrag(this.view, e);
      this.seen = null;
    };
    private readonly onReset = () => this.disarm();
    private readonly onMove = (e: PointerEvent) => {
      if (e.buttons === 0) this.disarm();
    };

    constructor(private readonly view: EditorView) {
      // Bubble on the editor's root: after CodeMirror's handler on the content element.
      view.dom.addEventListener("mousedown", this.onPress);
      // A press that never bubbles here (a widget stops it) still clears a stale arming.
      window.addEventListener("mousedown", this.onReset, true);
      window.addEventListener("mouseup", this.onReset, true);
      window.addEventListener("pointermove", this.onMove, true);
      view.contentDOM.addEventListener("blur", this.onReset);
    }

    disarm(): void {
      if (this.view.contentDOM.draggable) this.view.contentDOM.draggable = false;
    }

    destroy(): void {
      this.view.dom.removeEventListener("mousedown", this.onPress);
      window.removeEventListener("mousedown", this.onReset, true);
      window.removeEventListener("mouseup", this.onReset, true);
      window.removeEventListener("pointermove", this.onMove, true);
      this.view.contentDOM.removeEventListener("blur", this.onReset);
      this.disarm();
    }
  },
  {
    eventHandlers: {
      mousedown(event) {
        this.seen = event;
        return false;
      },
    },
  },
);

const DRAG_IMAGE_CHARS = 400;

/** An element drag shows the dragged element; show the selected text instead, as a text drag does.
 *  On the body (an editor inside a transformed container would clip a fixed child), in the editor's
 *  font, removed once WebKit has taken its snapshot. */
function setTextDragImage(dataTransfer: DataTransfer, view: EditorView): void {
  const { from, to } = view.state.selection.main;
  let text = view.state.sliceDoc(from, Math.min(to, from + DRAG_IMAGE_CHARS));
  if (/[\uD800-\uDBFF]$/.test(text)) text = text.slice(0, -1);
  const image = document.createElement("div");
  image.className = "cm-selection-drag-image";
  image.style.font = getComputedStyle(view.contentDOM).font;
  image.textContent = to - from > DRAG_IMAGE_CHARS ? `${text}…` : text;
  document.body.appendChild(image);
  dataTransfer.setDragImage(image, 0, 0);
  setTimeout(() => image.remove(), 0);
}

/** Puts the source of dragged text (the note's path and, per selected range, its 1-based lines and
 *  text) on the drag next to the plain text CodeMirror sets itself, so a target that knows it (the
 *  agent composer) gets exact lines. Only where a target can use it: a note inside the vault, and
 *  never when the drag is a draggable element (an image widget: CodeMirror drags the widget, not
 *  the selection). It only adds a flavour (returns false), so a drop into an editor still moves or
 *  copies as before. */
export function editorSelectionDragExtension(platform: Platform = detectPlatform()): Extension {
  const handlers = EditorView.domEventHandlers({
    dragstart(event, view) {
      const { dataTransfer, target } = event;
      beginEditorDrag(null);
      const armed = target === view.contentDOM && view.contentDOM.draggable;
      if (armed && dataTransfer) setTextDragImage(dataTransfer, view);
      if (!dataTransfer || (!armed && target instanceof HTMLElement && target.draggable)) {
        return false;
      }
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
    dragend(event, view) {
      view.contentDOM.draggable = false;
      endEditorDrag(event.dataTransfer?.dropEffect ?? "none");
      return false;
    },
  });
  return platform === "macos" ? [handlers, armSelectionDrag] : handlers;
}
