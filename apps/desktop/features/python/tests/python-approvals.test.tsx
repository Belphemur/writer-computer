// @vitest-environment jsdom
// The Python sandbox page lists the "Always allow" approvals of online runs, each revocable.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const calls = vi.hoisted(() => ({
  list: [] as { secret: string; project: string }[],
  revoked: [] as string[][],
  refuse: null as string | null,
}));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args?: { secret: string; project: string }) => {
    if (cmd === "secrets_approvals") return calls.list;
    if (cmd === "secrets_folder_choices") return { builtin: [], writable: [], sockets: [] };
    if (cmd === "secrets_revoke_approval") {
      // Tauri rejects with the command's error as a string
      // eslint-disable-next-line typescript/only-throw-error
      if (calls.refuse) throw calls.refuse;
      calls.revoked.push([args!.secret, args!.project]);
      calls.list = calls.list.filter(
        (r) => !(r.secret === args!.secret && r.project === args!.project),
      );
      return null;
    }
    throw new Error(cmd);
  }),
}));
vi.mock("@/components/settings-panel/setting-rows", () => ({
  SettingRows: ({ defs }: { defs: { key: string }[] }) => (
    <div data-rows>{defs.map((d) => d.key).join(",")}</div>
  ),
}));

import PythonSection from "../web/python-section";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLElement;
let root: Root;
beforeEach(() => {
  calls.list = [
    { secret: "JIRA_TOKEN", project: "/vault/Work" },
    { secret: "*", project: "/vault/Work" },
  ];
  calls.revoked = [];
  calls.refuse = null;
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

describe("Python sandbox page", () => {
  it("keeps the feature's settings and lists each approval with its project", async () => {
    await act(async () => root.render(<PythonSection />));
    expect(container.querySelector("[data-rows]")?.textContent).toContain("agent.python.network");
    const rows = [...container.querySelectorAll("[data-python-approval]")];
    expect(rows.map((r) => r.getAttribute("data-python-approval"))).toEqual(["JIRA_TOKEN", "*"]);
    expect(rows[0]!.textContent).toContain("/vault/Work");
    expect(rows[1]!.textContent).toContain("Runs without secrets");
  });

  it("revokes one approval and lists the rest", async () => {
    await act(async () => root.render(<PythonSection />));
    const revoke = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Revoke JIRA_TOKEN in /vault/Work"]',
    )!;
    await act(async () => revoke.click());
    expect(calls.revoked).toEqual([["JIRA_TOKEN", "/vault/Work"]]);
    expect(
      [...container.querySelectorAll("[data-python-approval]")].map((r) =>
        r.getAttribute("data-python-approval"),
      ),
    ).toEqual(["*"]);
  });

  it("says in words why one could not be revoked, also after the list was read again", async () => {
    calls.refuse = "IO error: EIO: the keychain is locked";
    await act(async () => root.render(<PythonSection />));
    await act(async () =>
      container
        .querySelector<HTMLButtonElement>('button[aria-label^="Revoke JIRA_TOKEN"]')!
        .click(),
    );
    expect(container.querySelector("[data-python-approvals] [role=alert]")!.textContent).toBe(
      "the keychain is locked",
    );
  });

  it("says so when there is none", async () => {
    calls.list = [];
    await act(async () => root.render(<PythonSection />));
    expect(container.querySelector("[data-python-approvals-empty]")).not.toBeNull();
  });
});
