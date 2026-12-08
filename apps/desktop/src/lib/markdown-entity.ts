// The text of a Markdown entity node (`&amp;`, `&#38;`, `&#x26;`): the one decoder behind a table
// cell and a footnote. An unknown name is returned as written.
export function decodeMarkdownEntity(entity: string): string {
  const fromCodePoint = (codePoint: number): string =>
    Number.isInteger(codePoint) && codePoint >= 0 && codePoint <= 0x10ffff
      ? String.fromCodePoint(codePoint)
      : entity;

  if (entity.startsWith("&#x") || entity.startsWith("&#X")) {
    return fromCodePoint(Number.parseInt(entity.slice(3, -1), 16));
  }
  if (entity.startsWith("&#")) {
    return fromCodePoint(Number.parseInt(entity.slice(2, -1), 10));
  }

  switch (entity) {
    case "&amp;":
      return "&";
    case "&apos;":
      return "'";
    case "&gt;":
      return ">";
    case "&lt;":
      return "<";
    case "&nbsp;":
      return "\u00a0";
    case "&quot;":
      return '"';
    default:
      return entity;
  }
}
