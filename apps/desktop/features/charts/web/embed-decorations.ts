// A chart embedded in a note: `![[Sales.chart]]` alone on a line renders the chart as a picture
// (`components/chart-embed.tsx`). Where an embed may stand and the decoration shape are core's
// (`lib/block-embed.ts`), as is the React host (`lib/react-block-widget.ts`).
import { EditorView } from "@codemirror/view";
import { createElement, type ReactElement } from "react";
import { blockEmbeds, embedInParagraph } from "@/lib/block-embed";
import { closeFullscreenWithEditor } from "@/lib/fullscreen-overlay";
import { HeightMemory, ReactBlockWidget } from "@/lib/react-block-widget";
import { ChartEmbed } from "./components/chart-embed";
import { CHART_EMBED_HEIGHT, parseChartEmbedLine } from "./lib/embeds";

const PADDING = 6;
const heightCache = new HeightMemory(CHART_EMBED_HEIGHT + 2 * PADDING, 100);

class ChartEmbedWidget extends ReactBlockWidget {
  protected readonly className = "cm-chart-embed";
  protected readonly heights = heightCache;

  constructor(
    readonly target: string,
    readonly notePath: string,
  ) {
    super();
  }

  eq(other: ChartEmbedWidget): boolean {
    return this.notePath === other.notePath && this.target === other.target;
  }

  protected heightKey(): string {
    return this.target;
  }

  protected content(_host: HTMLElement, view: EditorView): ReactElement {
    return createElement(ChartEmbed, { target: this.target, notePath: this.notePath, view });
  }
}

/** The feature's one editor extension (`index.ts`). */
export function chartEmbedDecorations() {
  return [
    blockEmbeds(
      "Paragraph",
      (state, node) => embedInParagraph(state, node, parseChartEmbedLine),
      (target, note) => new ChartEmbedWidget(target, note),
    ),
    EditorView.baseTheme({ ".cm-chart-embed": { padding: `${PADDING}px 0` } }),
    // the full screen of an embed closes with the note
    closeFullscreenWithEditor(),
  ];
}
