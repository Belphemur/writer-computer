// @vitest-environment jsdom
// The theme's variables for a canvas (`lib/canvas-colors.ts`). jsdom has no canvas, so the
// compositing itself is seen only in a browser; what is pinned here is which variables are read,
// the fallbacks and when a theme change is told.
import { afterEach, expect, it, vi } from "vite-plus/test";
import { onThemeChange, readCanvasColors, rgbChannels } from "@/lib/canvas-colors";

const root = document.documentElement;
afterEach(() => root.removeAttribute("style"));

const read = () =>
  readCanvasColors(document.body, {
    vars: { ink: "--text-primary", mark: "--accent" },
    light: { ink: "#111111", mark: "#0000aa" },
    dark: { ink: "#eeeeee", mark: "#aaaaff" },
  });

it("reads a defined variable and falls back for one that is not", () => {
  root.style.setProperty("--text-primary", "rgb(10, 10, 10)");
  document.body.style.color = "rgb(9, 9, 9)"; // what an undefined variable would inherit
  expect(read()).toEqual({ ink: "rgb(10, 10, 10)", mark: "#0000aa" });
  document.body.removeAttribute("style");
});

it("a light text colour means the dark fallbacks", () => {
  root.style.setProperty("--text-primary", "rgb(250, 250, 250)");
  expect(read().mark).toBe("#aaaaff");
});

it("reads the channels of both spellings", () => {
  expect(rgbChannels("#ff6A00")).toEqual([255, 106, 0]);
  expect(rgbChannels("rgb(1, 2, 3)")).toEqual([1, 2, 3]);
  expect(rgbChannels("nope")).toBeNull();
});

it("tells a light/dark switch and an accent change, until stopped", async () => {
  const apply = vi.fn();
  const stop = onThemeChange(apply);
  root.setAttribute("data-theme", "dark");
  await Promise.resolve();
  root.style.setProperty("--accent", "#123456");
  await Promise.resolve();
  expect(apply).toHaveBeenCalledTimes(2);
  stop();
  root.removeAttribute("data-theme");
  await Promise.resolve();
  expect(apply).toHaveBeenCalledTimes(2);
});
