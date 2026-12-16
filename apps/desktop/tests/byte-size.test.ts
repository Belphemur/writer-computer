import { describe, expect, it } from "vite-plus/test";
import { formatBytes } from "@/lib/byte-size";

describe("formatBytes", () => {
  it("steps from bytes to KB to MB", () => {
    expect(formatBytes(4)).toBe("4 B");
    expect(formatBytes(2048)).toBe("2.0 KB");
    expect(formatBytes(4 * 1024 * 1024)).toBe("4.0 MB");
    expect(formatBytes(25 * 1024 * 1024)).toBe("25 MB");
    expect(formatBytes(1024 * 1024 - 1)).toBe("1.0 MB");
    expect(formatBytes(1024 * 1024)).toBe("1.0 MB");
    expect(formatBytes(1023 * 1024)).toBe("1023.0 KB");
  });
});
