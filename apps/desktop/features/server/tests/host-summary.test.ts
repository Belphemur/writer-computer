// The server feature's one-line host summaries (SPECs/server-mode-spec.md §6.10): gateway state
// vocabulary keeps `off` distinct from `unconfigured`/absent.
import { describe, expect, it } from "vite-plus/test";
import { FEATURE_MANIFESTS } from "@/lib/features/manifests";
import type { HostInfo } from "../web/ipc";
import { backendLabel, gatewaySummary, runnableBackends } from "../web/lib/host-summary";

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

describe("backendLabel", () => {
  it("names a backend as its own half does, and one it does not know by its id", () => {
    expect(["claude", "opencode", "other"].map(backendLabel)).toEqual([
      "Claude Code",
      "OpenCode",
      "other",
    ]);
  });
});

describe("runnableBackends", () => {
  it("offers no agent row for the features of a host that are not agents", () => {
    const features = FEATURE_MANIFESTS.filter((m) => m.host && m.id !== "opencode").map(
      (m) => m.id,
    );
    expect(features).toContain("bases");
    expect(runnableBackends({ features } as unknown as HostInfo)).toEqual(["claude"]);
    expect(
      runnableBackends({ features: [...features, "opencode"] } as unknown as HostInfo),
    ).toEqual(["claude", "opencode"]);
  });
});
