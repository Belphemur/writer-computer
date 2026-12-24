// @vitest-environment jsdom
// The one index-change listener of a component: what reaches it, and when it stops.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vite-plus/test";

vi.mock("@/lib/content-search", { spy: true });

import { useIndexChanged } from "@/hooks/use-index-changed";
import { onIndexChanged, type IndexChangedPayload } from "@/lib/content-search";
import { logger } from "@/lib/logger";
import { useWorkspaceStore } from "@/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const subscribe = vi.mocked(onIndexChanged);
const stop = vi.fn();
let send: (batch: IndexChangedPayload) => void;
let root: Root;

function Probe({
  onBatch,
  ...options
}: {
  onBatch: (b: IndexChangedPayload) => void;
  enabled?: boolean;
  onError?: (e: unknown) => void;
}) {
  useIndexChanged(onBatch, options);
  return null;
}
const render = (props: Parameters<typeof Probe>[0]) =>
  act(async () => root.render(<Probe {...props} />));
const batch = (over: Partial<IndexChangedPayload> = {}): IndexChangedPayload => ({
  root: "/v",
  epoch: 2,
  full: false,
  paths: ["a.md"],
  ...over,
});

beforeEach(() => {
  vi.clearAllMocks();
  subscribe.mockImplementation(async (handler) => {
    send = handler;
    return stop;
  });
  useWorkspaceStore.setState({ root: "/v", workspaceEpoch: 2 });
  root = createRoot(document.createElement("div"));
});
afterEach(() => act(async () => root.unmount()));

it("a batch of a workspace that is gone is dropped: another folder, or an earlier opening", async () => {
  const onBatch = vi.fn();
  await render({ onBatch });
  send(batch({ root: "/before" }));
  send(batch({ epoch: 1 }));
  expect(onBatch).not.toHaveBeenCalled();
  send(batch());
  expect(onBatch.mock.calls).toEqual([[batch()]]);
  useWorkspaceStore.setState({ root: null, workspaceEpoch: null });
  send(batch());
  expect(onBatch).toHaveBeenCalledTimes(1);
});

it("listens once, calls the latest handler, and stops when disabled", async () => {
  const [first, second] = [vi.fn(), vi.fn()];
  await render({ onBatch: first });
  await render({ onBatch: second });
  send(batch());
  expect([first.mock.calls.length, second.mock.calls.length]).toEqual([0, 1]);
  expect(subscribe).toHaveBeenCalledTimes(1);
  await render({ onBatch: second, enabled: false });
  expect(stop).toHaveBeenCalledTimes(1);
  send(batch());
  expect(second).toHaveBeenCalledTimes(1);
});

it("a listener that cannot be registered goes to onError, else to the log", async () => {
  const warn = vi.spyOn(logger, "warn").mockImplementation(() => {});
  const failure = new Error("event bus closed");
  subscribe.mockRejectedValue(failure);
  const onError = vi.fn();
  await render({ onBatch: vi.fn(), onError });
  expect(onError.mock.calls).toEqual([[failure]]);
  expect(warn).not.toHaveBeenCalled();
  await act(async () => root.render(null));
  await render({ onBatch: vi.fn() });
  expect(warn).toHaveBeenCalledTimes(1);
});
