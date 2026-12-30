// @vitest-environment jsdom
// The built-in Claude descriptor expresses its own id and session rule, independent of which
// backend the shared table selects as the default.
import { describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));
vi.mock("@shared/agent-backends.json", () => ({
  default: {
    defaultBackendId: "other",
    sessionBackendIds: ["claude"],
    ownDefaultModelIds: ["claude"],
    claudeKeys: { binaryPath: "b", model: "m", effort: "e" },
  },
}));

import {
  CLAUDE_BACKEND_ID,
  DEFAULT_BACKEND_ID,
  backendById,
} from "@features/agent/web/lib/backends";

describe("the built-in Claude backend id", () => {
  it("stays claude with its session rule when the default backend differs", () => {
    expect(DEFAULT_BACKEND_ID).toBe("other");
    expect(CLAUDE_BACKEND_ID).toBe("claude");
    const claude = backendById("claude");
    expect(claude?.id).toBe("claude");
    expect(claude?.chatIdIsSession).toBe(true);
  });
});
