// The one TypeScript module for a stored front matter date (note timestamps ADR 2026-12-18): its
// grammar, its short display and its native input value. The grammar is the Rust one
// (`bases::datetime::parse_date_parts`); `shared/date-vectors.json` is read by both test suites.
//
// A value with a `Z` or an offset is an exact instant. The properties panel and the pinned chips
// hold the stored text and show it in the device's time zone (`formatStoredDate`); a Bases cell
// holds a value Rust already printed on the local wall clock, with the offset in force, and shows
// the wall clock as written (`formatWallDate`). A zone-less value or a date alone is local already.
// Terse: `Dec 18 14:42`, the year only when it is not the current one.

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/** The farthest offset a written time may carry, in minutes (`+14:00`). */
const MAX_OFFSET_MINUTES = 14 * 60;

const STORED =
  /^(\d{4})-(\d{2})-(\d{2})(?:[Tt ](\d{2}):(\d{2})(?::(\d{2})(?:[.,](\d+))?)?(?: ?(Z|z|[+-]\d{2}(?::\d{2}|\d{2})?))?)?$/;

/** A stored date taken apart: the wall-clock fields as written, and the offset written with a
 *  time (`Z` is 0), `null` for a zone-less value or a date alone. */
export interface StoredDate {
  year: number;
  month: number;
  day: number;
  hasTime: boolean;
  hour: number;
  minute: number;
  second: number;
  millis: number;
  /** Minutes east of UTC. */
  offsetMinutes: number | null;
}

function validCalendarDate(y: number, m: number, d: number): boolean {
  const leap = (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0;
  const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][m - 1];
  return d >= 1 && d <= days;
}

/** The offset in minutes east of UTC of a `Z` or `+hh[:mm]` suffix; `null` when out of range. */
function offsetMinutes(zone: string): number | null {
  if (zone === "Z" || zone === "z") return 0;
  const digits = zone.slice(1).replace(":", "");
  const hours = Number(digits.slice(0, 2));
  const minutes = Number(digits.slice(2) || "0");
  const total = hours * 60 + minutes;
  if (minutes > 59 || total > MAX_OFFSET_MINUTES) return null;
  return zone.startsWith("-") ? -total : total;
}

/** A stored date's fields, or `null` when the text is not a date: the one grammar of
 *  `shared/date-vectors.json`. */
export function parseStoredDate(value: string): StoredDate | null {
  const m = STORED.exec(value.trim());
  if (!m) return null;
  const [year, month, day] = [Number(m[1]), Number(m[2]), Number(m[3])];
  if (month < 1 || month > 12 || !validCalendarDate(year, month, day)) return null;
  if (m[4] === undefined) {
    return {
      year,
      month,
      day,
      hasTime: false,
      hour: 0,
      minute: 0,
      second: 0,
      millis: 0,
      offsetMinutes: null,
    };
  }
  const [hour, minute, second] = [Number(m[4]), Number(m[5]), Number(m[6] ?? 0)];
  if (hour > 23 || minute > 59 || second > 59) return null;
  const offset = m[8] === undefined ? null : offsetMinutes(m[8]);
  if (m[8] !== undefined && offset === null) return null;
  return {
    year,
    month,
    day,
    hasTime: true,
    hour,
    minute,
    second,
    millis: m[7] === undefined ? 0 : Number(m[7].padEnd(3, "0").slice(0, 3)),
    offsetMinutes: offset,
  };
}

/** The UTC instant of a value written with an offset. */
function instantOf(d: StoredDate): Date {
  const at = new Date(0);
  // setUTCFullYear: `Date.UTC` reads the years 0 to 99 as 1900 to 1999
  at.setUTCFullYear(d.year, d.month - 1, d.day);
  at.setUTCHours(d.hour, d.minute, d.second, d.millis);
  return new Date(at.getTime() - (d.offsetMinutes ?? 0) * 60_000);
}

function parts(at: Date, timeZone: string | undefined) {
  const out: Record<string, string> = {};
  for (const p of new Intl.DateTimeFormat("en-US", {
    timeZone,
    hourCycle: "h23",
    year: "numeric",
    month: "numeric",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  }).formatToParts(at)) {
    out[p.type] = p.value;
  }
  return out;
}

const pad = (n: number) => String(n).padStart(2, "0");

/** The wall-clock fields of `d` in the local time of `timeZone` (the device's when omitted):
 *  converted when the value was written with an offset, as written otherwise. */
function localFields(d: StoredDate, timeZone?: string) {
  if (!d.hasTime || d.offsetMinutes === null) return d;
  const p = parts(instantOf(d), timeZone);
  return {
    year: Number(p.year),
    month: Number(p.month),
    day: Number(p.day),
    hour: Number(p.hour),
    minute: Number(p.minute),
  };
}

function short(
  f: { year: number; month: number; day: number; hour: number; minute: number },
  hasTime: boolean,
  now: Date,
  timeZone: string | undefined,
): string {
  const year = f.year === Number(parts(now, timeZone).year) ? "" : `, ${f.year}`;
  return `${MONTHS[f.month - 1]} ${f.day}${year}${hasTime ? ` ${pad(f.hour)}:${pad(f.minute)}` : ""}`;
}

/** `2026-11-20` as `Nov 20` (the year follows when it is not `now`'s), `2026-11-20T14:30` as
 *  `Nov 20 14:30`. A value with a `Z` or an offset is converted to the local time of `timeZone`
 *  (the device's when omitted). Anything that is not a date is returned as written. */
export function formatStoredDate(value: string, now: Date = new Date(), timeZone?: string): string {
  const d = parseStoredDate(value);
  if (!d) return value;
  return short(localFields(d, timeZone), d.hasTime, now, timeZone);
}

/** [`formatStoredDate`] of a value Rust already printed on the local wall clock (a Bases cell: the
 *  offset is the one in force then): the wall clock as written, the suffix ignored, never
 *  converted again. */
export function formatWallDate(value: string, now: Date = new Date(), timeZone?: string): string {
  const d = parseStoredDate(value);
  return d ? short(d, d.hasTime, now, timeZone) : value;
}

/** The value of a native `date` / `datetime-local` input for a stored date: `YYYY-MM-DD` or
 *  `YYYY-MM-DDTHH:mm`, in local time (a value with a `Z` or an offset is converted first, so the
 *  date is the local one); `null` when it is not a date. */
export function storedToInputValue(
  value: string,
  kind: "date" | "datetime",
  timeZone?: string,
): string | null {
  const d = parseStoredDate(value);
  if (!d) return null;
  if (kind === "datetime" && !d.hasTime) return null;
  const f = localFields(d, timeZone);
  const day = `${String(f.year).padStart(4, "0")}-${pad(f.month)}-${pad(f.day)}`;
  return kind === "date" ? day : `${day}T${pad(f.hour)}:${pad(f.minute)}`;
}
