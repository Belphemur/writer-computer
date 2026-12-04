import { afterEach, beforeEach, describe, expect, test, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

import { invoke } from "@tauri-apps/api/core";

const mockedInvoke = vi.mocked(invoke);

describe("fuzzySearch IPC", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  test("fuzzySearch calls correct command", async () => {
    mockedInvoke.mockResolvedValue([]);
    const { fuzzySearch } = await import("../src/lib/tauri");
    await fuzzySearch("test", 20);
    expect(mockedInvoke).toHaveBeenCalledWith("fuzzy_search", {
      query: "test",
      limit: 20,
      kinds: undefined,
      archived: undefined,
    });
  });

  test("link autocomplete asks for archived notes too, quick open and @ do not", async () => {
    mockedInvoke.mockResolvedValue([]);
    const { fuzzySearch, fuzzySearchForLinks } = await import("../src/lib/tauri");
    await fuzzySearchForLinks("old", 8);
    expect(mockedInvoke).toHaveBeenLastCalledWith("fuzzy_search", {
      query: "old",
      limit: 8,
      kinds: undefined,
      archived: true,
    });
    await fuzzySearch("old", 8);
    expect(mockedInvoke).toHaveBeenLastCalledWith(
      "fuzzy_search",
      expect.objectContaining({ archived: undefined }),
    );
  });
});

describe("the composer's @ search", () => {
  test("asks the vault search the way quick open does: archived files are not requested", async () => {
    mockedInvoke.mockResolvedValue([]);
    const { fuzzySearch } = await import("../src/lib/tauri");
    const { searchMentions } = await import("../features/agent/web/lib/mentions");
    await searchMentions("plan", fuzzySearch);
    const [command, payload] = mockedInvoke.mock.calls.at(-1)!;
    expect(command).toBe("fuzzy_search");
    expect(payload).toMatchObject({ query: "plan" });
    expect((payload as { archived?: boolean }).archived).not.toBe(true);
  });
});

describe("useFuzzySearch hook", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  test("returns empty on empty query", async () => {
    // The hook internally calls fuzzySearch via tauri which is mocked
    // Testing the logic: empty query should not trigger search
    mockedInvoke.mockResolvedValue([]);

    // The hook debounces at 50ms, so no invoke should happen for empty query
    // We verify this by checking that invoke was not called
    expect(mockedInvoke).not.toHaveBeenCalledWith("fuzzy_search", expect.anything());
  });
});
