import { dashMarkdownSyntaxExtension, emojiMarkdownSyntaxExtension } from "../fold";
import { escapeMarkdownSyntaxExtension } from "../hide";
import { additionalMarkdownSyntaxTags } from "../syntaxHighlighting";
import { frontmatterMarkdownSyntaxExtension } from "./frontmatter";
import { footnoteMarkdownSyntaxExtension } from "./footnotes";
import { nestedLinkAsPlainText } from "./nestedLinkAsPlainText";
import { mathMarkdownSyntaxExtension } from "./mathMarkdown";
import { spaceDestinationLinksMarkdownSyntaxExtension } from "./spaceDestinationLinks";
import { setextDashUnderlineExtension } from "./setextDashUnderline";
import { blockIdAfterTableExtension } from "./blockIdAfterTable";

export { markdownTags } from "./tags";
export {
  FRONTMATTER_LANGUAGE_LABEL,
  isFrontmatterNode,
  frontmatterMarkdownSyntaxExtension,
} from "./frontmatter";
export { footnoteMarkdownSyntaxExtension } from "./footnotes";
export { nestedLinkAsPlainText } from "./nestedLinkAsPlainText";
export { escapeMarkdownSyntaxExtension } from "../hide";
export { additionalMarkdownSyntaxTags } from "../syntaxHighlighting";
export { emojiMarkdownSyntaxExtension, dashMarkdownSyntaxExtension } from "../fold";
export { mathDelimiterTag, mathFormulaTag, mathMarkdownSyntaxExtension } from "./mathMarkdown";
export { spaceDestinationLinksMarkdownSyntaxExtension } from "./spaceDestinationLinks";
export { setextDashUnderlineExtension } from "./setextDashUnderline";
export { blockIdAfterTableExtension } from "./blockIdAfterTable";

export const prosemarkMarkdownSyntaxExtensions = [
  additionalMarkdownSyntaxTags,
  frontmatterMarkdownSyntaxExtension,
  spaceDestinationLinksMarkdownSyntaxExtension,
  nestedLinkAsPlainText,
  escapeMarkdownSyntaxExtension,
  emojiMarkdownSyntaxExtension,
  dashMarkdownSyntaxExtension,
  mathMarkdownSyntaxExtension,
  footnoteMarkdownSyntaxExtension,
  setextDashUnderlineExtension,
  blockIdAfterTableExtension,
];
