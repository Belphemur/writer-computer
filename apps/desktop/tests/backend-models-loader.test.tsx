// @vitest-environment jsdom
// The one loader of a backend's live model list: cached once, a refresh that keeps the last list,
// one fetch at a time, a failure that keeps what was known and says why, and an invalidation that
// forgets. Claude's list (the CLI) and OpenCode's (its server) both go through it.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { useBackendModels } from "@/hooks/use-backend-models";
import {
  backendModelsFailure,
  invalidateBackendModels,
  isBackendModelsFetching,
  knownBackendModels,
  loadBackendModels,
  onBackendModelsInvalidated,
  refreshBackendModels,
  resetBackendModelsForTests,
  type BackendModel,
} from "@/lib/features/agent-backends";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const model = (id: string): BackendModel => ({ id, label: id, variants: [], available: true });

/** A backend whose `models()` answers when the test says so. */
function deferredBackend() {
  const asks: { resolve: (m: BackendModel[]) => void; reject: (e: Error) => void }[] = [];
  const models = vi.fn(
    () =>
      new Promise<BackendModel[]>((resolve, reject) => {
        asks.push({ resolve, reject });
      }),
  );
  return { backend: { backendId: "b", models }, asks, models };
}

describe("the shared model loader", () => {
  beforeEach(() => resetBackendModelsForTests());

  it("fetches once and shares the answer; a failure and an empty list are not kept", async () => {
    const { backend, asks, models } = deferredBackend();
    const a = loadBackendModels(backend);
    const b = loadBackendModels(backend);
    expect(models).toHaveBeenCalledTimes(1);
    asks[0]!.resolve([model("x")]);
    expect(await a).toEqual(await b);
    expect(await loadBackendModels(backend)).toHaveLength(1);
    expect(models).toHaveBeenCalledTimes(1);

    resetBackendModelsForTests();
    const empty = loadBackendModels(backend);
    asks[1]!.resolve([]);
    await empty;
    void loadBackendModels(backend);
    expect(models).toHaveBeenCalledTimes(3); // an empty list is asked again
  });

  it("a failure is answered again for a while, not asked for at every mount; a refresh always asks", async () => {
    vi.useFakeTimers();
    try {
      const { backend, asks, models } = deferredBackend();
      const first = loadBackendModels(backend);
      asks[0]!.reject(new Error("it did not answer"));
      await expect(first).rejects.toThrow("it did not answer");
      // a chip mounting soon after reads the failure and starts no process
      await expect(loadBackendModels(backend)).rejects.toThrow("it did not answer");
      expect(models).toHaveBeenCalledTimes(1);
      // an explicit ask (opening Settings, Retry) does
      const again = refreshBackendModels(backend);
      expect(models).toHaveBeenCalledTimes(2);
      asks[1]!.resolve([model("x")]);
      await again;
      // later, with nothing known and the failure old: a reader asks again
      resetBackendModelsForTests();
      const failing = loadBackendModels(backend);
      asks[2]!.reject(new Error("again"));
      await expect(failing).rejects.toThrow();
      vi.advanceTimersByTime(31_000);
      void loadBackendModels(backend);
      expect(models).toHaveBeenCalledTimes(4);
    } finally {
      vi.useRealTimers();
    }
  });

  it("a refresh keeps the cached list until the new one arrives, then replaces it", async () => {
    const { backend, asks, models } = deferredBackend();
    const first = loadBackendModels(backend);
    asks[0]!.resolve([model("old")]);
    await first;
    const refreshing = refreshBackendModels(backend);
    expect(isBackendModelsFetching("b")).toBe(true);
    // readers still get the last list, at once
    expect((await loadBackendModels(backend)).map((m) => m.id)).toEqual(["old"]);
    expect(knownBackendModels("b").map((m) => m.id)).toEqual(["old"]);
    asks[1]!.resolve([model("old"), model("new")]);
    await refreshing;
    expect(isBackendModelsFetching("b")).toBe(false);
    expect((await loadBackendModels(backend)).map((m) => m.id)).toEqual(["old", "new"]);
    expect(models).toHaveBeenCalledTimes(2);
  });

  it("a refresh while one runs is that one: a second click starts nothing", async () => {
    const { backend, asks, models } = deferredBackend();
    const a = refreshBackendModels(backend);
    const b = refreshBackendModels(backend);
    const c = loadBackendModels(backend); // a load joins it too
    expect(models).toHaveBeenCalledTimes(1);
    asks[0]!.resolve([model("x")]);
    await Promise.all([a, b, c]);
    // done: the next refresh asks again
    void refreshBackendModels(backend);
    expect(models).toHaveBeenCalledTimes(2);
  });

  it("a failed refresh keeps the last list and says why; the next success clears it", async () => {
    const { backend, asks } = deferredBackend();
    const first = loadBackendModels(backend);
    asks[0]!.resolve([model("kept")]);
    await first;
    const failing = refreshBackendModels(backend);
    asks[1]!.reject(new Error("it did not answer"));
    await expect(failing).rejects.toThrow("it did not answer");
    expect(backendModelsFailure("b")).toBe("it did not answer");
    expect(knownBackendModels("b").map((m) => m.id)).toEqual(["kept"]);
    expect((await loadBackendModels(backend)).map((m) => m.id)).toEqual(["kept"]);
    const again = refreshBackendModels(backend);
    asks[2]!.resolve([model("kept")]);
    await again;
    expect(backendModelsFailure("b")).toBeNull();
  });

  it("a backend that never answered has no list and a failure", async () => {
    const { backend, asks } = deferredBackend();
    const p = refreshBackendModels(backend);
    asks[0]!.reject(new Error("nope"));
    await expect(p).rejects.toThrow();
    expect(knownBackendModels("b")).toEqual([]);
    expect(backendModelsFailure("b")).toBe("nope");
  });

  it("an invalidation forgets the list, and a fetch it overtook is not used", async () => {
    const { backend, asks, models } = deferredBackend();
    const stale = loadBackendModels(backend);
    invalidateBackendModels("b");
    const fresh = loadBackendModels(backend);
    expect(models).toHaveBeenCalledTimes(2); // the old answer is stale: ask again
    asks[1]!.resolve([model("fresh")]);
    await fresh;
    asks[0]!.resolve([model("stale")]);
    await stale;
    expect(knownBackendModels("b").map((m) => m.id)).toEqual(["fresh"]);
    invalidateBackendModels("b");
    expect(knownBackendModels("b")).toEqual([]);
  });
});

describe("useBackendModels", () => {
  let container: HTMLElement;
  let root: Root;
  let seen: ReturnType<typeof useBackendModels>;
  beforeEach(() => {
    resetBackendModelsForTests();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  function Probe({
    backend,
    refreshOnMount,
  }: {
    backend: Parameters<typeof useBackendModels>[0];
    refreshOnMount?: boolean;
  }) {
    seen = useBackendModels(backend, { refreshOnMount });
    return null;
  }
  const flush = () => act(async () => await new Promise((r) => setTimeout(r, 0)));

  it("loads without a refresh unless asked", async () => {
    const { backend, asks, models } = deferredBackend();
    await act(async () => root.render(<Probe backend={backend} />));
    expect(models).toHaveBeenCalledTimes(1);
    expect(seen.state.status).toBe("loading");
    await act(async () => asks[0]!.resolve([model("x")]));
    await flush();
    expect(seen.state).toMatchObject({ status: "ready" });
    expect(seen.refreshing).toBe(false);
  });

  it("opening with refreshOnMount shows the last list while it asks again, once", async () => {
    const { backend, asks, models } = deferredBackend();
    await act(async () => root.render(<Probe backend={backend} />));
    await act(async () => asks[0]!.resolve([model("old")]));
    await flush();
    act(() => root.unmount());
    root = createRoot(container);
    await act(async () => root.render(<Probe backend={backend} refreshOnMount />));
    expect(models).toHaveBeenCalledTimes(2);
    expect(seen.refreshing).toBe(true);
    expect(seen.state).toMatchObject({ status: "ready", models: [{ id: "old" }] });
    act(() => seen.refresh()); // a repeated trigger is the same ask
    expect(models).toHaveBeenCalledTimes(2);
    await act(async () => asks[1]!.resolve([model("new")]));
    await flush();
    expect(seen.refreshing).toBe(false);
    expect(seen.state).toMatchObject({ status: "ready", models: [{ id: "new" }] });
  });

  it("a reader that moves to another backend never shows the first one's list", async () => {
    const one = deferredBackend();
    const two = {
      backend: { backendId: "two", models: vi.fn(() => new Promise<BackendModel[]>(() => {})) },
    };
    await act(async () => root.render(<Probe backend={one.backend} />));
    await act(async () => one.asks[0]!.resolve([model("first")]));
    await flush();
    expect(seen.state).toMatchObject({ status: "ready", models: [{ id: "first" }] });
    // the second one is still loading: nothing of the first is returned meanwhile
    await act(async () => root.render(<Probe backend={two.backend} />));
    expect(seen.state).toEqual({ status: "loading" });
    // and back: the first one's list is read again from the shared loader
    await act(async () => root.render(<Probe backend={one.backend} />));
    await flush();
    expect(seen.state).toMatchObject({ status: "ready", models: [{ id: "first" }] });
  });

  it("a failed refresh keeps the list on screen with the reason; with none, it is an error", async () => {
    const { backend, asks } = deferredBackend();
    await act(async () => root.render(<Probe backend={backend} refreshOnMount />));
    await act(async () => asks[0]!.reject(new Error("no list")));
    await flush();
    expect(seen.state).toEqual({ status: "error", message: "no list" });
    expect(seen.failure).toBe("no list");

    resetBackendModelsForTests();
    act(() => root.unmount());
    root = createRoot(container);
    const second = deferredBackend();
    await act(async () => root.render(<Probe backend={second.backend} />));
    await act(async () => second.asks[0]!.resolve([model("kept")]));
    await flush();
    act(() => seen.refresh());
    await act(async () => second.asks[1]!.reject(new Error("later failure")));
    await flush();
    expect(seen.state).toMatchObject({ status: "ready", models: [{ id: "kept" }] });
    expect(seen.failure).toBe("later failure");
  });
});

/** A backend like Claude: `known()` reads the list Writer kept, `models()` asks the program. */
function keptBackend(kept: BackendModel[]) {
  let onDisk = kept;
  const known = vi.fn(async () => onDisk);
  const asks: { resolve: (m: BackendModel[]) => void; reject: (e: Error) => void }[] = [];
  const models = vi.fn(
    () =>
      new Promise<BackendModel[]>((resolve, reject) => {
        asks.push({
          resolve: (m) => {
            if (m.length > 0) onDisk = m;
            resolve(m);
          },
          reject,
        });
      }),
  );
  return { backend: { backendId: "kept", models, known }, asks, models, known };
}

describe("a backend that keeps its last list", () => {
  beforeEach(() => resetBackendModelsForTests());

  it("a passive reader reads the kept list and never asks the backend", async () => {
    const { backend, models, known } = keptBackend([model("kept")]);
    expect(await loadBackendModels(backend)).toEqual([model("kept")]);
    expect(await loadBackendModels(backend)).toEqual([model("kept")]);
    expect(known).toHaveBeenCalledTimes(1);
    expect(models).not.toHaveBeenCalled();
    expect(knownBackendModels("kept")).toEqual([model("kept")]);
  });

  it("with nothing kept it asks once; after a failure a passive reader never asks again", async () => {
    vi.useFakeTimers();
    try {
      const { backend, asks, models } = keptBackend([]);
      const first = loadBackendModels(backend);
      await vi.advanceTimersByTimeAsync(0);
      expect(models).toHaveBeenCalledTimes(1);
      asks[0]!.reject(new Error("the program did not answer"));
      await expect(first).rejects.toThrow("the program did not answer");
      // at once, and long after the failure: the chip asks nothing and has no list (the reason
      // stays on `backendModelsFailure`)
      expect(await loadBackendModels(backend)).toEqual([]);
      expect(backendModelsFailure("kept")).toBe("the program did not answer");
      await vi.advanceTimersByTimeAsync(10 * 60_000);
      expect(await loadBackendModels(backend)).toEqual([]);
      expect(await loadBackendModels(backend)).toEqual([]);
      expect(models).toHaveBeenCalledTimes(1);
      // only an explicit ask (Settings, Retry) does, and a list it brings is then the known one
      const again = refreshBackendModels(backend);
      expect(models).toHaveBeenCalledTimes(2);
      asks[1]!.resolve([model("fresh")]);
      await again;
      expect(await loadBackendModels(backend)).toEqual([model("fresh")]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("the first launch's two readers share one ask", async () => {
    const { backend, asks, models } = keptBackend([]);
    const a = loadBackendModels(backend);
    const b = loadBackendModels(backend);
    await act(async () => await new Promise((r) => setTimeout(r, 0)));
    expect(models).toHaveBeenCalledTimes(1);
    asks[0]!.resolve([model("x")]);
    expect(await a).toEqual(await b);
  });

  it("a refresh asks the backend even while the kept list is being read", async () => {
    const { backend, asks, models } = keptBackend([model("kept")]);
    const passive = loadBackendModels(backend);
    const ask = refreshBackendModels(backend);
    expect(models).toHaveBeenCalledTimes(1);
    expect(await passive).toEqual([model("kept")]);
    asks[0]!.resolve([model("fresh")]);
    expect(await ask).toEqual([model("fresh")]);
  });

  it("Settings shows the kept list at once while the backend is asked, then the fresh one", async () => {
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    let seen!: ReturnType<typeof useBackendModels>;
    const { backend, asks, models } = keptBackend([model("kept")]);
    function Page() {
      seen = useBackendModels(backend, { refreshOnMount: true });
      return null;
    }
    await act(async () => root.render(<Page />));
    expect(models).toHaveBeenCalledTimes(1);
    expect(seen.refreshing).toBe(true);
    expect(seen.state).toMatchObject({ status: "ready", models: [{ id: "kept" }] });
    await act(async () => asks[0]!.resolve([model("fresh")]));
    await act(async () => await new Promise((r) => setTimeout(r, 0)));
    expect(seen.refreshing).toBe(false);
    expect(seen.state).toMatchObject({ status: "ready", models: [{ id: "fresh" }] });
    act(() => root.unmount());
    container.remove();
  });
});

describe("what a refresh tells the readers", () => {
  beforeEach(() => resetBackendModelsForTests());

  it("an empty answer is not kept and starts no second fetch", async () => {
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    const { backend, asks, models } = deferredBackend();
    function Page() {
      useBackendModels(backend, { refreshOnMount: true });
      return null;
    }
    await act(async () => root.render(<Page />));
    expect(models).toHaveBeenCalledTimes(1);
    await act(async () => asks[0]!.resolve([]));
    await act(async () => await new Promise((r) => setTimeout(r, 0)));
    expect(models).toHaveBeenCalledTimes(1);
    act(() => root.unmount());
    container.remove();
  });

  it("a kept list tells the readers once; the list they already have is not asked again", async () => {
    const { backend, asks, models } = deferredBackend();
    const told = vi.fn();
    const off = onBackendModelsInvalidated(told);
    const first = loadBackendModels(backend);
    asks[0]!.resolve([model("x")]);
    await first;
    // a chip mounting later (no refresh) reads the cached list: nothing is asked
    await loadBackendModels(backend);
    expect(models).toHaveBeenCalledTimes(1);
    const ask = refreshBackendModels(backend);
    asks[1]!.resolve([model("y")]);
    await ask;
    expect(told).toHaveBeenCalledTimes(1);
    off();
  });

  it("a start asks again after a passive failure, which the memo answers for readers", async () => {
    const { backend, asks, models } = deferredBackend();
    const chip = loadBackendModels(backend);
    asks[0]!.reject(new Error("the server was not up"));
    await expect(chip).rejects.toThrow();
    await expect(loadBackendModels(backend)).rejects.toThrow("the server was not up");
    expect(models).toHaveBeenCalledTimes(1);
    const start = loadBackendModels(backend, { retryFailure: true });
    expect(models).toHaveBeenCalledTimes(2);
    asks[1]!.resolve([model("x")]);
    expect(await start).toEqual([model("x")]);
  });
});
