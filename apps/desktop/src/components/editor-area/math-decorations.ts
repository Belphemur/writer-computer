import type { EditorState } from "@codemirror/state";
import { Decoration, type EditorView, WidgetType } from "@codemirror/view";
import type { SyntaxNodeRef } from "@lezer/common";
import {
  foldableSyntaxFacet,
  selectAllDecorationsOnSelectExtension,
} from "@/lib/prosemark-core/main";
import {
  renderMath,
  renderMathAsync,
  type MathRenderError,
  type MathRenderResult,
} from "./math-renderer";
import "./math-widget.css";

class MathWidget extends WidgetType {
  constructor(
    public formula: string,
    public display: boolean,
  ) {
    super();
  }

  eq(other: MathWidget): boolean {
    return this.formula === other.formula && this.display === other.display;
  }

  toDOM(view: EditorView) {
    const span = document.createElement("span");
    span.className = this.display ? "cm-math-widget cm-math-display" : "cm-math-widget";

    const result = renderMath(this.formula, this.display);
    if (result) {
      this.paint(span, result);
      return span;
    }

    // KaTeX is loading (first formula of the session): show the source dimmed, then swap in
    // the render. The height changes when it lands, so ask CodeMirror to re-measure while the
    // user may still be interacting (docs/editor.md, scroll anchoring).
    span.classList.add("cm-math-pending");
    span.textContent = this.source();
    void renderMathAsync(this.formula, this.display).then((late) => {
      span.classList.remove("cm-math-pending");
      this.paint(span, late);
      view.requestMeasure();
    });
    return span;
  }

  private source(): string {
    return this.display ? `$$${this.formula}$$` : `$${this.formula}$`;
  }

  private paint(span: HTMLElement, result: MathRenderResult | MathRenderError) {
    if (result.error !== undefined) {
      // Fail visibly: show the raw source styled as an error with the KaTeX
      // message on hover, never an empty gap.
      span.classList.add("cm-math-error");
      span.textContent = this.source();
      span.title = result.error;
      return;
    }
    // KaTeX markup rendered with `trust: false` from renderMath — the formula
    // text cannot inject markup of its own.
    span.innerHTML = result.html;
  }

  // Let mousedown reach the editor so the click-to-edit selection handler runs.
  ignoreEvent(_event: Event) {
    return false;
  }
}

function mathFormulaRange(node: SyntaxNodeRef): { from: number; to: number } | null {
  const formula = node.node.getChild("MathFormula");
  return formula ? { from: formula.from, to: formula.to } : null;
}

export function mathDecorations() {
  return [
    foldableSyntaxFacet.of({
      nodePath: "Math",
      buildDecorations: (state: EditorState, node: SyntaxNodeRef) => {
        const range = mathFormulaRange(node);
        if (!range) return;

        const formula = state.doc.sliceString(range.from, range.to);
        if (formula.trim() === "") return; // nothing to render — keep the source visible

        const display = state.doc.sliceString(node.from, node.from + 2) === "$$";
        return Decoration.replace({
          widget: new MathWidget(formula, display),
        }).range(node.from, node.to);
      },
    }),
    // Clicking a rendered formula range-selects the math node, which unfolds
    // it into editable source (same interaction as images).
    selectAllDecorationsOnSelectExtension("cm-math-widget"),
  ];
}

export const __testMathDecorations = { MathWidget };
