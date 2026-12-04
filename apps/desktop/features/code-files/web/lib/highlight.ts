import { syntaxHighlighting } from "@codemirror/language";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { highlightTree } from "@lezer/highlight";
import shared from "@shared/code-files.json";
import type { LineHighlighter } from "@/lib/code-highlight";
import { generalHighlightStyle } from "@/lib/prosemark-core/syntaxHighlighting";
import { codeLanguageFor } from "./code-language";
import { codeExtraHighlightStyle } from "./code-highlight-style";

/**
 * The `code-files.highlight` service's work (core's `lib/code-highlight.ts`): the file name picks
 * a language through the same registry the editor uses (`codeLanguageFor`, so `.py` and `.md`
 * alike), the text is parsed once, and each line's spans are worked out only when asked. The
 * colours are the code editor's own styles (`generalHighlightStyle` and the code extras), the one
 * table; their style modules are mounted once.
 */
export const EDITOR_STYLES = [generalHighlightStyle, codeExtraHighlightStyle] as const;

let mounted = false;
/** An editor mounts the style modules of its highlight styles into the document; a detached
 *  one, destroyed at once, does that for the text coloured outside any editor. (Calling
 *  `StyleModule.mount` directly would need `style-mod` as a direct dependency.) */
function mountStyles() {
  if (mounted) return;
  mounted = true;
  new EditorView({
    state: EditorState.create({ extensions: EDITOR_STYLES.map((s) => syntaxHighlighting(s)) }),
    parent: document.createElement("div"),
  }).destroy();
}

export async function lineHighlighter(
  fileName: string,
  text: string,
): Promise<LineHighlighter | null> {
  // a text the code editor opens read-only is not worth colouring
  if (text.length > shared.readOnlyBytes) return null;
  const description = codeLanguageFor(fileName);
  if (!description) return null;
  const support = await description.load();
  mountStyles();
  const tree = support.language.parser.parse(text);
  const starts = [0];
  for (let i = text.indexOf("\n"); i !== -1; i = text.indexOf("\n", i + 1)) starts.push(i + 1);
  return (line) => {
    const from = starts[line];
    if (from === undefined) return [];
    const to = starts[line + 1] !== undefined ? starts[line + 1]! - 1 : text.length;
    const spans: { from: number; to: number; cls: string }[] = [];
    highlightTree(
      tree,
      EDITOR_STYLES,
      (f, t, cls) => spans.push({ from: f - from, to: t - from, cls }),
      from,
      to,
    );
    return spans;
  };
}
