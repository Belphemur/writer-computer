// @vitest-environment jsdom
// `anchorPosition`: where a link's anchor points in the note the editor shows, the one reading for
// a link in the same note and for a note opened at an anchor. A heading slug reveals its heading;
// `^id` (what `linkAnchor` keeps for `[[Note#^id]]` and a Markdown link passes as written) reveals
// the table that id names, at its header line.
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { describe, expect, test, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));

import { linkAnchor } from "../src/lib/wiki-links";
import {
  anchorNotFoundNotice,
  anchorPosition,
} from "../src/components/editor-area/link-navigation";

const NOTE =
  "# Budget\n\nSome text.\n\n## Sales\n\n| month | revenue |\n| --- | --- |\n| Jan | 10 |\n\n^sales-q3\n";

function at(content: string, anchor: string): string | undefined {
  const view = new EditorView({ state: EditorState.create({ doc: content }) });
  const pos = anchorPosition(view, content, anchor);
  view.destroy();
  return pos === undefined ? undefined : content.slice(pos, content.indexOf("\n", pos));
}

describe("anchorPosition", () => {
  test("[[Budget#^sales-q3]] reveals the table, a heading link its heading", () => {
    expect(at(NOTE, linkAnchor("Budget", "^sales-q3")!)).toBe("| month | revenue |");
    expect(at(NOTE, linkAnchor("Budget", "Sales")!)).toBe("## Sales");
  });
  test("block ids match without regard to case; the id directly under the table works too", () => {
    expect(at(NOTE, "^Sales-Q3")).toBe("| month | revenue |");
    expect(at("| a |\n| - |\n| 1 |\n^t\n", "^t")).toBe("| a |");
  });
  test("a missing id is not found, and says it was a block", () => {
    expect(at(NOTE, "^nope")).toBeUndefined();
    expect(at("```\n| a |\n| - |\n\n^t\n```\n", "^t")).toBeUndefined();
    expect(anchorNotFoundNotice("^nope", "Budget.md")).toBe('Block "^nope" not found in Budget.md');
    expect(anchorNotFoundNotice("intro", "this document")).toBe(
      'Heading "#intro" not found in this document',
    );
  });
});
