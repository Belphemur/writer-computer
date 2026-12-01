// The layout worker's message handler, run directly (a worker is not needed): it moves unpinned
// nodes, keeps pinned ones fixed, posts a transferable Float32Array; and the supervisor over a fake
// worker applies the batches, ignores a stale run and shuts down cleanly.
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const log = vi.hoisted(() => ({ warn: vi.fn(), error: vi.fn(), info: vi.fn(), log: vi.fn() }));
vi.mock("@/lib/logger", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/logger")>()),
  logger: log,
}));
import { DEFAULT_FORCES, forcesToSettings } from "../web/layout";
import {
  PPN,
  applyPositions,
  buildMatrices,
  type WorkerRequest,
  type WorkerResponse,
} from "../web/layout-protocol";
import { createLayoutHandler } from "../web/layout-worker-core";
import {
  INLINE_RUN_MS,
  INLINE_TICK_MS,
  WORKER_SILENT_MS,
  createInlineWorker,
  createWorkerSupervisor,
  resetWorkerBroken,
  type WorkerLike,
} from "../web/layout-worker-client";
import { applySpec, buildSpec, createModel } from "../web/model";
import { smallSlice, WITH_PROPERTIES } from "./fixtures";

function model() {
  const m = createModel();
  applySpec(m, buildSpec(smallSlice(), WITH_PROPERTIES));
  return m;
}
const settings = forcesToSettings(DEFAULT_FORCES, 4);

describe("matrices", () => {
  it("round-trips positions, flags pins and carries mass and weights", () => {
    const m = model();
    m.mergeNodeAttributes("People/Ana.md", { fixed: true });
    const { nodes, edges, keys } = buildMatrices(m);
    expect(nodes.length).toBe(m.order * PPN);
    expect(edges.length).toBe(m.size * 3);
    const i = keys.indexOf("People/Ana.md");
    expect(nodes[i * PPN + 9]).toBe(1);
    expect(nodes[i * PPN + 6]).toBeGreaterThan(1);
    nodes[i * PPN] = 99;
    nodes[keys.indexOf("People/Ben.md") * PPN] = 7;
    expect(applyPositions(m, keys, nodes)).toBe(true);
    expect(m.getNodeAttribute("People/Ana.md", "x")).not.toBe(99); // pinned keeps its place
    expect(m.getNodeAttribute("People/Ben.md", "x")).toBe(7);
    expect(applyPositions(m, keys, new Float32Array(3))).toBe(false);
  });
});

describe("worker handler", () => {
  it("moves unpinned nodes, keeps pinned ones fixed and posts a transferable Float32Array", () => {
    const m = model();
    m.mergeNodeAttributes("People/Ana.md", { x: 5, y: 6, fixed: true });
    const { nodes, edges, keys } = buildMatrices(m);
    const before = Array.from(nodes);
    const posted: { message: WorkerResponse; transfer: Transferable[] }[] = [];
    const handle = createLayoutHandler(
      (message, transfer) => posted.push({ message, transfer }),
      30,
    );

    handle({ type: "init", nodes, edges, settings });
    expect(posted).toHaveLength(1);
    const out = (posted[0]!.message as { nodes: Float32Array }).nodes;
    expect(out).toBeInstanceOf(Float32Array);
    expect(posted[0]!.transfer).toEqual([out.buffer]);
    const at = (k: string) => keys.indexOf(k) * PPN;
    expect([out[at("People/Ana.md")], out[at("People/Ana.md") + 1]]).toEqual([5, 6]);
    const moved = keys.filter(
      (k) =>
        k !== "People/Ana.md" &&
        (out[at(k)] !== before[at(k)] || out[at(k) + 1] !== before[at(k) + 1]),
    );
    expect(moved.length).toBeGreaterThan(0);

    // The next batch continues from the matrix handed back, with the edges the worker kept.
    handle({ type: "step", nodes: out });
    expect(posted).toHaveLength(2);
    expect((posted[1]!.message as { nodes: Float32Array }).nodes[at("People/Ana.md")]).toBe(5);
  });
});

function fakeWorker() {
  const sent: WorkerRequest[] = [];
  let listener: (e: MessageEvent<WorkerResponse>) => void = () => {};
  let onError: (e: unknown) => void = () => {};
  const terminate = vi.fn();
  const worker: WorkerLike = {
    postMessage: (m) => void sent.push(m),
    addEventListener: (t, l) => {
      if (t === "message") listener = l;
      else onError = l;
    },
    terminate,
  };
  const reply = (nodes: Float32Array) =>
    listener({ data: { nodes } } as MessageEvent<WorkerResponse>);
  return { worker, sent, reply, terminate, fail: (e: unknown) => onError(e) };
}

describe("worker supervisor", () => {
  it("sends init, applies each reply and asks for the next batch until stopped", () => {
    const m = model();
    const f = fakeWorker();
    const s = createWorkerSupervisor(m, settings, () => f.worker);
    s.start();
    expect(s.isRunning()).toBe(true);
    const init = f.sent[0] as Extract<WorkerRequest, { type: "init" }>;
    expect(init.type).toBe("init");
    const keys = m.nodes();
    const reply = new Float32Array(m.order * PPN);
    reply[0] = 42;
    f.reply(reply);
    expect(m.getNodeAttribute(keys[0]!, "x")).toBe(42);
    expect(f.sent[1]!.type).toBe("step");
    s.stop();
    f.reply(new Float32Array(m.order * PPN));
    expect(f.sent).toHaveLength(2);
    s.kill();
    expect(f.terminate).toHaveBeenCalled();
  });

  it("stops a run whose graph changed structure under it", () => {
    const m = model();
    const f = fakeWorker();
    const s = createWorkerSupervisor(m, settings, () => f.worker);
    s.start();
    m.dropNode("Lonely.md");
    f.reply(new Float32Array((m.order + 1) * PPN));
    expect(s.isRunning()).toBe(false);
    expect(f.sent).toHaveLength(1);
    s.kill();
  });
});

describe("worker supervisor fallback", () => {
  beforeEach(() => {
    resetWorkerBroken();
    log.warn.mockClear();
    log.log.mockClear();
  });
  afterEach(() => vi.useRealTimers());

  it("runs the layout on the main thread, and logs it, when the worker cannot be created", async () => {
    vi.useFakeTimers();
    const m = model();
    const before = m.getNodeAttribute("People/Ben.md", "x");
    const s = createWorkerSupervisor(m, settings, () => {
      throw new Error("Worker is not defined");
    });
    s.start();
    expect(s.isRunning()).toBe(true);
    expect(log.warn).toHaveBeenCalledWith("app", expect.stringContaining("Worker is not defined"));
    await vi.advanceTimersByTimeAsync(50);
    expect(m.getNodeAttribute("People/Ben.md", "x")).not.toBe(before);
    s.kill();
  });

  it("switches to the main thread when the worker errors after it started", async () => {
    vi.useFakeTimers();
    const m = model();
    const before = m.getNodeAttribute("People/Ben.md", "x");
    const f = fakeWorker();
    const s = createWorkerSupervisor(m, settings, () => f.worker);
    s.start();
    f.fail({ message: "Script load denied by the content security policy" });
    expect(f.terminate).toHaveBeenCalled();
    expect(log.warn).toHaveBeenCalledWith("app", expect.stringContaining("Script load denied"));
    expect(s.isRunning()).toBe(true);
    await vi.advanceTimersByTimeAsync(50);
    expect(m.getNodeAttribute("People/Ben.md", "x")).not.toBe(before);
    s.kill();
  });

  it("remembers a broken worker: the second supervisor does not spawn and nothing is logged twice", () => {
    vi.useFakeTimers();
    const spawn = vi.fn((): WorkerLike => {
      throw new Error("nope");
    });
    const a = createWorkerSupervisor(model(), settings, spawn);
    a.start();
    const b = createWorkerSupervisor(model(), settings, spawn);
    b.start();
    expect(spawn).toHaveBeenCalledTimes(1);
    expect(log.warn).toHaveBeenCalledTimes(1);
    expect(b.isRunning()).toBe(true);
    a.kill();
    b.kill();
  });

  it("a worker that never answers is logged after 3 s and replaced by the main thread", async () => {
    vi.useFakeTimers();
    const m = model();
    const f = fakeWorker();
    const s = createWorkerSupervisor(m, settings, () => f.worker);
    s.start();
    expect(log.log).toHaveBeenCalledWith("info", "app", "graph layout worker started");
    await vi.advanceTimersByTimeAsync(WORKER_SILENT_MS - 1);
    expect(log.warn).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(2);
    expect(log.warn).toHaveBeenCalledWith("app", expect.stringContaining("no message within"));
    expect(log.warn).toHaveBeenCalledWith("app", expect.stringContaining("this run"));
    expect(f.terminate).toHaveBeenCalled();
    expect(s.isRunning()).toBe(true);
    s.kill();
  });

  it("silence is not remembered: the next supervisor still spawns a worker", async () => {
    vi.useFakeTimers();
    const f = fakeWorker();
    const spawn = vi.fn(() => f.worker);
    const a = createWorkerSupervisor(model(), settings, spawn);
    a.start();
    await vi.advanceTimersByTimeAsync(WORKER_SILENT_MS + 1);
    const b = createWorkerSupervisor(model(), settings, spawn);
    b.start();
    expect(spawn).toHaveBeenCalledTimes(2);
    a.kill();
    b.kill();
  });

  it("a reply landing on the tick of the timeout wins and nothing is marked broken", async () => {
    vi.useFakeTimers();
    const m = model();
    const f = fakeWorker();
    const spawn = vi.fn(() => f.worker);
    const s = createWorkerSupervisor(m, settings, spawn);
    s.start();
    setTimeout(() => f.reply(new Float32Array(m.order * PPN)), WORKER_SILENT_MS);
    await vi.advanceTimersByTimeAsync(WORKER_SILENT_MS + 5);
    expect(log.warn).not.toHaveBeenCalled();
    expect(f.terminate).not.toHaveBeenCalled();
    const next = createWorkerSupervisor(model(), settings, spawn);
    next.start();
    expect(spawn).toHaveBeenCalledTimes(2);
    s.kill();
    next.kill();
  });

  it("logs the first message with its delay, once, and a heard worker is not replaced", async () => {
    vi.useFakeTimers();
    const m = model();
    const f = fakeWorker();
    const s = createWorkerSupervisor(m, settings, () => f.worker);
    s.start();
    f.reply(new Float32Array(m.order * PPN));
    f.reply(new Float32Array(m.order * PPN));
    const lines = log.log.mock.calls.filter((c) => String(c[2]).includes("first message"));
    expect(lines).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(WORKER_SILENT_MS + 10);
    expect(log.warn).not.toHaveBeenCalled();
    s.kill();
  });

  it("an inline tick runs a bounded burst of iterations, not a whole batch of work", async () => {
    vi.useFakeTimers();
    const m = model();
    const { nodes, edges } = buildMatrices(m);
    // Every clock read costs 3 ms: a tick of INLINE_TICK_MS reads it 1 + 3 times, so 3 iterations.
    const clock = vi.fn(() => clock.mock.calls.length * 3);
    const w = createInlineWorker(clock);
    const replies: unknown[] = [];
    w.addEventListener("message", (e) => replies.push(e.data));
    w.postMessage({ type: "init", nodes, edges, settings }, []);
    await vi.advanceTimersByTimeAsync(0);
    expect(replies).toHaveLength(1);
    expect(clock.mock.calls.length).toBeLessThanOrEqual(Math.ceil(INLINE_TICK_MS / 3) + 2);
    w.terminate();
  });

  it("an inline run stops by itself after its short budget, and kill stops further batches", async () => {
    vi.useFakeTimers();
    const m = model();
    const s = createWorkerSupervisor(m, settings, () => {
      throw new Error("nope");
    });
    s.start();
    await vi.advanceTimersByTimeAsync(INLINE_RUN_MS - 1);
    expect(s.isRunning()).toBe(true);
    await vi.advanceTimersByTimeAsync(2);
    expect(s.isRunning()).toBe(false);

    const k = createWorkerSupervisor(m, settings, () => {
      throw new Error("nope");
    });
    k.start();
    await vi.advanceTimersByTimeAsync(20);
    k.kill();
    const snapshot = m.getNodeAttribute("People/Ben.md", "x");
    await vi.advanceTimersByTimeAsync(200);
    expect(m.getNodeAttribute("People/Ben.md", "x")).toBe(snapshot);
  });
});
