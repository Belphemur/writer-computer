import { describe, expect, it } from "vite-plus/test";
import dateVectors from "../shared/date-vectors.json";
import stampKeys from "../shared/note-stamp.json";
import { STAMP_KEYS, isStampKey } from "../src/lib/note-timestamps";
import {
  formatStoredDate,
  formatWallDate,
  parseStoredDate,
  storedToInputValue,
} from "../src/lib/stored-date";

const NOW = new Date("2026-06-01T12:00:00Z");
const NY = "America/New_York";
const PARIS = "Europe/Paris";

describe("parseStoredDate: the one grammar, as shared/date-vectors.json pins it", () => {
  type Vector = {
    input: string;
    valid: boolean;
    year?: number;
    month?: number;
    day?: number;
    hasTime?: boolean;
    hour?: number;
    minute?: number;
    second?: number;
    millis?: number;
    offsetMinutes?: number | null;
  };

  it("reads every vector the Rust grammar reads, to the same fields", () => {
    const vectors = dateVectors.vectors as Vector[];
    expect(vectors.length).toBeGreaterThan(40);
    for (const v of vectors) {
      const got = parseStoredDate(v.input);
      if (!v.valid) {
        expect(got, `${JSON.stringify(v.input)} is not a date`).toBeNull();
        continue;
      }
      expect(got, JSON.stringify(v.input)).toEqual({
        year: v.year,
        month: v.month,
        day: v.day,
        hasTime: v.hasTime,
        hour: v.hour ?? 0,
        minute: v.minute ?? 0,
        second: v.second ?? 0,
        millis: v.millis ?? 0,
        offsetMinutes: v.offsetMinutes ?? null,
      });
    }
  });
});

describe("formatWallDate: a value Rust already printed on the local wall clock", () => {
  const NOW_ = new Date("2026-06-01T12:00:00Z");
  const value = "2026-03-29T02:30:00+01:00";

  it("shows the wall clock as written whatever zone the webview is in", () => {
    for (const zone of [undefined, "UTC", "America/Los_Angeles", "Asia/Tokyo", "Europe/Paris"]) {
      expect(formatWallDate(value, NOW_, zone)).toBe("Mar 29 02:30");
      expect(formatWallDate("2026-12-18T14:42:07-05:00", NOW_, zone)).toBe("Dec 18 14:42");
    }
    // the same text read as an instant is converted: that is `formatStoredDate`'s job
    expect(formatStoredDate(value, NOW_, "Asia/Tokyo")).toBe("Mar 29 10:30");
  });

  it("returns what is not a date as written", () => {
    expect(formatWallDate("nope", NOW_)).toBe("nope");
    expect(formatWallDate("2025-01-05", NOW_)).toBe("Jan 5, 2025");
  });
});

describe("formatStoredDate: one absolute formatter for a stored date", () => {
  it("shows a value with a Z or an offset in the zone asked, each instant with its own offset", () => {
    expect(formatStoredDate("2026-12-18T19:42:07Z", NOW, NY)).toBe("Dec 18 14:42");
    // a summer instant read in winter time and the reverse
    expect(formatStoredDate("2026-07-01T10:00:00Z", NOW, PARIS)).toBe("Jul 1 12:00");
    expect(formatStoredDate("2026-01-15T10:00:00Z", NOW, PARIS)).toBe("Jan 15 11:00");
    expect(formatStoredDate("2026-12-18T14:42:07-05:00", NOW, PARIS)).toBe("Dec 18 20:42");
    // the day can change with the zone
    expect(formatStoredDate("2026-12-18T04:42:07+09:00", NOW, NY)).toBe("Dec 17 14:42");
    expect(formatStoredDate("2026-12-18T19:42:07.250Z", NOW, NY)).toBe("Dec 18 14:42");
  });

  it("shows the year only when it is not the current one", () => {
    expect(formatStoredDate("2025-01-05T10:00:00Z", NOW, PARIS)).toBe("Jan 5, 2025 11:00");
    expect(formatStoredDate("2025-01-05", NOW)).toBe("Jan 5, 2025");
    expect(formatStoredDate("2026-11-20", NOW)).toBe("Nov 20");
  });

  it("shows a date, or a time with no zone, as written: it is already local", () => {
    expect(formatStoredDate("2026-11-20", NOW, NY)).toBe("Nov 20");
    expect(formatStoredDate("2026-11-20T14:30", NOW, NY)).toBe("Nov 20 14:30");
    expect(formatStoredDate("2026-11-20 14:30:05", NOW, PARIS)).toBe("Nov 20 14:30");
  });

  it("returns anything that is not a date as written", () => {
    for (const v of ["", "yesterday", "2026-13-01", "14:30"])
      expect(formatStoredDate(v, NOW)).toBe(v);
  });

  it("never leaves the offset or the Z in what it shows", () => {
    for (const v of ["2026-12-18T19:42:07Z", "2026-12-18T14:42:07-05:00", "2026-12-18T14:42:07"]) {
      expect(formatStoredDate(v, NOW, NY)).not.toMatch(/[Z+]|:07|-05/);
    }
  });
});

describe("storedToInputValue: the value of a native date input", () => {
  it("keeps a zone-less value and a date as they are", () => {
    expect(storedToInputValue("2026-12-18T09:30:15", "datetime")).toBe("2026-12-18T09:30");
    expect(storedToInputValue("2026-12-18 09:30", "datetime")).toBe("2026-12-18T09:30");
    expect(storedToInputValue("2026-12-18", "date")).toBe("2026-12-18");
    expect(storedToInputValue("2026-12-18T09:30:15", "date")).toBe("2026-12-18");
  });

  it("converts a value with a zone to the local time of the zone asked", () => {
    expect(storedToInputValue("2026-12-18T19:42:07Z", "datetime", NY)).toBe("2026-12-18T14:42");
    expect(storedToInputValue("2026-12-18T20:42:07+01:00", "datetime", NY)).toBe(
      "2026-12-18T14:42",
    );
    expect(storedToInputValue("2026-12-18T19:42:07Z", "datetime", PARIS)).toBe("2026-12-18T20:42");
  });

  it("converts before it cuts the date of a value with a zone", () => {
    // 02:30 UTC is still the evening before in New York, and the next day in Tokyo
    expect(storedToInputValue("2026-12-18T02:30:00Z", "date", NY)).toBe("2026-12-17");
    expect(storedToInputValue("2026-12-18T23:30:00Z", "date", "Asia/Tokyo")).toBe("2026-12-19");
    // a zone-less time and a date are already local
    expect(storedToInputValue("2026-12-18T02:30:00", "date", NY)).toBe("2026-12-18");
  });

  it("is null for a date alone asked as a datetime and for what is not a date", () => {
    expect(storedToInputValue("2026-12-18", "datetime")).toBeNull();
    expect(storedToInputValue("nope", "date")).toBeNull();
  });
});

describe("the two keys Writer owns", () => {
  it("are the ones the Rust side names (shared/note-stamp.json)", () => {
    expect([...STAMP_KEYS]).toEqual(stampKeys.keys);
    expect(isStampKey("updated_at") && isStampKey("created_at")).toBe(true);
    expect(isStampKey("updated")).toBe(false);
  });
});
