// The footnote items of a CodeMirror state: the Lezer tree (`prosemark-core/markdown/footnotes.ts`)
// read into the neutral items `model.ts` numbers. The editor is the only reader of the tree; every
// other reader scans text with `syntax.ts` and feeds the same model.
import { syntaxTree } from "@codemirror/language";
import type { EditorState } from "@codemirror/state";
import type { SyntaxNode, Tree } from "@lezer/common";
import { buildFootnoteModel, type FootnoteItem, type FootnoteModel } from "./model";

/** Where a definition's text starts: its first block, or just after `[^label]: ` when it has none. */
function definitionTextFrom(node: SyntaxNode): number {
  let end = node.from;
  for (let child = node.firstChild; child; child = child.nextSibling) {
    if (child.name !== "FootnoteMark" && child.name !== "FootnoteLabel") return child.from;
    end = child.to;
  }
  return end;
}

/** Every reference, inline footnote and definition in the note, in document order. Footnotes inside
 *  a footnote's own text are not listed (a footnote does not nest). */
export function scanFootnotes(state: EditorState, tree: Tree = syntaxTree(state)): FootnoteItem[] {
  const { doc } = state;
  const items: FootnoteItem[] = [];
  tree.iterate({
    enter(ref) {
      switch (ref.name) {
        case "FootnoteReference": {
          const label = ref.node.getChild("FootnoteLabel");
          if (!label) return false;
          items.push({
            kind: "reference",
            label: doc.sliceString(label.from, label.to),
            from: ref.from,
            to: ref.to,
          });
          return false;
        }
        case "InlineFootnote":
          items.push({
            kind: "inline",
            from: ref.from,
            to: ref.to,
            contentFrom: ref.from + 2,
            contentTo: ref.to - 1,
          });
          return false;
        case "FootnoteDefinition": {
          const label = ref.node.getChild("FootnoteLabel");
          if (!label) return false;
          const contentFrom = definitionTextFrom(ref.node);
          items.push({
            kind: "definition",
            label: doc.sliceString(label.from, label.to),
            from: ref.from,
            to: ref.to,
            contentFrom,
            contentTo: Math.max(ref.to, contentFrom),
          });
          return false;
        }
      }
    },
  });
  return items;
}

/** The footnote model of the note in `state`, from `tree` when the caller holds a newer one than
 *  the state's (`ensureSyntaxTree` returns it without storing it). */
export function footnoteModelOf(state: EditorState, tree?: Tree): FootnoteModel {
  return buildFootnoteModel(scanFootnotes(state, tree));
}
