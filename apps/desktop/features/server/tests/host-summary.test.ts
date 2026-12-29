// The server feature's one-line host summaries (SPECs/server-mode-spec.md §6.10): gateway state
// vocabulary keeps `off` distinct from `unconfigured`/absent.
import { describe, expect, it } from "vite-plus/test";
import { gatewaySummary } from "../web/lib/host-summary";

describe("gatewaySummary", () => {
  it("maps absent and unconfigured to not configured and keeps every other state", () => {
    expect(gatewaySummary(undefined)).toBe("Gateway: not configured");
    expect(gatewaySummary({})).toBe("Gateway: not configured");
    expect(gatewaySummary({ state: null })).toBe("Gateway: not configured");
    expect(gatewaySummary({ state: "unconfigured" })).toBe("Gateway: not configured");
    expect(gatewaySummary({ state: "off" })).toBe("Gateway: off");
    expect(gatewaySummary({ state: "pairing" })).toBe("Gateway: pairing");
    expect(gatewaySummary({ state: "connecting" })).toBe("Gateway: connecting");
    expect(gatewaySummary({ state: "connected" })).toBe("Gateway: connected");
    expect(gatewaySummary({ state: "failed" })).toBe("Gateway: failed");
  });
});
