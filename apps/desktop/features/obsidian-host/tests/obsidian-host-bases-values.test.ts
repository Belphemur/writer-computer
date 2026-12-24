import { describe, expect, it } from "vite-plus/test";
import vectors from "@shared/date-equality-vectors.json";
import { DateValue, ListValue, ObjectValue, toValue } from "../web/host/api/bases-values";

const date = (value: string) =>
  toValue({ type: "date", value, hasTime: value.includes("T") }) as DateValue;

const fields = (v: DateValue) => [
  v.date.getFullYear(),
  v.date.getMonth() + 1,
  v.date.getDate(),
  v.date.getHours(),
  v.date.getMinutes(),
];

describe("plugin DateValue", () => {
  /** A stored date as a query sends it (the Rust side asserts the form). */
  const sent = (stored: string) =>
    toValue({ type: "date", ...vectors.wire[stored as keyof typeof vectors.wire] }) as DateValue;

  it.each(vectors.vectors)("$a equals $b: $equal", ({ a, b, equal }) => {
    expect(sent(a).equals(sent(b))).toBe(equal);
    expect(sent(b).equals(sent(a))).toBe(equal);
  });

  // a repeated hour: one wall clock, two instants
  const early = "2026-10-25T02:30:00+02:00";
  const late = "2026-10-25T02:30:00+01:00";

  it("keeps the wall clock and the text a plugin sees", () => {
    expect(fields(date(early))).toEqual([2026, 10, 25, 2, 30]);
    expect(fields(date(late))).toEqual([2026, 10, 25, 2, 30]);
    expect(date(early).date.getTime()).toBe(date(late).date.getTime());
    expect(String(date(late))).toBe(String(date(early)));
  });

  it("compares dates inside lists and objects the same way", () => {
    const list = (value: string) =>
      toValue({ type: "list", value: [{ type: "date", value, hasTime: true }] }) as ListValue;
    const object = (value: string) =>
      toValue({ type: "object", value: { at: { type: "date", value, hasTime: true } } });
    expect(list(early).equals(list(late))).toBe(false);
    expect(list(early).equals(list(early))).toBe(true);
    expect(object(early).equals(object(late))).toBe(false);
    expect(object(early).equals(object(early))).toBe(true);
    expect(object(early).equals(new ObjectValue({}))).toBe(false);
  });

  it("follows a date a plugin mutates", () => {
    // far from any clock change, in the runner's zone too
    const value = date("2026-01-15T10:30:00+01:00");
    value.date.setHours(0, 0, 0, 0);
    expect(value.equals(date("2026-01-15T00:00:00+01:00"))).toBe(true);
    expect(value.equals(date("2026-01-15T10:30:00+01:00"))).toBe(false);
  });

  it("drops the written instant once a plugin changes a date of a repeated hour", () => {
    const value = date(late);
    value.date.setHours(0, 0, 0, 0);
    expect(value.equals(date("2026-10-25T00:00:00+02:00"))).toBe(true);
  });

  it("a date a plugin builds itself compares by its wall clock", () => {
    const own = new DateValue(new Date(2026, 9, 25, 2, 30), true);
    expect(own.equals(date(late))).toBe(true);
  });
});

describe("plugin lists and objects built from raw values", () => {
  const raw = () => ({ a: "x", n: 1, b: true, none: null, list: ["y", { c: "z" }] });
  const engine = toValue({
    type: "object",
    value: {
      a: { type: "string", value: "x" },
      n: { type: "number", value: 1 },
      b: { type: "boolean", value: true },
      none: { type: "null" },
      list: {
        type: "list",
        value: [
          { type: "string", value: "y" },
          { type: "object", value: { c: { type: "string", value: "z" } } },
        ],
      },
    },
  });

  it("compares them as values", () => {
    const object = new ObjectValue(raw());
    expect(object.equals(new ObjectValue(raw()))).toBe(true);
    expect(object.equals(engine)).toBe(true);
    expect(engine.equals(object)).toBe(true);
    expect(object.equals(new ObjectValue({ ...raw(), a: "other" }))).toBe(false);
    const list = new ListValue(["x", 1]);
    expect(list.equals(new ListValue(["x", 1]))).toBe(true);
    expect(list.equals(new ListValue(["x", "1"]))).toBe(false);
    expect(String(list)).toBe("x, 1");
  });
});
