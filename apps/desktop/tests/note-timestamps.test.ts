import { describe, expect, test } from "vite-plus/test";
import stamp from "@shared/note-stamp.json";
import type { PropertyRow } from "../src/lib/frontmatter-properties";
import {
  adoptStamp,
  isEligibleNote,
  isOwnedRow,
  isStampOnlyChange,
  isStampRow,
  NOTE_TIMESTAMPS_SETTING,
} from "../src/lib/note-timestamps";

const written = (fm: string, body = "Body\n") => `---\n${fm}\n---\n${body}`;

describe("adoptStamp", () => {
  test("takes the two values into the live front matter and touches nothing else", () => {
    const live =
      "title: A # keep\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-10T09:00:00Z\nk: [a, b]";
    const out = adoptStamp(
      live,
      written(
        "title: A # keep\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-18T19:42:07Z\nk: [a, b]",
      ),
    );
    expect(out).toBe(
      "title: A # keep\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-18T19:42:07Z\nk: [a, b]",
    );
  });

  test("adds the keys the note did not hold, to a front matter or to a note without one", () => {
    const both = "created_at: 2026-12-18T19:42:07Z\nupdated_at: 2026-12-18T19:42:07Z";
    expect(adoptStamp("title: A", written(`title: A\n${both}`))).toBe(`title: A\n${both}`);
    expect(adoptStamp(null, written(both))).toBe(both);
    expect(adoptStamp("", written(both))).toBe(both);
  });

  test("is the live text itself when nothing changes", () => {
    const live = "updated_at: 2026-12-18T19:42:07Z";
    expect(adoptStamp(live, written(live))).toBe(live);
    expect(adoptStamp(null, written("title: A"))).toBeNull();
  });

  test("keeps the buffer's own text when the block would not parse after the edit", () => {
    const live = "title: [unclosed";
    expect(adoptStamp(live, written("title: A\nupdated_at: 2026-12-18T19:42:07Z"))).toBe(live);
  });

  test("mirrors the written entry exactly: an empty or garbled value, and a removed key", () => {
    const live = "title: A\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-10T09:00:00Z";
    // a value that is empty on the disk is empty in the buffer
    expect(
      adoptStamp(live, written("title: A\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at:")),
    ).toBe("title: A\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at:");
    // a garbled one too, as written
    expect(
      adoptStamp(live, written("title: A\ncreated_at: soon\nupdated_at: 2026-12-10T09:00:00Z")),
    ).toBe("title: A\ncreated_at: soon\nupdated_at: 2026-12-10T09:00:00Z");
    // a key the disk does not have is not in the buffer
    expect(adoptStamp(live, written("title: A\nupdated_at: 2026-12-10T09:00:00Z"))).toBe(
      "title: A\nupdated_at: 2026-12-10T09:00:00Z",
    );
    expect(adoptStamp(live, written("title: A"))).toBe("title: A");
    // a written text with no block at all has no keys
    expect(adoptStamp(live, "Body\n")).toBe("title: A");
  });

  test("leaves a note whose front matter is in the document (CRLF, a BOM) as it is", () => {
    const crlf = "---\r\nupdated_at: 2026-12-18T19:42:07Z\r\n---\r\nBody\r\n";
    expect(adoptStamp(null, crlf)).toBeNull();
    const bom = "\ufeff---\nupdated_at: 2026-12-18T19:42:07Z\n---\nBody\n";
    expect(adoptStamp(null, bom)).toBeNull();
  });
});

describe("the rows Writer keeps", () => {
  test("agree with the shared vectors", () => {
    for (const c of stamp.ownedRows as { key: string; value: unknown; owned: boolean }[]) {
      const row = { key: c.key, value: c.value, kind: "text" } as unknown as PropertyRow;
      expect(isStampRow(row), JSON.stringify(c)).toBe(c.owned);
      // read-only only while the vault keeps the keys
      expect(isOwnedRow(row, true), JSON.stringify(c)).toBe(c.owned);
      expect(isOwnedRow(row, false), JSON.stringify(c)).toBe(false);
    }
  });

  test("the switch is the schema's vault setting", () => {
    expect(NOTE_TIMESTAMPS_SETTING).toBe("workspace.note-timestamps");
  });
});

describe("a change of the two keys only", () => {
  const base = "---\ntitle: T\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
  test("is told from a change of anything else", () => {
    expect(
      isStampOnlyChange(base, base.replace("2026-12-10T09:00:00Z", "2026-12-18T19:42:07Z")),
    ).toBe(true);
    // a block created for a note that had none, a key added
    expect(isStampOnlyChange("Body\n", "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nBody\n")).toBe(
      true,
    );
    expect(isStampOnlyChange(base, base.replace("title: T", "title: U"))).toBe(false);
    expect(isStampOnlyChange(base, base.replace("Body", "More"))).toBe(false);
    // the same text is no change
    expect(isStampOnlyChange(base, base)).toBe(false);
  });

  // the pairs Rust's `stamp_hash` is tested against (`note_stamp::tests`): LF, CRLF, a BOM, no
  // front matter, a block the stamp creates, a body or another key changed beside it
  test.each(stamp.stampOnly)("reads $before -> $after as stampOnly=$stampOnly", (v) => {
    expect(isStampOnlyChange(v.before, v.after)).toBe(v.stampOnly);
  });
});

describe("a change of line ends or a BOM is another program's edit, never a stamp", () => {
  const lf = "---\ntitle: T\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
  test.each([
    ["LF to CRLF", lf, lf.replace(/\n/g, "\r\n")],
    ["CRLF to LF", lf.replace(/\n/g, "\r\n"), lf],
    ["a BOM added", lf, `\uFEFF${lf}`],
    ["a BOM removed", `\uFEFF${lf}`, lf],
    [
      "a stamp and the line ends together",
      lf,
      lf.replace("2026-12-10", "2026-12-18").replace(/\n/g, "\r\n"),
    ],
  ])("%s", (_name, before, after) => {
    expect(isStampOnlyChange(before, after)).toBe(false);
  });
});

describe("which notes carry the keys", () => {
  test.each(stamp.eligibility)("$path: $eligible", (v) => {
    expect(isEligibleNote(v.path)).toBe(v.eligible);
  });
});
