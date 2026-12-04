import { HighlightStyle } from "@codemirror/language";
import { tags } from "@lezer/highlight";

/** Code tokens the note palette does not colour (functions, properties, numbers, operators),
 *  mapped onto the same `--pm-syntax-*` variables so they match fenced code blocks. */
export const codeExtraHighlightStyle = HighlightStyle.define([
  {
    tag: [tags.function(tags.variableName), tags.function(tags.propertyName)],
    color: "var(--pm-syntax-definition-variable)",
  },
  { tag: [tags.propertyName, tags.attributeName], color: "var(--pm-syntax-definition-property)" },
  { tag: [tags.number, tags.integer, tags.float], color: "var(--pm-syntax-literal)" },
  { tag: [tags.tagName, tags.heading], color: "var(--pm-syntax-keyword)" },
  {
    tag: [tags.meta, tags.processingInstruction],
    color: "var(--pm-syntax-special-variable-macro)",
  },
  { tag: tags.variableName, color: "var(--pm-syntax-local-variable)" },
]);
