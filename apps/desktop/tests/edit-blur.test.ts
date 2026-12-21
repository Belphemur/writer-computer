import { describe, expect, it } from "vite-plus/test";
import { blurEndsEdit } from "../src/lib/edit-blur";

describe("blurEndsEdit: which blur ends an inline edit", () => {
  it("a blur inside the focused document ends it", () => {
    expect(blurEndsEdit({ hasFocus: () => true })).toBe(true);
  });
  it("a blur with the whole document out of focus (the window, a native picker) does not", () => {
    expect(blurEndsEdit({ hasFocus: () => false })).toBe(false);
  });
});
