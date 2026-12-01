import { EditorView, ViewPlugin, drawSelection } from "@codemirror/view";
import { hasPlatformModifier } from "@/lib/link-activation";
import { type Compartment, EditorState, type Extension, Prec } from "@codemirror/state";
import { html } from "@codemirror/lang-html";
import { markdown } from "@codemirror/lang-markdown";
import { history } from "@codemirror/commands";
import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import { tags } from "@lezer/highlight";
import { GFM } from "@lezer/markdown";
import {
  prosemarkBasicSetup,
  prosemarkBaseThemeSetup,
  prosemarkMarkdownSyntaxExtensions,
} from "@/lib/prosemark-core/main";
import * as editorApi from "@/hooks/editor-api";
import { featureEditorExtensions } from "@/lib/features/editor-extensions";
import { editorNotePath } from "@/lib/editor-views";
import { calloutDecorations } from "./callout-decorations";
import { dragFreezeExtensions } from "./drag-selection-gate";
import { editorSelectionDragExtension } from "./editor-selection-drag";
import { editorBodyContextMenuExtension } from "./editor-body-menu";
import { editorClipboardExtension } from "./editor-clipboard";
import { imageInsertExtension } from "./editor-image-insert";
import { editorSearchExtensions } from "./editor-search-extensions";
import { useEditorSearchStore } from "./editor-search-store";
import { headingDecorations } from "./heading-decorations";
import { htmlBlockDecorations, htmlBlockParserExtension } from "./html-block-decorations";
import { imageSrcResolver } from "./image-src-resolver";
import { linkNavigationExtension } from "./link-navigation";
import { markdownFormatting } from "./markdown-formatting";
import { mathDecorations } from "./math-decorations";
import { mermaidDecorations } from "./mermaid-decorations";
import { tagDecorations } from "./tag-decorations";
import { viewportParsePlugin } from "./viewport-parse";
import { wikiLinkExtension } from "./wiki-link-extension";

// Focus the editor when its pane is revealed (tab switch). Panes hide via an
// `invisible` class, so watch for that flipping off.
function focusOnRevealExtension(isDisposed: () => boolean): Extension {
  return ViewPlugin.define((view) => {
    const pane = view.dom.closest<HTMLElement>("[data-pane]");
    if (!pane) return { destroy() {} };

    let wasHidden = pane.classList.contains("invisible");

    const mo = new MutationObserver(() => {
      if (isDisposed()) return;
      const isHidden = pane.classList.contains("invisible");
      if (wasHidden && !isHidden) {
        view.focus();
      }
      wasHidden = isHidden;
    });

    mo.observe(pane, { attributes: true, attributeFilter: ["class"] });

    return { destroy: () => mo.disconnect() };
  });
}

const headingWeightHighlight = Prec.highest(
  syntaxHighlighting(
    HighlightStyle.define([
      { tag: tags.strong, fontWeight: "600" },
      { tag: tags.heading, fontWeight: "600" },
      { tag: tags.heading1, fontWeight: "600" },
      { tag: tags.heading2, fontWeight: "600" },
      { tag: tags.heading3, fontWeight: "600" },
      { tag: tags.heading4, fontWeight: "600" },
      { tag: tags.heading5, fontWeight: "600" },
      { tag: tags.heading6, fontWeight: "600" },
    ]),
  ),
);

// Mirror document, caret and selection changes into the editor store. Swaps and
// reloads carry a "writer" userEvent and are skipped: the store already has that
// content and the caret is being restored, not moved. A swap or reload also
// clears the selection mirror of the file it leaves and the one it shows — both
// were mirrored from a document this view no longer holds.
export function storeSyncExtension(getFilePath: () => string): Extension {
  let lastPath: string | null = getFilePath();
  return EditorView.updateListener.of((update) => {
    const isSwap = update.transactions.some((tr) => tr.isUserEvent("writer"));
    const path = getFilePath();
    if (isSwap) {
      if (lastPath && lastPath !== path)
        editorApi.updateSelections(lastPath, editorApi.NO_SELECTION);
      editorApi.updateSelections(path, editorApi.NO_SELECTION);
    }
    if (update.docChanged && !isSwap) {
      editorApi.updateContent(path, update.state.doc.toString());
    }
    if (update.selectionSet && !isSwap) {
      editorApi.updateCursorPos(path, update.state.selection.main.head);
      editorApi.updateSelections(path, editorApi.nonEmptyRanges(update.state.selection));
    }
    if (update.docChanged || update.selectionSet) {
      useEditorSearchStore.getState().bumpDocVersion(update.view);
    }
    lastPath = path;
  });
}

// Several selected ranges in one note: Cmd (macOS) / Ctrl (elsewhere) plus a click or drag adds a
// range, the platform modifier the links use (`hasPlatformModifier`). A press on a link is claimed
// by the link binding first (it opens the link, no range is added); anywhere else it adds a range.
// The agent ships each non-empty range as its own selection (spec 3.11).
export const multiRangeSelection = [
  EditorState.allowMultipleSelections.of(true),
  EditorView.clickAddsSelectionRange.of((event) => hasPlatformModifier(event)),
];

// The HTML dialect lang-markdown parses inline and block HTML with. Its
// default auto-closes a tag as soon as its `>` is typed; in prose that puts
// `</details>` after the caret, and a writer who types their own closing tag
// ends up with two.
const htmlTagLanguage = html({ matchClosingTags: false, autoCloseTags: false });

export function createEditorExtensions(
  getFilePath: () => string,
  isDisposed: () => boolean,
  historyCompartment: Compartment,
): Extension[] {
  return [
    markdown({
      codeLanguages: languages,
      extensions: [GFM, prosemarkMarkdownSyntaxExtensions, htmlBlockParserExtension],
      htmlTagLanguage,
    }),
    linkNavigationExtension(getFilePath, isDisposed),
    editorBodyContextMenuExtension(getFilePath, isDisposed),
    // Undo history lives in its own compartment so a tab swap can reset it
    // (reconfigure out and back in) without tearing down the rest of the setup.
    historyCompartment.of(history()),
    prosemarkBasicSetup(),
    editorSearchExtensions,
    // Freeze unfurl/fold decisions while a pointer drag is in flight, so the
    // text doesn't reflow under the cursor as the live selection sweeps
    // across markdown nodes. Drives prosemark's `unfurlFreezeFacet` from a
    // pointerdown selection snapshot; the unfreeze on pointerup re-asserts
    // selection so a single rebuild runs against the final live ranges.
    dragFreezeExtensions,
    multiRangeSelection,
    drawSelection(),
    prosemarkBaseThemeSetup(),
    headingWeightHighlight,
    viewportParsePlugin,
    // The note this editor shows, for contributed extensions that need it.
    editorNotePath.of(getFilePath),
    // Contributed by built-in features (tables, the Obsidian host's plugin extensions and
    // markdown processors, ...): loaded lazily, switchable live.
    featureEditorExtensions(),
    calloutDecorations(getFilePath),
    htmlBlockDecorations(),
    mermaidDecorations(),
    mathDecorations(),
    headingDecorations,
    imageSrcResolver(getFilePath),
    wikiLinkExtension(getFilePath, isDisposed),
    tagDecorations(),
    markdownFormatting,
    storeSyncExtension(getFilePath),
    editorSelectionDragExtension(),
    editorClipboardExtension(getFilePath),
    imageInsertExtension(getFilePath, isDisposed),
    focusOnRevealExtension(isDisposed),
  ];
}
