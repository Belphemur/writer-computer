import { afterEach, beforeEach, describe, expect, test, vi } from "vite-plus/test";
import { debounce } from "../src/lib/debounce";

describe("debounce", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  test("runs once after the last call, with the last arguments", () => {
    const fn = vi.fn();
    const d = debounce(fn, 100);
    d(1);
    vi.advanceTimersByTime(60);
    d(2);
    vi.advanceTimersByTime(60);
    expect(fn).not.toHaveBeenCalled();
    vi.advanceTimersByTime(40);
    expect(fn).toHaveBeenCalledTimes(1);
    expect(fn).toHaveBeenCalledWith(2);
    vi.advanceTimersByTime(1000);
    expect(fn).toHaveBeenCalledTimes(1);
  });

  test("cancel drops a pending run", () => {
    const fn = vi.fn();
    const d = debounce(fn, 100);
    d();
    d.cancel();
    vi.advanceTimersByTime(500);
    expect(fn).not.toHaveBeenCalled();
  });

  test("flush runs a pending call now, once, and does nothing when idle", () => {
    const fn = vi.fn();
    const d = debounce(fn, 100);
    d.flush();
    expect(fn).not.toHaveBeenCalled();
    d("x");
    expect(d.flush()).toBeUndefined();
    expect(fn).toHaveBeenCalledWith("x");
    vi.advanceTimersByTime(500);
    expect(fn).toHaveBeenCalledTimes(1);
  });

  test("flush returns what the callback returned", () => {
    const d = debounce((n: number) => n * 2, 100);
    d(4);
    expect(d.flush()).toBe(8);
  });

  test("without reset the timer of the first call stands, with the last arguments", () => {
    const fn = vi.fn();
    const d = debounce(fn, 100, { reset: false });
    d(1);
    vi.advanceTimersByTime(60);
    d(2);
    vi.advanceTimersByTime(40);
    expect(fn).toHaveBeenCalledTimes(1);
    expect(fn).toHaveBeenCalledWith(2);
  });
});
