// The `Value` classes of the public Bases plugin API (`obsidian.d.ts`: `Value`, `NullValue`,
// `BooleanValue`, `NumberValue`, `StringValue`, `DateValue`, `ListValue`, `ObjectValue`,
// `LinkValue`, `UrlValue`, `FileValue`, `HTMLValue`, `ImageValue`, `IconValue`, `RegExpValue`,
// `ErrorValue`, ...). Plugins receive instances from `BasesEntry.getValue(id)`; they are built
// here from the engine's tagged values (`CellValue`), so plugin code and the built-in views read
// one model: the display text is the engine's, never recomputed.
import { instantOf, parseStoredDate } from "@/lib/stored-date";
import type { CellValue } from "@features/bases/web/api";

export abstract class Value {
  /** Display text (what a table cell shows). */
  abstract toString(): string;
  isTruthy(): boolean {
    return true;
  }
  /** Same class and same display text. */
  equals(other: Value): boolean {
    return (
      other instanceof Value &&
      other.constructor === this.constructor &&
      other.toString() === this.toString()
    );
  }
  /** Rendered as text only: never as HTML, whatever the value holds. */
  renderTo(el: HTMLElement, _ctx?: unknown): void {
    el.textContent = this.toString();
  }
  static equals(a: Value | null | undefined, b: Value | null | undefined): boolean {
    if (!a || !b) return !a && !b;
    return a.equals(b);
  }
}

export class NullValue extends Value {
  static value: NullValue = new NullValue();
  toString(): string {
    return "";
  }
  isTruthy(): boolean {
    return false;
  }
  equals(other: Value): boolean {
    return other instanceof NullValue;
  }
}

/** A value wrapping one JS primitive in `.value`. */
export class PrimitiveValue<T> extends Value {
  constructor(
    public value: T,
    protected display?: string,
  ) {
    super();
  }
  toString(): string {
    return this.display ?? String(this.value);
  }
  isTruthy(): boolean {
    return Boolean(this.value);
  }
  equals(other: Value): boolean {
    return (
      other instanceof PrimitiveValue &&
      other.constructor === this.constructor &&
      other.value === this.value
    );
  }
}

export class BooleanValue extends PrimitiveValue<boolean> {}
export class NumberValue extends PrimitiveValue<number> {
  isTruthy(): boolean {
    return this.value !== 0 && !Number.isNaN(this.value);
  }
}
export class StringValue extends PrimitiveValue<string> {
  isTruthy(): boolean {
    return this.value !== "";
  }
}
export class UrlValue extends StringValue {}
export class HTMLValue extends StringValue {
  /** Text only: HTML from a note or formula is never injected. */
  renderTo(el: HTMLElement): void {
    el.textContent = this.value;
  }
}
export class ImageValue extends StringValue {}
export class IconValue extends StringValue {}
export class FileValue extends StringValue {}

export class LinkValue extends StringValue {
  constructor(
    /** Link text without brackets, heading or alias. */
    public target: string,
    public displayText: string | null = null,
    /** Vault-relative path the link resolves to, `null` when it does not. */
    public path: string | null = null,
    display?: string,
  ) {
    super(displayText ?? target, display);
  }
}

export class DateValue extends Value {
  /** `date.getTime()` as built: a plugin that mutates `date` leaves the written instant behind. */
  private readonly builtAt: number;

  constructor(
    public date: Date,
    /** The value carries a time of day. */
    public time: boolean,
    private display?: string,
    /** UTC milliseconds of a value the engine wrote with an offset. `date` holds the wall clock
     *  only, which names two instants in the hour a daylight-saving change repeats. */
    private readonly instant: number | null = null,
  ) {
    super();
    this.builtAt = date.getTime();
  }
  toString(): string {
    return (
      this.display ?? (this.time ? this.date.toISOString() : this.date.toISOString().slice(0, 10))
    );
  }
  /** The engine's rule (`DateValue::same_as`): by instant when both are known, else by the wall
   *  clock. */
  equals(other: Value): boolean {
    if (!(other instanceof DateValue)) return false;
    const [a, b] = [this.knownInstant(), other.knownInstant()];
    if (a !== null && b !== null) return a === b;
    return other.date.getTime() === this.date.getTime();
  }
  /** The written instant, while `date` is still the wall clock it was written with. */
  private knownInstant(): number | null {
    return this.date.getTime() === this.builtAt ? this.instant : null;
  }
}

export class DurationValue extends Value {
  constructor(
    public months: number,
    public millis: number,
    private display?: string,
  ) {
    super();
  }
  toString(): string {
    return this.display ?? `${this.months}M ${this.millis}ms`;
  }
}

export class RegExpValue extends Value {
  constructor(
    public source: string,
    public flags: string,
  ) {
    super();
  }
  toString(): string {
    return `/${this.source}/${this.flags}`;
  }
}

/** A `Value` for a raw JS member a plugin put in a list or object; a `Value` is returned as is. */
function asValue(raw: unknown): Value {
  if (raw instanceof Value) return raw;
  if (raw === null || raw === undefined) return NullValue.value;
  if (typeof raw === "boolean") return new BooleanValue(raw);
  if (typeof raw === "number") return new NumberValue(raw);
  if (Array.isArray(raw)) return new ListValue(raw);
  if (typeof raw === "object") {
    const proto: unknown = Object.getPrototypeOf(raw);
    if (proto === Object.prototype || proto === null)
      return new ObjectValue(raw as Record<string, unknown>);
  }
  return new StringValue((raw as { toString(): string }).toString());
}

export class ListValue extends Value {
  value: Value[];

  constructor(
    value: unknown[],
    private display?: string,
  ) {
    super();
    this.value = value.map(asValue);
  }
  length(): number {
    return this.value.length;
  }
  get(index: number): Value {
    return this.value[index] ?? NullValue.value;
  }
  toString(): string {
    return this.display ?? this.value.map((v) => v.toString()).join(", ");
  }
  isTruthy(): boolean {
    return true;
  }
  equals(other: Value): boolean {
    return (
      other instanceof ListValue &&
      other.value.length === this.value.length &&
      this.value.every((v, i) => v.equals(other.value[i]!))
    );
  }
}

export class ObjectValue extends Value {
  value: Record<string, Value>;

  constructor(
    value: Record<string, unknown>,
    private display?: string,
  ) {
    super();
    this.value = Object.fromEntries(Object.entries(value).map(([k, v]) => [k, asValue(v)]));
  }
  get(key: string): Value {
    return this.value[key] ?? NullValue.value;
  }
  keys(): string[] {
    return Object.keys(this.value);
  }
  /** Key by key, as the engine does: the text of two values can match while they differ. */
  equals(other: Value): boolean {
    return (
      other instanceof ObjectValue &&
      other.keys().length === this.keys().length &&
      this.keys().every(
        (k) =>
          Object.prototype.hasOwnProperty.call(other.value, k) && this.get(k).equals(other.get(k)),
      )
    );
  }
  toString(): string {
    return (
      this.display ??
      JSON.stringify(
        Object.fromEntries(Object.entries(this.value).map(([k, v]) => [k, v.toString()])),
      )
    );
  }
}

export class ErrorValue extends Value {
  constructor(
    public message: string,
    public kind = "Error",
  ) {
    super();
  }
  toString(): string {
    return `Error: ${this.message}`;
  }
  isTruthy(): boolean {
    return false;
  }
}

/** The engine's ISO string as a `DateValue`: `date` is the local-naive wall clock as written (Rust
 *  printed the local time already), a written offset is kept as the instant for equality only. */
function toDateValue(
  { value: iso, hasTime, zoneless }: Extract<CellValue, { type: "date" }>,
  display?: string,
): DateValue {
  const d = parseStoredDate(iso);
  if (!d) return new DateValue(new Date(iso), hasTime, display);
  const wall = new Date(d.year, d.month - 1, d.day, d.hour, d.minute, d.second, d.millis);
  const instant = zoneless || d.offsetMinutes === null ? null : instantOf(d).getTime();
  return new DateValue(wall, hasTime, display, instant);
}

/** The plugin-facing `Value` of an engine value; `display` is the engine's display string. */
export function toValue(cell: CellValue & { display?: string }): Value {
  const d = cell.display;
  switch (cell.type) {
    case "null":
      return NullValue.value;
    case "boolean":
      return new BooleanValue(cell.value, d);
    case "number":
      return new NumberValue(cell.value ?? Number.NaN, d);
    case "string":
      return new StringValue(cell.value, d);
    case "html":
      return new HTMLValue(cell.value, d);
    case "image":
      return new ImageValue(cell.value, d);
    case "icon":
      return new IconValue(cell.value, d);
    case "date":
      return toDateValue(cell, d);
    case "duration":
      return new DurationValue(cell.value.months, cell.value.millis, d);
    case "list":
      return new ListValue(
        cell.value.map((c) => toValue(c)),
        d,
      );
    case "object":
      return new ObjectValue(
        Object.fromEntries(Object.entries(cell.value).map(([k, v]) => [k, toValue(v)])),
        d,
      );
    case "link":
      return new LinkValue(cell.value.target, cell.value.display, cell.value.resolved, d);
    case "file":
      return new FileValue(cell.value, d);
    case "regexp":
      return new RegExpValue(cell.value.source, cell.value.flags);
    case "error":
      return new ErrorValue(cell.value.message, cell.value.kind);
  }
}
