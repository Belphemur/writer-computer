import { describe, expect, test } from "vite-plus/test";
import stamp from "@shared/note-stamp.json";
import type { PropertyRow } from "../src/lib/frontmatter-properties";
import { adoptStamp, isStampRow } from "../src/lib/note-timestamps";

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
    // a save that was not stamped has no front matter to take from
    expect(adoptStamp(live, "Body only\n")).toBe(live);
    expect(adoptStamp(null, written("title: A"))).toBeNull();
  });

  test("keeps the buffer's own text for a key the patcher cannot write", () => {
    const live = "title: [unclosed";
    expect(adoptStamp(live, written("title: A\nupdated_at: 2026-12-18T19:42:07Z"))).toBe(live);
  });
});

describe("the rows Writer keeps", () => {
  test("agree with the shared vectors", () => {
    for (const c of stamp.ownedRows as { key: string; value: unknown; owned: boolean }[]) {
      const row = { key: c.key, value: c.value, kind: "text" } as unknown as PropertyRow;
      expect(isStampRow(row), JSON.stringify(c)).toBe(c.owned);
    }
  });
});
