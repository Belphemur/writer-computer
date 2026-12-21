import { describe, expect, it } from "vite-plus/test";
import dateVectors from "../shared/date-vectors.json";
import dateFormatVectors from "../shared/date-format-vectors.json";
import stampKeys from "../shared/note-stamp.json";
import { STAMP_KEYS, isStampKey } from "../src/lib/note-timestamps";
import {
  formatStoredDate,
  formatStoredDateFull,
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
    for (const timeZone of [
      undefined,
      "UTC",
      "America/Los_Angeles",
      "Asia/Tokyo",
      "Europe/Paris",
    ]) {
      expect(formatWallDate(value, { dateFormat: "iso", now: NOW_, timeZone })).toBe("03-29 02:30");
      expect(
        formatWallDate("2026-12-18T14:42:07-05:00", { dateFormat: "iso", now: NOW_, timeZone }),
      ).toBe("12-18 14:42");
    }
    // the same text read as an instant is converted: that is `formatStoredDate`'s job
    expect(formatStoredDate(value, { dateFormat: "iso", now: NOW_, timeZone: "Asia/Tokyo" })).toBe(
      "03-29 10:30",
    );
  });

  it("returns what is not a date as written", () => {
    expect(formatWallDate("nope", { now: NOW_ })).toBe("nope");
    expect(formatWallDate("2025-01-05", { locale: "en-US", now: NOW_ })).toBe("Jan 5, 2025");
  });
});

describe("formatStoredDate: one absolute formatter for a stored date", () => {
  it("system: shows the locale's short date and time, year only outside the current year", () => {
    const at = (value: string, locale: string, timeZone = NY) =>
      formatStoredDate(value, { locale, now: NOW, timeZone });
    expect(at("2026-12-18T19:42:07Z", "en-US")).toBe("Dec 18, 2:42 PM");
    expect(at("2026-12-18T19:42:07Z", "fr-FR")).toBe("18 déc., 14:42");
    expect(at("2026-12-18T19:42:07Z", "de-DE")).toBe("18. Dez., 14:42");
    // the year follows when it is not the current one
    expect(at("2025-01-05T10:00:00Z", "en-US", PARIS)).toBe("Jan 5, 2025, 11:00 AM");
    expect(at("2025-01-05T10:00:00Z", "fr-FR", PARIS)).toBe("5 janv. 2025, 11:00");
    expect(at("2025-01-05T10:00:00Z", "de-DE", PARIS)).toBe("5. Jan. 2025, 11:00");
    // a date alone has no time
    expect(at("2026-12-18", "en-US")).toBe("Dec 18");
    expect(at("2026-12-18", "fr-FR")).toBe("18 déc.");
    expect(at("2026-12-18", "de-DE")).toBe("18. Dez.");
    expect(formatStoredDate("2025-01-05", { locale: "en-US", now: NOW })).toBe("Jan 5, 2025");
  });

  it("system: converts a value with a Z or an offset to the zone asked, a zone-less value stays", () => {
    const fmt = (value: string, timeZone?: string) =>
      formatStoredDate(value, { locale: "en-US", now: NOW, timeZone });
    expect(fmt("2026-12-18T19:42:07Z", NY)).toBe("Dec 18, 2:42 PM");
    expect(fmt("2026-07-01T10:00:00Z", PARIS)).toBe("Jul 1, 12:00 PM");
    expect(fmt("2026-01-15T10:00:00Z", PARIS)).toBe("Jan 15, 11:00 AM");
    expect(fmt("2026-12-18T14:42:07-05:00", PARIS)).toBe("Dec 18, 8:42 PM");
    expect(fmt("2026-12-18T04:42:07+09:00", NY)).toBe("Dec 17, 2:42 PM");
    expect(fmt("2026-12-18T19:42:07.250Z", NY)).toBe("Dec 18, 2:42 PM");
    // a zone-less value and a date are already local
    expect(fmt("2026-11-20T14:30", NY)).toBe("Nov 20, 2:30 PM");
    expect(fmt("2026-11-20 14:30:05", PARIS)).toBe("Nov 20, 2:30 PM");
    expect(fmt("2026-11-20", NY)).toBe("Nov 20");
  });

  it("iso: YYYY-MM-DD HH:mm with leading zeros and 24 h, no year in the current year", () => {
    const iso = (value: string, timeZone?: string) =>
      formatStoredDate(value, { dateFormat: "iso", now: NOW, timeZone });
    expect(iso("2026-12-18T19:42:07Z", NY)).toBe("12-18 14:42");
    expect(iso("2026-12-18T19:42:07Z", PARIS)).toBe("12-18 20:42");
    expect(iso("2025-01-05T10:00:00Z", PARIS)).toBe("2025-01-05 11:00");
    expect(iso("2026-03-05T08:05", NY)).toBe("03-05 08:05");
    expect(iso("2026-12-18", NY)).toBe("12-18");
    expect(iso("2025-01-05", NY)).toBe("2025-01-05");
  });

  it("custom: every vector shared with Rust's bases::datetime::format_date", () => {
    type Vector = { input: string; format: string; output: string; zone?: string };
    const vectors = dateFormatVectors.vectors as Vector[];
    expect(vectors.length).toBeGreaterThan(20);
    for (const v of vectors) {
      const options = {
        dateFormat: "custom",
        pattern: v.format,
        timeZone: v.zone ?? "UTC",
      };
      expect(formatStoredDate(v.input, options), `${v.input} ${v.format}`).toBe(v.output);
      expect(formatWallDate(v.input, options), `${v.input} ${v.format} (wall)`).toBe(v.output);
    }
  });

  it("custom: renders the setting's pattern and says for itself whether the year shows", () => {
    const custom = (pattern: string, value = "2026-12-18T19:42:07Z") =>
      formatStoredDate(value, { dateFormat: "custom", pattern, now: NOW, timeZone: NY });
    expect(custom("DD/MM/YYYY HH:mm")).toBe("18/12/2026 14:42");
    expect(custom("YYYY-MM-DD HH:mm", "2025-01-05T10:00:00Z")).toBe("2025-01-05 05:00");
    expect(custom("DD/MM HH:mm", "2025-01-05T10:00:00Z")).toBe("05/01 05:00");
    // the default pattern from the schema
    expect(
      formatStoredDate("2026-12-18T19:42:07Z", { dateFormat: "custom", now: NOW, timeZone: NY }),
    ).toBe("2026-12-18 14:42");
  });

  it("falls back to the default pattern for an empty or invalid custom pattern", () => {
    const fallback = (pattern: unknown) =>
      formatStoredDate("2026-12-18T19:42:07Z", {
        dateFormat: "custom",
        pattern: pattern as string,
        now: NOW,
        timeZone: NY,
      });
    for (const pattern of ["", "   ", undefined, null, 42])
      expect(fallback(pattern), String(pattern)).toBe("2026-12-18 14:42");
  });

  it("custom offset and epoch tokens: a written offset is kept, gap and overlap match Rust", () => {
    const custom = (pattern: string, value: string, timeZone: string) =>
      formatWallDate(value, { dateFormat: "custom", pattern, now: NOW, timeZone });
    const pattern = "HH:mm Z ZZ X x";
    // Paris 2026-10-25 02:30 happens twice: each written offset names its own instant
    expect(custom(pattern, "2026-10-25T02:30:00+02:00", PARIS)).toBe(
      "02:30 +02:00 +0200 1792888200 1792888200000",
    );
    expect(custom(pattern, "2026-10-25T02:30:00+01:00", PARIS)).toBe(
      "02:30 +01:00 +0100 1792891800 1792891800000",
    );
    // New York 2026-03-08 02:30 is a spring gap: the offset before the change (-05:00), as Rust's
    // local_time::Zone::resolve_local_ms reads it; an overlap takes the earlier instant (larger offset)
    expect(custom(pattern, "2026-03-08T02:30:00", NY)).toBe(
      "02:30 -05:00 -0500 1772955000 1772955000000",
    );
    expect(custom(pattern, "2026-11-01T01:30:00", NY)).toBe(
      "01:30 -04:00 -0400 1793511000 1793511000000",
    );
    // a literal or escaped token never asks for an offset; an ordinary date never resolves one
    expect(
      formatWallDate("2026-12-18T14:42:07-05:00", {
        dateFormat: "custom",
        pattern: "[Z] \\X YYYY-MM-DD",
        now: NOW,
      }),
    ).toBe("Z X 2026-12-18");
  });

  it("falls back to system for an unknown setting value", () => {
    for (const dateFormat of ["bogus", "", undefined]) {
      expect(
        formatStoredDate("2026-12-18T19:42:07Z", {
          dateFormat,
          locale: "en-US",
          now: NOW,
          timeZone: NY,
        }),
        String(dateFormat),
      ).toBe("Dec 18, 2:42 PM");
    }
  });

  it("returns anything that is not a date as written", () => {
    for (const v of ["", "yesterday", "2026-13-01", "14:30"]) {
      expect(formatStoredDate(v, { now: NOW })).toBe(v);
      expect(formatStoredDate(v, { dateFormat: "iso", now: NOW })).toBe(v);
      expect(formatStoredDate(v, { dateFormat: "custom", pattern: "YYYY", now: NOW })).toBe(v);
    }
  });

  it("never leaves the offset or the Z in what it shows", () => {
    for (const v of ["2026-12-18T19:42:07Z", "2026-12-18T14:42:07-05:00", "2026-12-18T14:42:07"]) {
      expect(formatStoredDate(v, { locale: "en-US", now: NOW, timeZone: NY })).not.toMatch(
        /[Z+]|:07|-05/,
      );
    }
  });
});

describe("formatStoredDate: a date alone has no time part", () => {
  const custom = (value: string, pattern: string) =>
    formatStoredDate(value, { dateFormat: "custom", pattern, now: NOW, timeZone: NY });
  it("drops the time tokens and their separator at the end of a pattern", () => {
    expect(custom("2020-09-15", "DD/MM/YYYY HH:mm")).toBe("15/09/2020");
    expect(custom("2020-09-15", "YYYY-MM-DD[T]HH:mm:ss.SSS")).toBe("2020-09-15");
    expect(custom("2020-09-15", "dddd, MMMM Do YYYY [at] h:mm A")).toBe(
      "Tuesday, September 15th 2020",
    );
  });
  it("drops them at the start, and keeps one separator in the middle", () => {
    expect(custom("2020-09-15", "HH:mm - DD/MM")).toBe("15/09");
    expect(custom("2020-09-15", "DD HH:mm YYYY")).toBe("15 2020");
    expect(custom("2020-09-15", "YYYY [|] hh:mm a [|] MM")).toBe("2020 | 09");
  });
  it("counts the zone and the epoch as the time of a clock", () => {
    expect(custom("2020-09-15", "DD/MM/YYYY Z")).toBe("15/09/2020");
    expect(custom("2020-09-15", "YYYY-MM-DD x")).toBe("2020-09-15");
  });
  it("leaves bracketed and escaped letters alone, and a pattern with no time", () => {
    expect(custom("2020-09-15", "DD [HH] MM")).toBe("15 HH 09");
    expect(custom("2020-09-15", "\\H DD")).toBe("H 15");
    expect(custom("2020-09-15", "[on] YYYY")).toBe("on 2020");
  });
  it("survives a very long pattern", () => {
    expect(custom("2020-09-15", `YYYY${".".repeat(200_000)}`)).toBe(`2020${".".repeat(200_000)}`);
    expect(custom("2020-09-15", `YYYY${".".repeat(200_000)} HH`)).toBe("2020");
  });
  it("shows the date as written when no date token is left", () => {
    expect(custom("2020-09-15", "HH:mm")).toBe("2020-09-15");
    expect(custom("2020-09-15", "[time]")).toBe("2020-09-15");
  });
  it("keeps the whole pattern for a value that has a time, converted as before", () => {
    expect(custom("2020-09-15T19:42:07Z", "DD/MM/YYYY HH:mm")).toBe("15/09/2020 15:42");
    expect(custom("2020-09-15T19:42:07Z", "HH:mm - DD/MM Z")).toBe("15:42 - 15/09 -04:00");
  });
});

describe("formatStoredDateFull: the long form for a tooltip", () => {
  const full = (value: string, o: object = {}) =>
    formatStoredDateFull(value, { locale: "en-US", timeZone: NY, ...o });
  it("system: the locale's long date with the year and the seconds, in the zone", () => {
    expect(full("2026-12-18T19:42:07Z")).toBe("December 18, 2026 at 2:42:07 PM");
    expect(full("2026-12-18T19:42:07Z", { locale: "fr-FR" })).toBe("18 décembre 2026 à 14:42:07");
    expect(full("2026-12-18T19:42:07Z", { locale: "de-DE" })).toBe("18. Dezember 2026 um 14:42:07");
    // the same instant in another zone is another wall clock
    expect(full("2026-12-18T19:42:07Z", { timeZone: PARIS })).toBe(
      "December 18, 2026 at 8:42:07 PM",
    );
    // the year is shown even in the current one, and a date alone has no time
    expect(full("2026-12-18")).toBe("December 18, 2026");
  });
  it("iso and custom: iso is YYYY-MM-DD HH:mm:ss, custom reads as the system locale", () => {
    expect(full("2026-12-18T19:42:07Z", { dateFormat: "iso" })).toBe("2026-12-18 14:42:07");
    expect(full("2026-12-18", { dateFormat: "iso" })).toBe("2026-12-18");
    expect(full("2026-12-18T19:42:07Z", { dateFormat: "custom", pattern: "DD/MM" })).toBe(
      "December 18, 2026 at 2:42:07 PM",
    );
  });
  it("returns what is not a date as written", () => {
    expect(full("yesterday")).toBe("yesterday");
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

  it("adds the seconds when asked, for the two callers of the one helper", () => {
    // the Bases cell editor asks for none, the panel's date editor keeps the seconds a value has
    const cases: [string, "date" | "datetime", string | undefined, string, string][] = [
      ["2026-12-18T09:30:15", "datetime", undefined, "2026-12-18T09:30", "2026-12-18T09:30:15"],
      ["2026-12-18 09:30:07", "datetime", undefined, "2026-12-18T09:30", "2026-12-18T09:30:07"],
      ["2026-12-18T09:30", "datetime", undefined, "2026-12-18T09:30", "2026-12-18T09:30:00"],
      ["2026-12-18T19:42:07Z", "datetime", NY, "2026-12-18T14:42", "2026-12-18T14:42:07"],
      ["2026-12-18", "date", undefined, "2026-12-18", "2026-12-18"],
    ];
    for (const [value, kind, zone, plain, withSeconds] of cases) {
      expect(storedToInputValue(value, kind, zone), value).toBe(plain);
      expect(storedToInputValue(value, kind, zone, { seconds: true }), value).toBe(withSeconds);
    }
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
