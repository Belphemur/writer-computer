// A drawing embedded in a note: `![[Arch.excalidraw.md]]` alone on a line renders the drawing as
// a picture (`components/drawing-embed.tsx`, a React root hosted in a CodeMirror block widget).
//
// Where an embed may stand and the decoration shape are core's (`lib/block-embed.ts`), as is the
// React host (`lib/react-block-widget.ts`).
import type { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import type { SyntaxNodeRef } from "@lezer/common";
import { createElement, type ReactElement } from "react";
import { blockEmbeds, embedInParagraph } from "@/lib/block-embed";
import { closeFullscreenWithEditor } from "@/lib/fullscreen-overlay";
import { HeightMemory, ReactBlockWidget } from "@/lib/react-block-widget";
import { DrawingEmbed } from "./components/drawing-embed";
import { parseDrawingEmbedLine, type DrawingEmbed as Embed } from "./lib/embeds";

const heightCache = new HeightMemory(240, 100);

export const drawingEmbedInParagraph = (state: EditorState, node: SyntaxNodeRef) =>
  embedInParagraph(state, node, parseDrawingEmbedLine);

class DrawingEmbedWidget extends ReactBlockWidget {
  protected readonly className = "cm-drawing-embed";
  protected readonly heights = heightCache;

  constructor(
    readonly embed: Embed,
    readonly notePath: string,
  ) {
    super();
  }

  eq(other: DrawingEmbedWidget): boolean {
    return this.notePath === other.notePath && this.embed.target === other.embed.target;
  }

  protected heightKey(): string {
    return this.embed.target;
  }

  protected content(_host: HTMLElement, view: EditorView): ReactElement {
    return createElement(DrawingEmbed, {
      target: this.embed.target,
      notePath: this.notePath,
      view,
    });
  }
}

const embedTheme = EditorView.baseTheme({
  ".cm-drawing-embed": { padding: "6px 0" },
});

/** The feature's one editor extension (`index.ts`). */
export function drawingEmbedDecorations() {
  return [
    blockEmbeds(
      "Paragraph",
      drawingEmbedInParagraph,
      (embed, note) => new DrawingEmbedWidget(embed, note),
    ),
    embedTheme,
    // the full screen of an embed closes with the note
    closeFullscreenWithEditor(),
  ];
}
