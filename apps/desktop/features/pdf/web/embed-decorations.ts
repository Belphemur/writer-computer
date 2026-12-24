// A PDF embedded in a note: `![[paper.pdf#page=3&height=600]]` alone on a line renders the
// reader (`components/pdf-embed.tsx`, a React root hosted in a CodeMirror block widget).
//
// Where an embed may stand and the decoration shape are core's (`lib/block-embed.ts`), as is the
// React host (`lib/react-block-widget.ts`).
import type { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import type { SyntaxNodeRef } from "@lezer/common";
import { createElement, type ReactElement } from "react";
import { blockEmbeds, embedInParagraph } from "@/lib/block-embed";
import { HeightMemory, ReactBlockWidget } from "@/lib/react-block-widget";
import { PdfEmbed } from "./components/pdf-embed";
import { PDF_EMBED_DEFAULT_HEIGHT, parsePdfEmbedLine, type PdfEmbed as Embed } from "./lib/embeds";

/** The embed box plus its footer strip. */
const FOOTER_HEIGHT = 32;
const heightCache = new HeightMemory(PDF_EMBED_DEFAULT_HEIGHT + FOOTER_HEIGHT, 100);

export const pdfEmbedInParagraph = (state: EditorState, node: SyntaxNodeRef) =>
  embedInParagraph(state, node, parsePdfEmbedLine);

class PdfEmbedWidget extends ReactBlockWidget {
  protected readonly className = "cm-pdf-embed";
  protected readonly heights = heightCache;

  constructor(
    readonly embed: Embed,
    readonly notePath: string,
  ) {
    super();
  }

  eq(other: PdfEmbedWidget): boolean {
    return (
      this.notePath === other.notePath &&
      this.embed.target === other.embed.target &&
      this.embed.page === other.embed.page &&
      this.embed.height === other.embed.height
    );
  }

  protected heightKey(): string {
    return `${this.embed.target}#${this.embed.height}`;
  }

  protected content(): ReactElement {
    return createElement(PdfEmbed, {
      target: this.embed.target,
      notePath: this.notePath,
      page: this.embed.page,
      height: this.embed.height,
    });
  }
}

const embedTheme = EditorView.baseTheme({
  ".cm-pdf-embed": { padding: "6px 0" },
});

/** The feature's one editor extension (`index.ts`). */
export function pdfEmbedDecorations() {
  return [
    blockEmbeds("Paragraph", pdfEmbedInParagraph, (embed, note) => new PdfEmbedWidget(embed, note)),
    embedTheme,
  ];
}
