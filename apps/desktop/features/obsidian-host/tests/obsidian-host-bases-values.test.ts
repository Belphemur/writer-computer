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
  it.each(vectors.vectors)("$a equals $b: $equal", ({ a, b, equal }) => {
    expect(date(a).equals(date(b))).toBe(equal);
    expect(date(b).equals(date(a))).toBe(equal);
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

  it("a date a plugin builds itself compares by its wall clock", () => {
    const own = new DateValue(new Date(2026, 9, 25, 2, 30), true);
    expect(own.equals(date(late))).toBe(true);
  });
});
