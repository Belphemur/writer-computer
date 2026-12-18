import { describe, expect, it } from "vite-plus/test";
import stampKeys from "../shared/note-stamp.json";
import { STAMP_KEYS, isStampKey } from "../src/lib/note-timestamps";
import { formatStoredDate, storedToInputValue } from "../src/lib/stored-date";

const NOW = new Date("2026-06-01T12:00:00Z");
const NY = "America/New_York";
const PARIS = "Europe/Paris";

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

  it("converts a value with a zone to the local time of the device", () => {
    const at = new Date("2026-12-18T19:42:07Z");
    const pad = (n: number) => String(n).padStart(2, "0");
    const local = `${at.getFullYear()}-${pad(at.getMonth() + 1)}-${pad(at.getDate())}T${pad(at.getHours())}:${pad(at.getMinutes())}`;
    expect(storedToInputValue("2026-12-18T19:42:07Z", "datetime")).toBe(local);
    expect(storedToInputValue("2026-12-18T20:42:07+01:00", "datetime")).toBe(local);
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
