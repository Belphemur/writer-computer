import chatErrors from "@shared/agent-chat-errors.json";
import { describe, expect, it } from "vite-plus/test";
import { CHAT_OWNERSHIP_REFUSED } from "@features/agent/web/stores/agent-store";

describe("chat ownership refusal text", () => {
  it("is the one shared string", () => {
    expect(CHAT_OWNERSHIP_REFUSED).toBe(chatErrors.ownershipRefused);
    expect(CHAT_OWNERSHIP_REFUSED.length).toBeGreaterThan(0);
  });
});
