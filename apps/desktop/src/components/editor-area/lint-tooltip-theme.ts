// The card layout of CodeMirror's lint tooltip, shared by every feature that draws diagnostics
// (spelling, lint): the editor's UI size, theme tokens only. It is still the library's tooltip (no
// new overlay layer, design.md section 4). The opaque surface itself (background, border, radius,
// shadow, width) is in App.css inside `@layer components`, the one place that can outrank both
// CodeMirror's base theme and an Obsidian plugin's `!important` in `@layer plugins`. A feature
// adds its own card content rules.
import { EditorView } from "@codemirror/view";

export const lintTooltipTheme = EditorView.baseTheme({
  ".cm-tooltip-lint .cm-diagnostic": {
    padding: "8px 10px",
    margin: "0",
    borderLeft: "none",
    fontSize: "13px",
    lineHeight: "1.4",
    color: "var(--text-primary)",
  },
});
