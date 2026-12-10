import {
  emptyMeta,
  serializeChatNote,
  type ChatNoteDoc,
  type ChatNoteMessage,
} from "@features/agent/web/lib/chat-note";

/** Synthetic text only: a generated chat of the shape that opens slowly (few turns, one huge
 *  pasted table, assistant answers with tables, many tool rows). No real content. */
export type BigChatShape = {
  turns: number;
  /** rows and per-row bytes of the pasted table in turn `pasteTurn` */
  pasteRows: number;
  pasteRowBytes: number;
  pasteCols: number;
  pasteTurn: number;
  /** assistant answer: paragraphs, tables, rows per table */
  answerParagraphs: number;
  answerTables: number;
  tableRows: number;
  toolsPerTurn: number;
};

export const H1_SHAPE: BigChatShape = {
  turns: 10,
  pasteRows: 89,
  pasteRowBytes: 2630,
  pasteCols: 72,
  pasteTurn: 2,
  answerParagraphs: 12,
  answerTables: 3,
  tableRows: 12,
  toolsPerTurn: 2,
};

/** Many small turns, each with a table: the other way a chat can be big. */
export const LONG_SHAPE: BigChatShape = {
  turns: 300,
  pasteRows: 0,
  pasteRowBytes: 0,
  pasteCols: 0,
  pasteTurn: -1,
  answerParagraphs: 4,
  answerTables: 1,
  tableRows: 8,
  toolsPerTurn: 3,
};

const pad = (s: string, n: number) => s + " ".repeat(Math.max(0, n - s.length));

export function table(rows: number, cols: number, cell: number): string {
  const row = (f: (c: number) => string) =>
    `| ${Array.from({ length: cols }, (_, c) => pad(f(c), cell)).join(" | ")} |`;
  return [
    row((c) => `Col ${c}`),
    `| ${Array.from({ length: cols }, () => "-".repeat(cell)).join(" | ")} |`,
    ...Array.from({ length: rows }, (_, r) => row((c) => `v${(r * 7 + c) % 97}`)),
  ].join("\n");
}

function answer(shape: BigChatShape, t: number): string {
  const parts: string[] = [];
  for (let p = 0; p < shape.answerParagraphs; p++) {
    parts.push(
      `## Section ${t}.${p}\n\nSome **bold** text and \`code\` with a [[Note ${p}]] link, then words. `.repeat(
        2,
      ),
    );
  }
  for (let k = 0; k < shape.answerTables; k++)
    parts.splice(2 + k, 0, table(shape.tableRows, 5, 14));
  return parts.join("\n\n");
}

export function bigChatDoc(
  shape: BigChatShape,
  id = "11111111-2222-4333-8444-555555555555",
): ChatNoteDoc {
  const messages: ChatNoteMessage[] = [];
  for (let t = 0; t < shape.turns; t++) {
    const at = Date.UTC(2026, 11, 1) + t * 60_000;
    const cols = shape.pasteCols;
    const cell = Math.round(shape.pasteRowBytes / Math.max(1, cols)) - 3;
    messages.push({
      role: "user",
      id: `u${t}`,
      at,
      text:
        t === shape.pasteTurn
          ? `Here is the data:\n\n${table(shape.pasteRows, cols, cell)}\n\nAnalyse it.`
          : `Question number ${t}, please check the **plan**.`,
    });
    messages.push({
      role: "assistant",
      id: `a${t}`,
      at: at + 30_000,
      reason: "completed",
      text: answer(shape, t),
      tools: Array.from({ length: shape.toolsPerTurn }, (_, k) => ({
        id: `tool-${t}-${k}`,
        tool: "Bash",
        input: { command: `echo ${t} ${k}`, description: "Run a command" },
        outcome: "ok" as const,
      })),
    });
  }
  return {
    meta: { ...emptyMeta(id, Date.UTC(2026, 11, 1)), title: "Synthetic", turns: shape.turns },
    messages,
    trimmed: 0,
    extraFrontmatter: "",
  };
}

export const bigChatNote = (shape: BigChatShape) => serializeChatNote(bigChatDoc(shape));
