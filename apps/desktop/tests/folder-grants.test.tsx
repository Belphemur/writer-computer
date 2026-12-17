// @vitest-environment jsdom
// The Read-only / Read and write picker of the shared folder rows (ADR 2026-12-04, "The cards"):
// what is preselected, "Asked to write" with "Allow writing here", "Allow sockets" only for a folder
// that holds a socket, and the answer's read-only set (stricter than the request, never wider).
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const invoked = vi.hoisted(() => ({
  calls: [] as [string, unknown][],
  fail: null as string | null,
}));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args?: unknown) => {
    invoked.calls.push([cmd, args]);
    if (invoked.fail) throw invoked.fail;
    return null;
  }),
}));

import { FolderGrants, useFolderModes, type FolderModes } from "@/components/folder-grants";
import type { FolderRow } from "@/lib/secret-copy";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const row = (
  folder: string,
  mode: FolderRow["mode"] = "read",
  extra: Partial<FolderRow> = {},
): FolderRow => ({
  folder,
  declared: null,
  mode,
  writePending: false,
  hasSocket: false,
  sockets: false,
  hidden: [],
  loginTokens: [],
  ...extra,
});

let seen: FolderModes;
function Card({ folders }: { folders: FolderRow[] }) {
  const modes = useFolderModes(folders);
  seen = modes;
  return <FolderGrants folders={folders} modes={modes} />;
}

let container: HTMLElement;
let root: Root;
beforeEach(() => {
  invoked.calls = [];
  invoked.fail = null;
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const checked = (r: Element) =>
  r
    .querySelector('[data-folder-mode-option][aria-checked="true"]')
    ?.getAttribute("data-folder-mode-option");
const rows = () => [...container.querySelectorAll("[data-folder-grant]")];
const click = (el: Element | null) => act(async () => (el as HTMLElement).click());

describe("the folder rows' picker", () => {
  it("preselects Read and write only for a row that asked and may write", async () => {
    await act(async () =>
      root.render(
        <Card
          folders={[
            row("~/.aws"),
            row("~/.aws/sso/cache", "readWrite"),
            row("~/plain", "readWrite", { writePending: true }),
          ]}
        />,
      ),
    );
    const [asked, listed, pending] = rows();
    // asked read-only: no picker, no write option
    expect(asked!.querySelector("[data-folder-mode-option]")).toBeNull();
    expect(asked!.querySelector("[data-folder-grant-mode]")?.textContent).toBe("read-only");
    expect(checked(listed!)).toBe("readWrite");
    expect(listed!.querySelector("[data-folder-asked-to-write]")).toBeNull();
    // asked to write, not allowed yet: Read-only, "Asked to write", Read and write unavailable
    expect(checked(pending!)).toBe("read");
    expect(pending!.querySelector("[data-folder-asked-to-write]")?.textContent).toBe(
      "Asked to write",
    );
    expect(
      pending!.querySelector<HTMLButtonElement>('[data-folder-mode-option="readWrite"]')!.disabled,
    ).toBe(true);
    // what the answer carries: only the folder the user did not leave on Read and write
    expect(seen.readOnly).toEqual(["~/plain"]);
  });

  it("makes a row stricter: Read and write to Read-only, and back", async () => {
    await act(async () => root.render(<Card folders={[row("~/.aws/sso/cache", "readWrite")]} />));
    expect(seen.readOnly).toEqual([]);
    await click(container.querySelector('[data-folder-mode-option="read"]'));
    expect(seen.readOnly).toEqual(["~/.aws/sso/cache"]);
    expect(checked(rows()[0]!)).toBe("read");
    await click(container.querySelector('[data-folder-mode-option="readWrite"]'));
    expect(seen.readOnly).toEqual([]);
  });

  it("Allow writing here asks the app, and on success the row is Read and write", async () => {
    await act(async () =>
      root.render(<Card folders={[row("~/plain", "readWrite", { writePending: true })]} />),
    );
    await click(container.querySelector("[data-folder-allow-write]"));
    expect(invoked.calls).toEqual([
      ["secrets_folder_choice_allow", { choice: "write", folder: "~/plain" }],
    ]);
    expect(container.querySelector("[data-folder-asked-to-write]")).toBeNull();
    expect(container.querySelector("[data-folder-allow-write]")).toBeNull();
    expect(checked(rows()[0]!)).toBe("readWrite");
    expect(seen.readOnly).toEqual([]);
    // the user can still make it read-only
    await click(container.querySelector('[data-folder-mode-option="read"]'));
    expect(seen.readOnly).toEqual(["~/plain"]);
  });

  it("a declined dialog changes nothing and says nothing", async () => {
    invoked.fail = "EPERM: not confirmed in the dialog; nothing was changed";
    await act(async () =>
      root.render(<Card folders={[row("~/plain", "readWrite", { writePending: true })]} />),
    );
    await click(container.querySelector("[data-folder-allow-write]"));
    expect(container.querySelector("[data-folder-asked-to-write]")).not.toBeNull();
    expect(checked(rows()[0]!)).toBe("read");
    expect(container.querySelector("[data-folder-problem]")).toBeNull();
    // another failure is said
    invoked.fail = "the keychain is locked";
    await click(container.querySelector("[data-folder-allow-write]"));
    expect(container.querySelector("[data-folder-problem]")?.textContent).toBe(
      "the keychain is locked",
    );
  });

  it("offers Allow sockets only for a folder that holds a socket, and shows it once allowed", async () => {
    await act(async () =>
      root.render(
        <Card folders={[row("~/.docker", "read", { hasSocket: true }), row("~/.kube")]} />,
      ),
    );
    expect(container.querySelectorAll("[data-folder-allow-sockets]")).toHaveLength(1);
    expect(rows()[1]!.querySelector("[data-folder-allow-sockets]")).toBeNull();
    await click(container.querySelector("[data-folder-allow-sockets]"));
    expect(invoked.calls).toEqual([
      ["secrets_folder_choice_allow", { choice: "sockets", folder: "~/.docker" }],
    ]);
    expect(container.querySelector("[data-folder-allow-sockets]")).toBeNull();
    expect(rows()[0]!.querySelector("[data-folder-sockets]")?.textContent).toBe(
      "unix sockets allowed",
    );
    // a folder the user already allowed sockets for never offers it
    await act(async () =>
      root.render(
        <Card folders={[row("~/.docker", "read", { hasSocket: true, sockets: true })]} />,
      ),
    );
    expect(container.querySelector("[data-folder-allow-sockets]")).toBeNull();
  });

  it("without modes the rows only show what was asked", async () => {
    await act(async () =>
      root.render(<FolderGrants folders={[row("~/plain", "readWrite", { writePending: true })]} />),
    );
    expect(container.querySelector("[data-folder-mode-option]")).toBeNull();
    expect(container.querySelector("[data-folder-write-pending]")?.textContent).toBe(
      "not allowed to write yet",
    );
  });

  it("a run that reads the whole vault says so in the shared words, not as a folder", async () => {
    const copy = (await import("@shared/vault-write-copy.json")).default;
    await act(async () =>
      root.render(<FolderGrants folders={[row(copy.wholeVaultRow), row("~/.aws")]} />),
    );
    expect(container.querySelector("[data-whole-vault]")?.textContent).toBe(copy.wholeVaultText);
    // the row is no folder of the home folder
    expect(rows().map((r) => r.querySelector("code")?.textContent)).toEqual(["~/.aws"]);
  });

  it("an online run that reads the chat's saved tool results shows one fixed row (2026-12-17)", async () => {
    const copy = (await import("@shared/vault-write-copy.json")).default;
    await act(async () =>
      root.render(<FolderGrants folders={[row(copy.savedResultsRow), row("~/.aws")]} />),
    );
    expect(container.querySelector("[data-saved-results]")?.textContent).toBe(
      copy.savedResultsText,
    );
    expect(rows().map((r) => r.querySelector("code")?.textContent)).toEqual(["~/.aws"]);
    // absent when the run does not read them
    await act(async () => root.render(<FolderGrants folders={[row("~/.aws")]} />));
    expect(container.querySelector("[data-saved-results]")).toBeNull();
  });

  it("an online run given the chat's temp folder shows one fixed row, no folder (2026-12-17)", async () => {
    const copy = (await import("@shared/vault-write-copy.json")).default;
    await act(async () =>
      root.render(<FolderGrants folders={[row(copy.chatTempRow), row("~/.aws")]} />),
    );
    expect(container.querySelector("[data-chat-temp]")?.textContent).toBe(copy.chatTempText);
    expect(rows().map((r) => r.querySelector("code")?.textContent)).toEqual(["~/.aws"]);
    await act(async () => root.render(<FolderGrants folders={[row("~/.aws")]} />));
    expect(container.querySelector("[data-chat-temp]")).toBeNull();
  });
});
