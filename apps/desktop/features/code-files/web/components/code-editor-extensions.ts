import {
  EditorView,
  drawSelection,
  dropCursor,
  highlightActiveLine,
  highlightActiveLineGutter,
  keymap,
  lineNumbers,
} from "@codemirror/view";
import { Compartment, EditorState, Prec, type Extension } from "@codemirror/state";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import {
  LanguageDescription,
  bracketMatching,
  foldGutter,
  foldKeymap,
  indentOnInput,
  indentUnit,
  syntaxHighlighting,
} from "@codemirror/language";
import { closeBrackets, closeBracketsKeymap } from "@codemirror/autocomplete";
import { selectNextOccurrence, selectSelectionMatches } from "@codemirror/search";
import { generalSyntaxHighlights } from "@/lib/prosemark-core/syntaxHighlighting";
import { editorSearchExtensions } from "@/components/editor-area/editor-search-extensions";
import { useEditorSearchStore } from "@/components/editor-area/editor-search-store";
import * as editorApi from "@/hooks/editor-api";
import { focusOnReveal } from "@/lib/page-visibility";
import { type IndentStyle } from "../lib/code-language";
import { codeExtraHighlightStyle } from "../lib/code-highlight-style";

/** The per-view compartments the pane reconfigures: language, indentation, wrapping, read-only, history. */
export interface CodeEditorCompartments {
  language: Compartment;
  indent: Compartment;
  wrap: Compartment;
  readOnly: Compartment;
  history: Compartment;
}

export function createCodeEditorCompartments(): CodeEditorCompartments {
  return {
    language: new Compartment(),
    indent: new Compartment(),
    wrap: new Compartment(),
    readOnly: new Compartment(),
    history: new Compartment(),
  };
}

const codeExtraHighlights = syntaxHighlighting(codeExtraHighlightStyle);

const codeTheme = EditorView.theme({
  "&": { height: "100%" },
  ".cm-content": {
    fontFamily: "var(--pm-code-font)",
    fontSize: "calc(var(--writer-editor-font-size, 16px) * 0.875)",
    lineHeight: "1.6",
    letterSpacing: "normal",
  },
  ".cm-gutters": {
    backgroundColor: "transparent",
    color: "var(--text-muted)",
    border: "none",
    fontFamily: "var(--pm-code-font)",
  },
  ".cm-activeLine": { backgroundColor: "var(--item-hover-bg)" },
  ".cm-activeLineGutter": { backgroundColor: "var(--item-hover-bg)", color: "var(--text-primary)" },
  "&.cm-focused .cm-matchingBracket": {
    backgroundColor: "var(--editor-selection-bg)",
    outline: "none",
  },
});

/** Mirror document and caret changes into the editor store; swaps and reloads carry a "writer"
 *  userEvent and are skipped (the store already holds that content). */
function storeSync(getFilePath: () => string): Extension {
  return EditorView.updateListener.of((update) => {
    const isSwap = update.transactions.some((tr) => tr.isUserEvent("writer"));
    if (update.docChanged && !isSwap) {
      editorApi.updateContent(getFilePath(), update.state.doc.toString());
    }
    if (update.selectionSet && !isSwap) {
      editorApi.updateCursorPos(getFilePath(), update.state.selection.main.head);
    }
    if (update.docChanged || update.selectionSet) {
      useEditorSearchStore.getState().bumpDocVersion(update.view);
    }
  });
}

export function indentExtension(indent: IndentStyle): Extension {
  return [indentUnit.of(indent.unit), EditorState.tabSize.of(indent.size)];
}

export function readOnlyExtension(readOnly: boolean): Extension {
  return [EditorState.readOnly.of(readOnly), EditorView.editable.of(!readOnly)];
}

export function wrapExtension(wrap: boolean): Extension {
  return wrap ? EditorView.lineWrapping : [];
}

/**
 * The code editor: one CodeMirror stack with the note editor's search overlay, store sync and
 * highlight colours, and none of the markdown live preview (no hiding, widgets, decorations).
 * Language, indentation, wrapping and read-only live in compartments the pane updates.
 */
export function createCodeEditorExtensions(options: {
  getFilePath: () => string;
  isDisposed: () => boolean;
  compartments: CodeEditorCompartments;
  indent: IndentStyle;
  wrap: boolean;
  readOnly: boolean;
}): Extension[] {
  const { compartments: c } = options;
  return [
    lineNumbers(),
    highlightActiveLineGutter(),
    foldGutter(),
    highlightActiveLine(),
    drawSelection(),
    dropCursor(),
    indentOnInput(),
    bracketMatching(),
    closeBrackets(),
    c.history.of(history()),
    c.language.of([]),
    c.indent.of(indentExtension(options.indent)),
    c.wrap.of(wrapExtension(options.wrap)),
    c.readOnly.of(readOnlyExtension(options.readOnly)),
    generalSyntaxHighlights,
    codeExtraHighlights,
    codeTheme,
    editorSearchExtensions,
    Prec.low(
      keymap.of([
        ...closeBracketsKeymap,
        ...defaultKeymap,
        ...historyKeymap,
        ...foldKeymap,
        { key: "Mod-d", run: selectNextOccurrence, preventDefault: true },
        { key: "Mod-Shift-l", run: selectSelectionMatches },
        indentWithTab,
      ]),
    ),
    storeSync(options.getFilePath),
    focusOnReveal(options.isDisposed),
  ];
}

/** Load a language's support and return it as an extension (`[]` when it fails to load). */
export async function loadLanguageExtension(
  description: LanguageDescription | null,
): Promise<Extension> {
  if (!description) return [];
  try {
    const support = await description.load();
    return support;
  } catch {
    return [];
  }
}
