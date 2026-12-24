// `createNewFile` (src/lib/new-file.ts): the one flow of "New chart" and "New drawing".
import { beforeEach, expect, it, vi } from "vite-plus/test";

const env = vi.hoisted(() => ({
  opened: [] as string[],
  notices: [] as string[],
  openFails: false,
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@/lib/link-activation", () => ({
  openPath: vi.fn(async (path: string) => {
    if (env.openFails) throw new Error("no such tab");
    env.opened.push(path);
  }),
}));
vi.mock("@/components/editor-area/editor-notice-store", () => ({
  showEditorNotice: (message: string) => void env.notices.push(message),
}));

import { createNewFile } from "@/lib/new-file";
import { useWorkspaceStore } from "@/stores/workspace-store";

const refreshed: string[] = [];
beforeEach(() => {
  refreshed.length = env.opened.length = env.notices.length = 0;
  env.openFails = false;
  useWorkspaceStore.setState({
    root: "/v",
    refreshDirectory: async (dir: string) => void refreshed.push(dir),
  } as never);
});

it("asks for a vault-relative folder, lists the file and opens it", async () => {
  const create = vi.fn(async (folder: string) => `${folder}Thing 2.x`);
  await createNewFile("/v/Notes", "thing", create);
  await createNewFile("/v", "thing", create);
  expect(create.mock.calls).toEqual([["Notes/"], [""]]);
  expect(refreshed).toEqual(["/v/Notes", "/v"]);
  expect(env.opened).toEqual(["/v/Notes/Thing 2.x", "/v/Thing 2.x"]);
  expect(env.notices).toEqual([]);
});

it("a file that could not be made is told, and nothing opens", async () => {
  const create = vi.fn(async () => Promise.reject(new Error("no")));
  await createNewFile("/v", "thing", create);
  await createNewFile("/elsewhere", "thing", create);
  expect(create).toHaveBeenCalledTimes(1);
  expect(env.notices).toEqual(Array(2).fill("The thing could not be created"));
  expect([refreshed, env.opened]).toEqual([[], []]);
});

it("a file that was made and did not open is not said to be missing", async () => {
  env.openFails = true;
  await createNewFile("/v", "thing", async () => "Thing.x");
  expect(env.notices).toEqual(["The thing could not be opened"]);
});
