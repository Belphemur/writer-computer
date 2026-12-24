// A file embedded in a note, `![[Name.ext]]` alone on a line, drawn by a block widget: the one
// implementation behind the Bases, drawing, PDF and chart embeds. A feature says what a line means
// (`parse`) and which widget shows it (`ReactBlockWidget`); this owns where an embed may stand and
// the decoration shape (docs/editor.md): the source line is replaced by the widget while the
// selection is away, and stays visible and editable, with the widget below it, while the selection
// touches it. Both ride on `foldableSyntaxFacet`, so the arrow-key reveal comes for free.
import type { EditorState, Extension, Range } from "@codemirror/state";
import { Decoration, type WidgetType } from "@codemirror/view";
import type { SyntaxNodeRef } from "@lezer/common";
import { editorNotePath } from "@/lib/editor-views";
import { foldableSyntaxFacet } from "@/lib/prosemark-core/main";

export interface FoundEmbed<E> {
  /** The whole block: the embed line (or a fence, for a feature that has one). */
  from: number;
  to: number;
  embed: E;
}

/**
 * The embed a node is, or null. Only a `Paragraph` that is a direct child of the document counts,
 * so front matter, code, HTML comments, list items and quotes never hold one; a paragraph that
 * continues onto another line is not an embed.
 */
export function embedInParagraph<E>(
  state: EditorState,
  node: SyntaxNodeRef,
  parse: (line: string) => E | null,
): FoundEmbed<E> | null {
  if (node.name !== "Paragraph" || node.node.parent?.name !== "Document") return null;
  const line = state.doc.lineAt(node.from);
  if (node.to > line.to) return null;
  const embed = parse(line.text);
  return embed === null ? null : { from: line.from, to: line.to, embed };
}

/** An extension that draws the embeds `find` sees in nodes named `nodePath`; `widget` gets the
 *  absolute path of the note that holds them. */
export function blockEmbeds<E>(
  nodePath: string,
  find: (state: EditorState, node: SyntaxNodeRef) => FoundEmbed<E> | null,
  widget: (embed: E, notePath: string) => WidgetType,
): Extension {
  return foldableSyntaxFacet.of({
    nodePath,
    keepDecorationOnUnfold: true,
    buildDecorations: (state, node, touches): Range<Decoration> | undefined => {
      const found = find(state, node);
      if (!found) return undefined;
      const w = widget(found.embed, state.facet(editorNotePath)());
      // `side: 1` puts a block widget after the line it is anchored on (the default is above it).
      return touches
        ? Decoration.widget({ widget: w, block: true, side: 1 }).range(found.to, found.to)
        : Decoration.replace({ widget: w, block: true }).range(found.from, found.to);
    },
  });
}
