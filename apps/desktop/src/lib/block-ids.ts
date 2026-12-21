// Block ids (`^sales-q3`): Obsidian's name for a block of a note, the target of `[[Note#^id]]`.
// A structured block (a table, a list, a quote) is named by a line that holds only `^id` after
// it: the block, a blank line, the id, then a blank line or the end of the note. Writer also takes
// the id line directly under a table's last row (no blank line) as the table's name; the editor's
// grammar ends the table there (`prosemark-core/markdown/blockIdAfterTable.ts`), so it is never a
// row. The Rust twin is `markdown_mask::standalone_block_id` and `md_table::named_tables` (what the
// index records); both pass `shared/block-id-vectors.json`. SPECs/charts-spec.md, "Block ids on
// tables".

/** Letters A-Z and a-z, digits and dashes (Obsidian's rule). */
const BLOCK_ID = /^[A-Za-z0-9-]+$/;

/** The id of a line that holds only a block id (`^abc`, blanks around it allowed), else null. */
export function standaloneBlockId(line: string): string | null {
  const t = line.trim();
  if (!t.startsWith("^")) return null;
  const id = t.slice(1);
  return BLOCK_ID.test(id) ? id : null;
}

const isBlank = (line: string) => line.trim() === "";

const FENCE = /^ {0,3}(`{3,}|~{3,})/;

/**
 * For each line, whether its text is not Markdown (front matter, a fenced code block, a `$$` math
 * block, a multi-line `%%` or `<!-- -->` comment): no block id or block there. The subset of the
 * Rust scanner (`markdown_mask::opaque_lines`) the reveal needs.
 */
function opaqueLines(lines: readonly string[]): boolean[] {
  const out = lines.map(() => false);
  const mark = (from: number, to: number) => {
    for (let k = from; k <= to && k < lines.length; k++) out[k] = true;
  };
  let i = 0;
  if (lines[0]?.trimEnd() === "---") {
    const close = lines.findIndex(
      (l, k) => k > 0 && (l.trimEnd() === "---" || l.trimEnd() === "..."),
    );
    if (close > 0) {
      mark(0, close);
      i = close + 1;
    }
  }
  const closing = (from: number, test: (l: string) => boolean) => {
    for (let k = from; k < lines.length; k++) if (test(lines[k])) return k;
    return lines.length - 1;
  };
  for (; i < lines.length; i++) {
    const t = lines[i].trim();
    const fence = FENCE.exec(lines[i]);
    let last: number | null = null;
    if (fence) {
      const ch = fence[1][0];
      const n = fence[1].length;
      last = closing(i + 1, (l) => {
        const c = l.trim();
        return c.length >= n && c === ch.repeat(c.length);
      });
    } else if (t.startsWith("$$") && !(t.length > 2 && t.endsWith("$$"))) {
      last = closing(i + 1, (l) => l.includes("$$"));
    } else {
      for (const [open, close] of [
        ["%%", "%%"],
        ["<!--", "-->"],
      ] as const) {
        if (t.startsWith(open) && !t.slice(open.length).includes(close)) {
          last = closing(i + 1, (l) => l.includes(close));
          break;
        }
      }
    }
    if (last !== null) {
      mark(i, last);
      i = last;
    }
  }
  return out;
}

function splitLines(content: string): string[] {
  return content.split("\n").map((l) => (l.endsWith("\r") ? l.slice(0, -1) : l));
}

/**
 * The 1-based line where the block `^id` names starts (a table's header line), or null when no
 * line of the note holds that id alone. Ids match without regard to case; a repeated id names its
 * first block.
 */
export function findBlockLine(content: string, id: string): number | null {
  const want = id.replace(/^\^/, "").toLowerCase();
  const lines = splitLines(content.replace(/^\uFEFF/, ""));
  const opaque = opaqueLines(lines);
  for (let k = 0; k < lines.length; k++) {
    if (opaque[k] || standaloneBlockId(lines[k])?.toLowerCase() !== want) continue;
    const next = k + 1;
    if (next < lines.length && !isBlank(lines[next]) && !opaque[next]) continue; // glued to text
    let p = k - 1;
    while (p >= 0 && !opaque[p] && isBlank(lines[p])) p--;
    if (p < 0 || opaque[p]) continue; // names nothing, or a code block
    while (p > 0 && !opaque[p - 1] && !isBlank(lines[p - 1])) p--;
    return p + 1;
  }
  return null;
}

/**
 * The 1-based line of the block id that names a block ending on line `end`, or null: blank lines
 * (or none), then a line holding only `^id`, then a blank line or the end. `line(n)` reads line n.
 */
export function blockIdLineAfter(
  line: (n: number) => string,
  lines: number,
  end: number,
): number | null {
  let n = end + 1;
  while (n <= lines && isBlank(line(n))) n++;
  if (n > lines || standaloneBlockId(line(n)) === null) return null;
  return n === lines || isBlank(line(n + 1)) ? n : null;
}
