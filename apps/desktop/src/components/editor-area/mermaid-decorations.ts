import { Decoration, EditorView, WidgetType } from "@codemirror/view";
import { syntaxTree } from "@codemirror/language";
import { foldableSyntaxFacet } from "@/lib/prosemark-core/main";
import { parseFencedCode } from "./fenced-code";
import { codeBlockText } from "@/lib/prosemark-core/codeBlockText";
import { renderMermaid, renderMermaidAsync } from "./mermaid-renderer";
import { MERMAID_CANVAS_HEIGHT, MermaidCanvasHandle, mountMermaidCanvas } from "./mermaid-canvas";
import { openMermaidFullscreen } from "./mermaid-fullscreen";
import "./mermaid-canvas.css";

// Outer widget padding (top + bottom). `mermaid-canvas.css` splits this
// evenly across top/bottom so `estimatedHeight` matches the rendered box.
const WIDGET_VERTICAL_PADDING = 16;

// Map keyed by wrapper DOM element so `updateDOM` and `destroy` can find the
// live canvas handle without round-tripping through CodeMirror state. Weak so
// disposed wrappers don't leak.
const widgetHandles = new WeakMap<HTMLElement, MermaidCanvasHandle>();

// The fence text each wrapper last asked for: a load that lands after a newer edit drops its result.
const latestFence = new WeakMap<HTMLElement, string>();

// Pele is not loaded yet: wait for it, then fill the frame in place (the source text still
// updates now, so the inline editor stays in step).
function renderInto(wrapper: HTMLElement, body: string, fenceText: string): void {
  latestFence.set(wrapper, fenceText);
  widgetHandles.get(wrapper)?.updateSource(null, fenceText);
  void renderMermaidAsync(body).then((diagram) => {
    if (latestFence.get(wrapper) !== fenceText) return;
    widgetHandles.get(wrapper)?.updateSource(diagram, fenceText);
  });
}

/**
 * Mermaid widget. Identity is the fence text: it determines both the body
 * (which drives the SVG cache) and the inline editor's content. The Edit-code
 * toggle lives entirely inside the canvas frame, so it never participates in
 * widget identity and a toggle never triggers a CodeMirror rebuild.
 */
class MermaidWidget extends WidgetType {
  constructor(
    readonly body: string,
    readonly fenceText: string,
  ) {
    super();
  }

  eq(other: MermaidWidget): boolean {
    return this.fenceText === other.fenceText;
  }

  // Fixed height regardless of diagram size, so the heightmap settles on a
  // stable value immediately.
  get estimatedHeight(): number {
    return MERMAID_CANVAS_HEIGHT + WIDGET_VERTICAL_PADDING;
  }

  toDOM(view: EditorView): HTMLElement {
    const wrapper = document.createElement("div");
    wrapper.className = "cm-mermaid-widget";
    wrapper.contentEditable = "false";

    const host = document.createElement("div");
    host.className = "cm-mermaid-canvas";
    host.tabIndex = 0;
    wrapper.append(host);

    const ariaLabel = `Mermaid diagram: ${this.body.split("\n")[0]}`;
    const onExpand = () => openMermaidFullscreen(this.body, ariaLabel);
    const onSourceChange = (next: string) => writeFenceText(view, host, next);

    // Synchronous render once Pele is loaded (and the SVG cache makes repeat
    // calls O(map lookup)): the wrapper paints with its final SVG in the same
    // frame it enters the DOM. The first diagram of a session finds Pele not
    // loaded and mounts an empty frame that `renderInto` fills in. The frame
    // is a fixed height, so the late render shifts nothing.
    const diagram = renderMermaid(this.body);
    const handle = mountMermaidCanvas(host, {
      diagram,
      ariaLabel,
      source: this.fenceText,
      onSourceChange,
      // The live document, not the text this widget was built from.
      copySource: () => {
        const fence = findEnclosingFencedCode(view, host);
        return fence ? codeBlockText(view.state, fence) : this.body;
      },
      onExpand,
    });
    widgetHandles.set(wrapper, handle);
    if (diagram === null) renderInto(wrapper, this.body, this.fenceText);

    return wrapper;
  }

  // Called when the new widget isn't `eq` to the old one but CM is willing to
  // reuse the existing DOM. Returning `true` keeps the DOM (and the nested
  // editor's focus, selection, scroll, history) intact across source changes.
  updateDOM(dom: HTMLElement, _view: EditorView): boolean {
    const handle = widgetHandles.get(dom);
    if (!handle) return false;
    const diagram = renderMermaid(this.body);
    if (diagram === null) renderInto(dom, this.body, this.fenceText);
    else {
      latestFence.set(dom, this.fenceText);
      handle.updateSource(diagram, this.fenceText);
    }
    return true;
  }

  destroy(dom: HTMLElement): void {
    const handle = widgetHandles.get(dom);
    handle?.destroy();
    widgetHandles.delete(dom);
  }

  ignoreEvent(): boolean {
    // The canvas owns all pointer/keyboard interaction inside the widget.
    // Without this CodeMirror would also process clicks and try to place the
    // caret at the replaced range, hijacking the toggle and zoom buttons.
    return true;
  }
}

/**
 * Find the FencedCode node enclosing the position of `host` in the document.
 *
 * `posAtDOM` for a Decoration.replace widget that covers `[node.from, node.to]`
 * resolves at the boundary; we try side=-1 first and fall back to side=1.
 */
function findEnclosingFencedCode(view: EditorView, host: HTMLElement) {
  const pos = view.posAtDOM(host);
  const tree = syntaxTree(view.state);
  for (const side of [-1, 1] as const) {
    let node = tree.resolveInner(pos, side);
    while (node.name !== "FencedCode" && node.parent) node = node.parent;
    if (node.name === "FencedCode") return node;
  }
  return null;
}

/**
 * Dispatch a transaction on the outer view replacing the *entire fence*
 * (opening marker, info string, body, closing marker) with `next`. Position
 * is resolved live from the syntax tree at call time, so it stays correct
 * even as text above the fence shifts.
 *
 * If the user breaks the fence syntax mid-edit (e.g. they delete the closing
 * ```), the parser stops recognizing it as a FencedCode on the next rebuild
 * and the widget collapses to raw markdown — that's the natural consequence
 * of editing the full fence, and the user can recover by completing the
 * fence again.
 */
function writeFenceText(view: EditorView, host: HTMLElement, next: string): void {
  const fence = findEnclosingFencedCode(view, host);
  if (!fence) return;
  if (view.state.doc.sliceString(fence.from, fence.to) === next) return;
  view.dispatch({
    changes: { from: fence.from, to: fence.to, insert: next },
    // No `selection` field: leave the outer selection where it was. The
    // widget owns its own focus (inside the nested editor) and we don't
    // want to scroll the outer viewport.
  });
}

const mermaidFoldExtension = foldableSyntaxFacet.of({
  nodePath: "FencedCode",
  keepDecorationOnUnfold: true,
  buildDecorations: (state, node) => {
    const parsed = parseFencedCode(state, node);
    if (!parsed) return undefined;

    if (!parsed.info.trim().toLowerCase().startsWith("mermaid")) return undefined;
    // A fence without its closing ``` is still being typed. Replacing it would
    // swallow the line under the caret and push the caret out of the block,
    // so it stays plain source until the writer closes it.
    if (!parsed.closed) return undefined;

    const body = parsed.source.trim();
    if (!body) return undefined;

    const fenceText = state.doc.sliceString(node.from, node.to);
    const widget = new MermaidWidget(body, fenceText);
    // Always replace the entire fence with the rendered canvas. Editing
    // happens inside the canvas (a nested editor panel), not by exposing
    // the underlying markdown via selection — so there's no preview/edit
    // decoration switch.
    return Decoration.replace({ widget, block: true, inclusiveStart: true }).range(
      node.from,
      node.to,
    );
  },
});

export function mermaidDecorations() {
  return [mermaidFoldExtension];
}
