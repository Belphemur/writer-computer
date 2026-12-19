// The one TypeScript module for a stored front matter date (note timestamps ADR 2026-12-18): its
// grammar, its display format and its native input value. The grammar is the Rust one
// (`bases::datetime::parse_date_parts`); `shared/date-vectors.json` is read by both test suites.
// The display format is selected by `appearance.date-format` (ADR 2026-12-19): `system` (the
// webview locale), `iso`, or a `custom` Moment pattern sharing its token table and
// `shared/date-format-vectors.json` with Rust's `bases::datetime::format_date`.
//
// A value with a `Z` or an offset is an exact instant. The properties panel and the pinned chips
// hold the stored text and show it in the device's time zone (`formatStoredDate`); a Bases cell
// holds a value Rust already printed on the local wall clock, with the offset in force, and shows
// the wall clock as written (`formatWallDate`). A zone-less value or a date alone is local already.

import { SETTINGS_SCHEMA } from "@/lib/settings-schema";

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

/** The display format setting's values (`appearance.date-format`). */
export type DateFormat = "system" | "iso" | "custom";

/** The options of the one display formatter: the format setting and its pattern, plus the clock
 *  and time zone (`now` and `timeZone` default to the device's; `locale` is a test seam for the
 *  webview's locale). */
export interface DateFormatOptions {
  dateFormat?: string;
  pattern?: string;
  now?: Date;
  timeZone?: string;
  locale?: string;
}

const formatDef = SETTINGS_SCHEMA.find((def) => def.key === "appearance.date-format");
const patternDef = SETTINGS_SCHEMA.find((def) => def.key === "appearance.date-format-custom");
if (typeof formatDef?.default !== "string" || typeof patternDef?.default !== "string") {
  throw new Error("settings schema is missing the date format defaults");
}
const DEFAULT_DATE_FORMAT: DateFormat =
  formatDef.default === "iso" || formatDef.default === "custom" ? formatDef.default : "system";
const DEFAULT_PATTERN: string = patternDef.default;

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

/** Wall-clock fields (no zone). */
interface WallFields {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  second: number;
  millis: number;
}

/** A wall clock shown by the formatter: its locale time-zone and the offset feeding the custom
 *  `Z`, `ZZ`, `X` and `x` tokens. */
interface DisplayFields extends WallFields {
  hasTime: boolean;
  /** Minutes east of UTC. */
  offsetMinutes: number;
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
    second: "2-digit",
  }).formatToParts(at)) {
    out[p.type] = p.value;
  }
  return out;
}

const pad = (n: number, width = 2) => String(n).padStart(width, "0");

function padSigned(n: number, width: number): string {
  const sign = n < 0 ? "-" : "";
  return sign + String(Math.abs(n)).padStart(width - sign.length, "0");
}

function wallDate(f: WallFields): Date {
  const at = new Date(0);
  at.setUTCFullYear(f.year, f.month - 1, f.day);
  at.setUTCHours(f.hour, f.minute, f.second, f.millis);
  return at;
}

/** The offset in minutes east of UTC of `timeZone` (the device's when omitted) at `at`. */
function zoneOffsetAt(at: Date, timeZone: string | undefined): number {
  const p = parts(at, timeZone);
  const asUtc = wallDate({
    year: Number(p.year),
    month: Number(p.month),
    day: Number(p.day),
    hour: Number(p.hour),
    minute: Number(p.minute),
    second: Number(p.second),
    millis: 0,
  }).getTime();
  const instantSec = Math.floor(at.getTime() / 1000) * 1000;
  return Math.round((asUtc - instantSec) / 60_000);
}

/** The offset in force for a local wall clock in `timeZone` (the device's when omitted). */
function zoneOffsetForWall(f: WallFields, timeZone: string | undefined): number {
  const naive = wallDate(f).getTime();
  let offset = zoneOffsetAt(new Date(naive), timeZone);
  // Recheck at the instant the wall time names.
  offset = zoneOffsetAt(new Date(naive - offset * 60_000), timeZone);
  return offset;
}

/** The wall-clock fields of `d` in the local time of `timeZone` (the device's when omitted):
 *  converted when `convert` is set and the value was written with an offset, as written otherwise. */
function displayFields(
  d: StoredDate,
  timeZone: string | undefined,
  convert: boolean,
): DisplayFields {
  if (!convert || !d.hasTime || d.offsetMinutes === null) {
    const f: WallFields = {
      year: d.year,
      month: d.month,
      day: d.day,
      hour: d.hour,
      minute: d.minute,
      second: d.second,
      millis: d.millis,
    };
    return { ...f, hasTime: d.hasTime, offsetMinutes: zoneOffsetForWall(f, timeZone) };
  }
  const at = instantOf(d);
  const p = parts(at, timeZone);
  return {
    year: Number(p.year),
    month: Number(p.month),
    day: Number(p.day),
    hour: Number(p.hour),
    minute: Number(p.minute),
    second: Number(p.second),
    millis: at.getUTCMilliseconds(),
    hasTime: d.hasTime,
    offsetMinutes: zoneOffsetAt(at, timeZone),
  };
}

// ---------------------------------------------------------------------------
// The Moment token subset (same table as bases::datetime::format_date)
// ---------------------------------------------------------------------------

const MONTH_NAMES = [
  "January",
  "February",
  "March",
  "April",
  "May",
  "June",
  "July",
  "August",
  "September",
  "October",
  "November",
  "December",
];

const WEEKDAY_NAMES = [
  "Sunday",
  "Monday",
  "Tuesday",
  "Wednesday",
  "Thursday",
  "Friday",
  "Saturday",
];

/** Tokens in match-priority order (longest first within a family). */
const TOKENS = [
  "YYYY",
  "YY",
  "MMMM",
  "MMM",
  "MM",
  "Mo",
  "M",
  "DDDD",
  "DDD",
  "Do",
  "DD",
  "D",
  "dddd",
  "ddd",
  "dd",
  "d",
  "E",
  "Qo",
  "Q",
  "WW",
  "Wo",
  "W",
  "GGGG",
  "HH",
  "H",
  "hh",
  "h",
  "kk",
  "k",
  "mm",
  "m",
  "ss",
  "s",
  "SSS",
  "SS",
  "S",
  "A",
  "a",
  "ZZ",
  "Z",
  "X",
  "x",
];

function ordinal(n: number): string {
  const pair = n % 100;
  const last = n % 10;
  const suffix =
    pair >= 11 && pair <= 13
      ? "th"
      : last === 1
        ? "st"
        : last === 2
          ? "nd"
          : last === 3
            ? "rd"
            : "th";
  return `${n}${suffix}`;
}

function mod(a: number, b: number): number {
  return ((a % b) + b) % b;
}

/** Days since 1970-01-01 for a proleptic Gregorian date (Rust's `days_from_civil`). */
function daysFromCivil(y: number, m: number, d: number): number {
  const yy = m <= 2 ? y - 1 : y;
  const era = Math.floor(yy / 400);
  const yoe = yy - era * 400;
  const mp = (m + 9) % 12;
  const doy = Math.floor((153 * mp + 2) / 5) + d - 1;
  const doe = yoe * 365 + Math.floor(yoe / 4) - Math.floor(yoe / 100) + doy;
  return era * 146_097 + doe - 719_468;
}

function weekdayOfDate(y: number, m: number, d: number): number {
  // 1970-01-01 was a Thursday (4).
  return mod(daysFromCivil(y, m, d) + 4, 7);
}

function dayOfYear(y: number, m: number, d: number): number {
  return daysFromCivil(y, m, d) - daysFromCivil(y, 1, 1) + 1;
}

function isLeap(y: number): boolean {
  return (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0;
}

/** ISO-8601 week number and week-year (Rust's `iso_week`). */
function isoWeek(y: number, m: number, d: number): { year: number; week: number } {
  const wd = (weekdayOfDate(y, m, d) + 6) % 7; // Monday = 0
  const doy = dayOfYear(y, m, d);
  let week = Math.floor((doy - 1 - wd + 10) / 7);
  let year = y;
  if (week < 1) {
    year -= 1;
    return { year, week: isoWeek(year, 12, 31).week };
  }
  if (week === 53) {
    const jan1Wd = (weekdayOfDate(y, 1, 1) + 6) % 7;
    const has53 = jan1Wd === 3 || (isLeap(y) && jan1Wd === 2);
    if (!has53) {
      week = 1;
      year += 1;
    }
  }
  return { year, week };
}

function renderToken(f: DisplayFields, token: string): string {
  const { year, month, day, hour, minute, second, millis, offsetMinutes } = f;
  const wd = weekdayOfDate(year, month, day);
  const h12 = hour % 12 === 0 ? 12 : hour % 12;
  const iso = isoWeek(year, month, day);
  const wallMs = wallDate(f).getTime();
  switch (token) {
    case "YYYY":
      return padSigned(year, 4);
    case "YY":
      return pad(mod(year, 100));
    case "MMMM":
      return MONTH_NAMES[month - 1]!;
    case "MMM":
      return MONTH_NAMES[month - 1]!.slice(0, 3);
    case "MM":
      return pad(month);
    case "Mo":
      return ordinal(month);
    case "M":
      return String(month);
    case "DDDD":
      return pad(dayOfYear(year, month, day), 3);
    case "DDD":
      return String(dayOfYear(year, month, day));
    case "Do":
      return ordinal(day);
    case "DD":
      return pad(day);
    case "D":
      return String(day);
    case "dddd":
      return WEEKDAY_NAMES[wd]!;
    case "ddd":
      return WEEKDAY_NAMES[wd]!.slice(0, 3);
    case "dd":
      return WEEKDAY_NAMES[wd]!.slice(0, 2);
    case "d":
      return String(wd);
    case "E":
      return String(wd === 0 ? 7 : wd);
    case "Qo":
      return ordinal(Math.floor((month - 1) / 3) + 1);
    case "Q":
      return String(Math.floor((month - 1) / 3) + 1);
    case "WW":
      return pad(iso.week);
    case "Wo":
      return ordinal(iso.week);
    case "W":
      return String(iso.week);
    case "GGGG":
      return padSigned(iso.year, 4);
    case "HH":
      return pad(hour);
    case "H":
      return String(hour);
    case "hh":
      return pad(h12);
    case "h":
      return String(h12);
    case "kk":
      return pad(hour === 0 ? 24 : hour);
    case "k":
      return String(hour === 0 ? 24 : hour);
    case "mm":
      return pad(minute);
    case "m":
      return String(minute);
    case "ss":
      return pad(second);
    case "s":
      return String(second);
    case "SSS":
      return pad(millis, 3);
    case "SS":
      return pad(Math.floor(millis / 10));
    case "S":
      return String(Math.floor(millis / 100));
    case "A":
      return hour < 12 ? "AM" : "PM";
    case "a":
      return hour < 12 ? "am" : "pm";
    case "Z":
    case "ZZ": {
      const sign = offsetMinutes < 0 ? "-" : "+";
      const a = Math.abs(offsetMinutes);
      return token === "Z"
        ? `${sign}${pad(Math.floor(a / 60))}:${pad(a % 60)}`
        : `${sign}${pad(Math.floor(a / 60))}${pad(a % 60)}`;
    }
    case "X":
      return String(Math.floor(wallMs / 1000) - offsetMinutes * 60);
    case "x":
      return String(wallMs - offsetMinutes * 60_000);
    default:
      return token;
  }
}

/** Moment-style pattern over the token table shared with Rust (`format_date`). Text inside
 *  `[...]` is literal, `\` escapes the next character, other characters pass through. */
function renderPattern(f: DisplayFields, pattern: string): string {
  const chars = Array.from(pattern);
  let out = "";
  let i = 0;
  while (i < chars.length) {
    if (chars[i] === "[") {
      const end = chars.slice(i + 1).indexOf("]");
      if (end >= 0) {
        out += chars.slice(i + 1, i + 1 + end).join("");
        i += end + 2;
        continue;
      }
    }
    if (chars[i] === "\\" && i + 1 < chars.length) {
      out += chars[i + 1];
      i += 2;
      continue;
    }
    const rest = chars.slice(i, i + 4).join("");
    const token = TOKENS.find((t) => rest.startsWith(t));
    if (token) {
      out += renderToken(f, token);
      i += Array.from(token).length;
    } else {
      out += chars[i];
      i += 1;
    }
  }
  return out;
}

// ---------------------------------------------------------------------------
// The format setting's three renderers
// ---------------------------------------------------------------------------

function resolveFormat(raw: string | undefined): DateFormat {
  if (raw === undefined) return DEFAULT_DATE_FORMAT;
  return raw === "system" || raw === "iso" || raw === "custom" ? raw : "system";
}

function resolvePattern(raw: unknown): string {
  return typeof raw === "string" && raw.trim() !== "" ? raw : DEFAULT_PATTERN;
}

function systemText(
  f: WallFields,
  hasTime: boolean,
  showYear: boolean,
  locale: string | undefined,
): string {
  const options: Intl.DateTimeFormatOptions = {
    month: "short",
    day: "numeric",
    ...(showYear ? { year: "numeric" } : {}),
    ...(hasTime ? { hour: "numeric", minute: "2-digit" } : {}),
    timeZone: "UTC",
  };
  return new Intl.DateTimeFormat(locale, options).format(wallDate(f));
}

function isoText(f: WallFields, hasTime: boolean, showYear: boolean): string {
  const year = showYear ? `${padSigned(f.year, 4)}-` : "";
  const day = `${year}${pad(f.month)}-${pad(f.day)}`;
  return hasTime ? `${day} ${pad(f.hour)}:${pad(f.minute)}` : day;
}

function renderDate(value: string, options: DateFormatOptions, convert: boolean): string {
  const d = parseStoredDate(value);
  if (!d) return value;
  const format = resolveFormat(options.dateFormat);
  const now = options.now ?? new Date();
  const f = displayFields(d, options.timeZone, convert);
  if (format === "custom") return renderPattern(f, resolvePattern(options.pattern));
  const currentYear = Number(parts(now, options.timeZone).year);
  const showYear = f.year !== currentYear;
  if (format === "iso") return isoText(f, d.hasTime, showYear);
  return systemText(f, d.hasTime, showYear, options.locale);
}

/** The display format options read from a settings record (`appearance.date-format` and its
 *  custom pattern), for callers outside React that hold the settings map. */
export function dateFormatOptions(settings: Record<string, unknown>): DateFormatOptions {
  const dateFormat = settings["appearance.date-format"];
  const pattern = settings["appearance.date-format-custom"];
  return {
    ...(typeof dateFormat === "string" ? { dateFormat } : {}),
    ...(typeof pattern === "string" ? { pattern } : {}),
  };
}

/** The display text of a stored date in the chosen format (`appearance.date-format`): `system`
 *  (the locale's short date, with the year only when it is not `now`'s year; a short time when
 *  the value has one), `iso` (`YYYY-MM-DD HH:mm`, or `MM-DD HH:mm` in the current year), or
 *  `custom` (a Moment pattern). A value with a `Z` or an offset is converted to the local time of
 *  `timeZone` (the device's when omitted). Anything that is not a date is returned as written. */
export function formatStoredDate(value: string, options: DateFormatOptions = {}): string {
  return renderDate(value, options, true);
}

/** [`formatStoredDate`] of a value Rust already printed on the local wall clock (a Bases cell: the
 *  offset is the one in force then): the wall clock as written, the suffix ignored, never
 *  converted again. */
export function formatWallDate(value: string, options: DateFormatOptions = {}): string {
  return renderDate(value, options, false);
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
  const f = displayFields(d, timeZone, true);
  const day = `${padSigned(f.year, 4)}-${pad(f.month)}-${pad(f.day)}`;
  return kind === "date" ? day : `${day}T${pad(f.hour)}:${pad(f.minute)}`;
}
