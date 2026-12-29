// @vitest-environment jsdom
// Settings > Agent > Python sandbox > Folders (ADR 2026-12-04): Writer's own write list greyed with
// no Remove, the user's write list and socket list each with Remove, which never asks.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const store = vi.hoisted(() => ({
  choices: { builtin: [] as string[], writable: [] as string[], sockets: [] as string[] },
  forgot: [] as [string, string][],
  fail: null as string | null,
}));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args?: { choice: "write" | "sockets"; folder: string }) => {
    if (store.fail) throw new Error(store.fail);
    if (cmd === "secrets_folder_choices") return structuredClone(store.choices);
    if (cmd === "secrets_folder_choice_forget") {
      store.forgot.push([args!.choice, args!.folder]);
      const list = args!.choice === "write" ? store.choices.writable : store.choices.sockets;
      list.splice(list.indexOf(args!.folder), 1);
      return null;
    }
    throw new Error(cmd);
  }),
}));

import { Folders } from "../web/folders-section";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLElement;
let root: Root;
beforeEach(() => {
  store.choices = {
    builtin: ["~/.aws/sso/cache", "~/.kube/cache"],
    writable: ["~/work/out"],
    sockets: ["~/.docker"],
  };
  store.forgot = [];
  store.fail = null;
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const list = (id: string) =>
  [...container.querySelectorAll(`[data-folder-list="${id}"] [data-folder-choice]`)].map((r) =>
    r.getAttribute("data-folder-choice"),
  );

const remove = (f: string) =>
  container.querySelector<HTMLButtonElement>(`[data-folder-choice="${f}"] button`);

describe("Folders", () => {
  it("lists Writer's list without Remove, then the user's write list and socket list with it", async () => {
    await act(async () => root.render(<Folders />));
    expect(list("builtin")).toEqual(["~/.aws/sso/cache", "~/.kube/cache"]);
    expect(container.querySelectorAll('[data-folder-list="builtin"] button')).toHaveLength(0);
    expect(list("write")).toEqual(["~/work/out"]);
    expect(list("sockets")).toEqual(["~/.docker"]);
    expect(remove("~/work/out")).not.toBeNull();
    expect(remove("~/.docker")).not.toBeNull();
  });

  it("says in words why the lists could not be read", async () => {
    store.fail = "IO error: EIO: the list is damaged";
    await act(async () => root.render(<Folders />));
    expect(container.querySelector("[role=alert]")!.textContent).toBe("the list is damaged");
  });

  it("removes one entry without asking and lists the rest", async () => {
    await act(async () => root.render(<Folders />));
    await act(async () => remove("~/work/out")!.click());
    expect(store.forgot).toEqual([["write", "~/work/out"]]);
    expect(list("write")).toEqual([]);
    await act(async () => remove("~/.docker")!.click());
    expect(store.forgot[1]).toEqual(["sockets", "~/.docker"]);
    expect(container.textContent).toContain("None.");
    expect(list("sockets")).toEqual([]);
  });
});
