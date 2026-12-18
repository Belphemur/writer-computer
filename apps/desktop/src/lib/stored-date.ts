// One absolute date-time formatter for a stored front matter date (note timestamps ADR
// 2026-12-18): the properties panel and the pinned chips show `created_at` and `updated_at`, and
// any other date, through it. A value with a `Z` or an offset is an exact instant and is shown in
// the device's time zone; a value with no zone, or a date alone, is already local and is shown as
// written. Terse: `Dec 18 14:42`, the year only when it is not the current one.

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

const STORED =
  /^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2})(?:[.,]\d+)?)?\s*(Z|z|[+-]\d{2}(?::?\d{2})?)?)?$/;

/** The offset in minutes east of UTC of a `Z` or `+hh[:mm]` suffix. */
function offsetMinutes(zone: string): number {
  if (zone === "Z" || zone === "z") return 0;
  const digits = zone.slice(1).replace(":", "");
  const minutes = Number(digits.slice(0, 2)) * 60 + Number(digits.slice(2) || "0");
  return zone.startsWith("-") ? -minutes : minutes;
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

/** `2026-11-20` as `Nov 20` (the year follows when it is not `now`'s), `2026-11-20T14:30` as
 *  `Nov 20 14:30`. A value with a `Z` or an offset is converted to the local time of `timeZone`
 *  (the device's when omitted). Anything that is not a date is returned as written. */
export function formatStoredDate(value: string, now: Date = new Date(), timeZone?: string): string {
  const m = STORED.exec(value.trim());
  const month = m ? MONTHS[Number(m[2]) - 1] : undefined;
  if (!m || !month) return value;
  const [, y, , d, hh, mm, ss, zone] = m;
  if (hh === undefined || zone === undefined) {
    // already local: date alone, or a time with no zone, as written
    const year = y === parts(now, timeZone).year ? "" : `, ${y}`;
    return `${month} ${Number(d)}${year}${hh === undefined ? "" : ` ${hh}:${mm}`}`;
  }
  const utc = Date.UTC(
    Number(y),
    Number(m[2]) - 1,
    Number(d),
    Number(hh),
    Number(mm),
    Number(ss ?? 0),
  );
  const at = new Date(utc - offsetMinutes(zone) * 60_000);
  const p = parts(at, timeZone);
  const year = p.year === parts(now, timeZone).year ? "" : `, ${p.year}`;
  return `${MONTHS[Number(p.month) - 1]} ${Number(p.day)}${year} ${p.hour}:${p.minute}`;
}

const pad = (n: number) => String(n).padStart(2, "0");

/** The value of a native `date` / `datetime-local` input for a stored date: `YYYY-MM-DD` or
 *  `YYYY-MM-DDTHH:mm`, in local time (a value with a `Z` or an offset is converted); `null` when it
 *  is not a date. */
export function storedToInputValue(value: string, kind: "date" | "datetime"): string | null {
  const m = STORED.exec(value.trim());
  if (!m || !MONTHS[Number(m[2]) - 1]) return null;
  const [, y, mo, d, hh, mm, ss, zone] = m;
  if (kind === "date") return `${y}-${mo}-${d}`;
  if (hh === undefined) return null;
  if (zone === undefined) return `${y}-${mo}-${d}T${hh}:${mm}`;
  const at = new Date(
    Date.UTC(Number(y), Number(mo) - 1, Number(d), Number(hh), Number(mm), Number(ss ?? 0)) -
      offsetMinutes(zone) * 60_000,
  );
  return `${at.getFullYear()}-${pad(at.getMonth() + 1)}-${pad(at.getDate())}T${pad(at.getHours())}:${pad(at.getMinutes())}`;
}
