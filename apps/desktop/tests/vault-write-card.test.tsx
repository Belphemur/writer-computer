// @vitest-environment jsdom
// "Writes to the vault" on every approval (ADR 2026-12-10): a distinct, loud section with each path
// and the picker (stricter only), the words shared with the native dialogs, and the list lines.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import vaultWrite from "@shared/vault-write-copy.json";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => null) }));

import { FolderGrants, useFolderModes } from "@/components/folder-grants";
import {
  VAULT_WRITES_ALLOWS,
  VAULT_WRITES_TITLE,
  folderLabel,
  isVaultRow,
  vaultPath,
  type FolderRow,
} from "@/lib/secret-copy";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const row = (folder: string, mode: FolderRow["mode"]): FolderRow => ({
  folder,
  declared: null,
  mode,
  writePending: false,
  sockets: false,
  hasSocket: false,
  hidden: [],
  loginTokens: [],
});

const ROWS = [
  row("~/.aws", "read"),
  row("vault:Reports/", "readWrite"),
  row("vault:Notes/q4.md", "readWrite"),
];

function Card({ onModes }: { onModes?: (readOnly: string[]) => void }) {
  const modes = useFolderModes(ROWS);
  onModes?.(modes.readOnly);
  return <FolderGrants folders={ROWS} modes={modes} />;
}

let container: HTMLElement;
let root: Root;
beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

describe("vault writes on a card", () => {
  it("shows its own titled section with each path, apart from the home folders", async () => {
    await act(async () => root.render(<Card />));
    const section = container.querySelector("[data-vault-writes]")!;
    expect(section.querySelector("[data-vault-writes-title]")!.textContent).toBe(
      VAULT_WRITES_TITLE,
    );
    expect(VAULT_WRITES_TITLE).toBe("Writes to the vault");
    expect(
      [...section.querySelectorAll("[data-vault-write] code")].map((c) => c.textContent),
    ).toEqual(["Reports/", "Notes/q4.md"]);
    expect(section.textContent).toContain(VAULT_WRITES_ALLOWS);
    // the home folder stays in its own block, without the vault rows
    const home = container.querySelector("[data-folder-grants]")!;
    expect(home.textContent).toContain("~/.aws");
    expect(home.textContent).not.toContain("Reports");
  });

  it("lets the user make a vault row stricter and reports the real row as read-only", async () => {
    let readOnly: string[] = [];
    await act(async () => root.render(<Card onModes={(r) => (readOnly = r)} />));
    const first = container.querySelector("[data-vault-write]")!;
    expect(
      first.querySelector('[data-folder-mode-option="readWrite"]')!.getAttribute("aria-checked"),
    ).toBe("true");
    await act(async () =>
      first.querySelector<HTMLButtonElement>('[data-folder-mode-option="read"]')!.click(),
    );
    expect(readOnly).toEqual(["vault:Reports/"]);
  });

  it("drops the writes sentence once every vault row is made read-only", async () => {
    await act(async () => root.render(<Card />));
    expect(container.querySelector("[data-vault-writes-allows]")).not.toBeNull();
    for (const r of container.querySelectorAll("[data-vault-write]")) {
      await act(async () =>
        r.querySelector<HTMLButtonElement>('[data-folder-mode-option="read"]')!.click(),
      );
      // one row still writes until the last is changed
      const left = container.querySelector("[data-vault-writes-allows]");
      if (r.nextElementSibling) expect(left).not.toBeNull();
    }
    expect(container.querySelector("[data-vault-writes-allows]")).toBeNull();
  });

  it("says the same words as the native dialogs and names write rows in lists", () => {
    expect(vaultWrite.dialogClause).toContain("{paths}");
    expect(isVaultRow(ROWS[1]!)).toBe(true);
    expect(isVaultRow(ROWS[0]!)).toBe(false);
    expect(vaultPath(ROWS[1]!)).toBe("Reports/");
    expect(folderLabel(ROWS[1]!)).toBe("writes vault: Reports/");
    expect(folderLabel(row("vault:Reports/", "read"))).toBe("vault: Reports/");
    expect(folderLabel(ROWS[0]!)).toBe("~/.aws");
    expect(folderLabel(row("~/.aws/sso/cache", "readWrite"))).toBe(
      "~/.aws/sso/cache (read and write)",
    );
  });
});
