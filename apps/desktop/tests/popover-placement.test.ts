import { describe, expect, it } from "vite-plus/test";
import { computePlacement } from "../src/hooks/use-popover-placement";

const pane = { left: 0, right: 420 };
const anchorAt = (left: number) => ({ left, top: 700, bottom: 730 });

describe("computePlacement", () => {
  it("keeps a popover that fits aligned with its anchor", () => {
    const p = computePlacement(anchorAt(20), pane, 800, { width: 224 });
    expect(p).toMatchObject({ left: 0, width: 224 });
  });

  it("opens at a caret x (relative to the anchor) and still stays inside the pane", () => {
    expect(computePlacement(anchorAt(10), pane, 800, { width: 200, x: 90 }).left).toBe(80);
    const p = computePlacement(anchorAt(10), pane, 800, { width: 200, x: 400 });
    expect(10 + p.left + p.width).toBe(412);
  });

  it("slides left when the popover would cross the pane's right edge", () => {
    // Anchor at x=300, width 320: right edge would be 620 > 412, so it ends at the margin.
    const p = computePlacement(anchorAt(300), pane, 800, { width: 320 });
    expect(300 + p.left + p.width).toBe(412);
    expect(p.width).toBe(320);
  });

  it("shrinks to the pane when it is narrower than the popover", () => {
    const p = computePlacement(anchorAt(10), { left: 0, right: 200 }, 800, { width: 320 });
    expect(p.width).toBe(184);
    expect(10 + p.left).toBe(8);
  });

  it("limits the height to the room above (side top) or below (side bottom)", () => {
    const top = computePlacement({ left: 0, top: 200, bottom: 230 }, pane, 800, {
      width: 200,
      maxHeight: 480,
    });
    expect(top.maxHeight).toBe(184);
    const bottom = computePlacement({ left: 0, top: 10, bottom: 40 }, pane, 300, {
      width: 200,
      side: "bottom",
      maxHeight: 520,
    });
    expect(bottom.maxHeight).toBe(244);
  });

  it("never returns a height below the readable minimum", () => {
    const p = computePlacement({ left: 0, top: 20, bottom: 50 }, pane, 800, { width: 200 });
    expect(p.maxHeight).toBe(120);
  });

  it("an explicit side keeps its geometry: default top, floor 120", () => {
    const p = computePlacement({ left: 0, top: 300, bottom: 330 }, pane, 800, { width: 200 });
    expect(p).toMatchObject({ side: "top", maxHeight: 284 });
    const b = computePlacement({ left: 0, top: 300, bottom: 330 }, pane, 800, {
      width: 200,
      side: "bottom",
    });
    expect(b).toMatchObject({ side: "bottom", maxHeight: 320 });
  });

  describe("side auto", () => {
    const auto = (top: number, below: number, maxHeight = 320) =>
      computePlacement({ left: 0, top, bottom: top + 30 }, pane, top + 30 + below + 16, {
        width: 200,
        side: "auto",
        maxHeight,
      });

    it("opens on top when the room above holds the height", () => {
      expect(auto(400, 100)).toMatchObject({ side: "top", maxHeight: 320 });
    });

    it("opens below when above is short and below has more room", () => {
      expect(auto(170 + 16, 600)).toMatchObject({ side: "bottom", maxHeight: 320 });
    });

    it("takes the roomier side when neither fits, capped to that room", () => {
      expect(auto(300 + 16, 50)).toMatchObject({ side: "top", maxHeight: 300 });
      expect(auto(40, 200)).toMatchObject({ side: "bottom", maxHeight: 200 });
    });

    it("stays inside the window when both sides are tiny", () => {
      const p = auto(30, 10);
      expect(p.side).toBe("top");
      expect(p.maxHeight).toBeLessThanOrEqual(14);
      expect(p.maxHeight).toBeGreaterThanOrEqual(0);
    });
  });
});
