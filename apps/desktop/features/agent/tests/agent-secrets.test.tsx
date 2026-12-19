// @vitest-environment jsdom
// Secrets in the agent pane (ADR 2026-12-02): the request card, the approval card that names the
// secrets, and the reducer that keeps a request out of the transcript. A sentinel stands for the
// value typed in the card.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const hoisted = vi.hoisted(() => ({
  answerSecret: vi.fn(
    async (_id: string, _a: string, _name?: string): Promise<string | null> => null,
  ),
  openEntry: vi.fn(async (_id: string, _name: string): Promise<string | null> => null),
  decide: vi.fn(async (..._a: unknown[]) => {}),
  answerRun: vi.fn(
    async (_id: string, _a: string, _readOnly?: string[]): Promise<string | null> => null,
  ),
  revoke: vi.fn(async (_id: string): Promise<string | null> => null),
}));
vi.mock("@features/agent/web/hooks/agent-api", () => ({
  answerAgentSecret: (id: string, a: string, name?: string) => hoisted.answerSecret(id, a, name),
  openAgentSecretEntry: (id: string, name: string) => hoisted.openEntry(id, name),
  answerAgentSecretRun: (id: string, a: string, readOnly?: string[]) =>
    hoisted.answerRun(id, a, readOnly),
  decideAgentPermission: (...a: unknown[]) => hoisted.decide(...a),
  revokeAgentChatAllow: (id: string) => hoisted.revoke(id),
}));

import {
  NEVER_SEES,
  SecretCard,
  TRUST_THE_SCRIPTS,
  WRITTEN_BY_AGENT,
} from "@features/agent/web/components/secret-card";
import { SecretRunCard } from "@features/agent/web/components/secret-run-card";
import { ChatAllowanceLine } from "@features/agent/web/components/chat-allowance-line";
import { createChat, reduceEvent } from "@features/agent/web/lib/reduce";
import type { AgentEvent } from "@features/agent/web/lib/events";
import type { SecretRequestView } from "@features/agent/web/lib/transcript";
import type { FolderRow } from "@/lib/secret-copy";

/** One folder of a run as the app sends it. */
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

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const SENTINEL = "sentinel-Zq93-VALUE";
let container: HTMLElement;
let root: Root;
beforeEach(() => {
  hoisted.answerSecret.mockClear();
  hoisted.openEntry.mockClear();
  hoisted.decide.mockClear();
  hoisted.answerRun.mockClear();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const $ = (sel: string) => container.querySelector<HTMLElement>(sel);
const button = (label: string) =>
  [...container.querySelectorAll("button")].find((b) => b.textContent === label)!;
const ROW = {
  name: "JIRA_TOKEN",
  reason: "to update the sprint",
  hint: "Atlassian > Account settings",
  exists: false,
  update: false,
  stored: false,
};
const REQUEST: SecretRequestView = { requestId: "r1", secrets: [ROW] };
const withRow = (patch: Partial<typeof ROW>): SecretRequestView => ({
  requestId: "r1",
  secrets: [{ ...ROW, ...patch }],
});

describe("the request card", () => {
  const mount = (r: SecretRequestView = REQUEST) =>
    act(async () => root.render(<SecretCard request={r} />));

  it("says the agent is waiting only while a call waits on the card (D8)", async () => {
    await mount();
    expect($("[data-agent-waiting]")).toBeNull();
    await act(async () => root.render(<SecretCard request={REQUEST} waiting />));
    expect($("[data-agent-waiting]")?.textContent).toBe("The agent is waiting for your answer.");
  });

  it("names the secret, labels the agent's words and says the agent never sees the value", async () => {
    await mount();
    expect($("[data-secret-row]")?.textContent).toContain("JIRA_TOKEN");
    expect($("[data-agent-secret-reason]")?.textContent).toContain(
      "The agent says: to update the sprint",
    );
    expect($("[data-agent-secret-reason]")?.textContent).toContain("Atlassian > Account settings");
    expect($("[data-agent-secret-never-sees]")?.textContent).toBe(
      "The agent never sees this value. Only Writer stores it.",
    );
    expect(NEVER_SEES).toBe("The agent never sees this value. Only Writer stores it.");
    expect($("[data-agent-secret-where]")?.textContent).toContain("system keychain");
    expect($("[data-agent-secret-where]")?.textContent).toContain("this project only");
    expect(button("Save…")).toBeDefined();
    expect(button("Not now")).toBeDefined();
    expect(container.textContent).not.toContain("Grant");
  });

  /** ADR 2026-12-02, addendum 3, point 4: the card only says what is asked. The value is typed in
   *  the secret-entry window, so the card has no field at all. */
  it("has no value field: Save opens the entry window, and no value passes through the card", async () => {
    await mount();
    expect(container.querySelector("input")).toBeNull();
    expect(container.querySelector("textarea")).toBeNull();
    await act(async () => button("Save…").click());
    expect(hoisted.openEntry).toHaveBeenCalledWith("r1", "JIRA_TOKEN");
    expect(hoisted.answerSecret).not.toHaveBeenCalled();
    expect(container.innerHTML).not.toContain(SENTINEL);
  });

  it("Not now answers without a value", async () => {
    await mount();
    await act(async () => button("Not now").click());
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "not-now", undefined);
  });

  it("offers to grant or replace a secret that already exists", async () => {
    await mount(withRow({ exists: true }));
    expect(button("Replace…")).toBeDefined();
    await act(async () => button("Grant").click());
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "grant", "JIRA_TOKEN");
    await act(async () => button("Replace…").click());
    expect(hoisted.openEntry).toHaveBeenCalledWith("r1", "JIRA_TOKEN");
  });

  /** Issue #79: an update request for a secret the agent is already granted here offers Replace…
   *  only (no Grant), says "Update a secret" and its value is still typed only in the entry
   *  window; refusing leaves the old value untouched. */
  it("an update request offers Replace… only and refusing it changes nothing", async () => {
    await mount(withRow({ exists: true, update: true }));
    expect(container.textContent).toContain("Update a secret");
    expect(container.querySelector("[data-secret-row-status='open']")?.textContent).toContain(
      "Stored",
    );
    expect(container.textContent).not.toContain("Stored, not granted");
    expect(button("Replace…")).toBeDefined();
    expect(button("Grant")).toBeUndefined();
    expect(container.querySelector("input")).toBeNull();
    expect(container.innerHTML).not.toContain(SENTINEL);
    await act(async () => button("Replace…").click());
    expect(hoisted.openEntry).toHaveBeenCalledWith("r1", "JIRA_TOKEN");
    // the card stays open until the entry window stores the value; Not now changes nothing
    await act(async () => button("Not now").click());
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "not-now", undefined);
    expect(hoisted.openEntry).toHaveBeenCalledTimes(1);
  });

  /** A mixed list (an add and an update) is one card with one row each: the add keeps Save… or
   *  Replace…/Grant, the update keeps Replace… only. */
  it("a mixed add and update card keeps each row's own action", async () => {
    await mount({
      requestId: "r1",
      secrets: [
        { ...ROW, name: "NEW_KEY", reason: "needed" },
        { ...ROW, name: "OLD_KEY", exists: true, update: false },
        { ...ROW, name: "JIRA_TOKEN", exists: true, update: true },
      ],
    });
    expect(container.textContent).toContain("Add or update secrets");
    const row = (name: string) => $("[data-secret-row='" + name + "']")!;
    expect(row("NEW_KEY").textContent).toContain("Not stored");
    expect(row("NEW_KEY").querySelector("button[aria-label='Save NEW_KEY']")).not.toBeNull();
    expect(row("OLD_KEY").textContent).toContain("Stored, not granted");
    expect(row("OLD_KEY").querySelector("button[aria-label='Replace OLD_KEY']")).not.toBeNull();
    expect(row("OLD_KEY").querySelector("button[aria-label='Grant OLD_KEY']")).not.toBeNull();
    expect(row("JIRA_TOKEN").textContent).toContain("Stored");
    expect(row("JIRA_TOKEN").textContent).not.toContain("Stored, not granted");
    expect(
      row("JIRA_TOKEN").querySelector("button[aria-label='Replace JIRA_TOKEN']"),
    ).not.toBeNull();
    expect(row("JIRA_TOKEN").querySelector("button[aria-label='Grant JIRA_TOKEN']")).toBeNull();
  });

  it("has Don't ask again in this chat, which answers mute", async () => {
    await mount();
    await act(async () => button("Don't ask again in this chat").click());
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "mute", undefined);
  });

  it("Escape is Not now", async () => {
    await mount();
    await act(async () => {
      $("[data-agent-secret]")!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
      );
    });
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "not-now", undefined);
  });

  it("shows a failed answer and stays open", async () => {
    hoisted.openEntry.mockResolvedValueOnce("Writer could not open the window");
    await mount();
    await act(async () => button("Save…").click());
    expect($("[data-agent-secret-problem]")?.textContent).toContain("could not open");
    expect($("[data-agent-secret]")).not.toBeNull();
  });

  /** Point 3: the agent's reason and hint are plain text, URLs are not links and their domain is
   *  bold, and both warnings are there. */
  it("shows the agent's words as plain text: no links, no markdown, the domain of a URL in bold", async () => {
    await mount(
      withRow({
        reason:
          "Open [your account](https://evil.example.com/login) and **paste** it. See <a href='https://x.test'>x</a>",
        hint: "Get it at https://id.atlassian.com/manage/api-tokens, or www.example.org.",
      }),
    );
    const words = $("[data-agent-secret-reason]")!;
    // nothing is clickable or rendered: no anchor, no emphasis, no HTML from the text
    expect(words.querySelector("a")).toBeNull();
    expect(words.querySelector("em")).toBeNull();
    expect(words.querySelector("[href]")).toBeNull();
    expect(words.querySelectorAll("button, [role='link'], [tabindex]").length).toBe(0);
    expect(words.textContent).toContain("[your account](https://evil.example.com/login)");
    expect(words.textContent).toContain("**paste**");
    expect(words.textContent).toContain("<a href='https://x.test'>x</a>");
    const bold = [...words.querySelectorAll("[data-plain-domain]")].map((n) => n.textContent);
    expect(bold).toEqual(["evil.example.com", "x.test", "id.atlassian.com", "www.example.org"]);
    expect(words.textContent).toContain("https://id.atlassian.com/manage/api-tokens,");
  });

  /** Addendum of 2026-12-03: one card, one row per secret; a row stored shows as stored while the
   *  others stay open; Not now and Don't ask again are for the whole card. */
  it("shows one row per secret and marks the stored ones", async () => {
    await mount({
      requestId: "r1",
      secrets: [
        { ...ROW, name: "DD_API_KEY_PBSC", stored: true },
        { ...ROW, name: "DD_APP_KEY_PBSC" },
      ],
    });
    expect(container.querySelectorAll("[data-secret-row]").length).toBe(2);
    expect(
      $('[data-secret-row="DD_API_KEY_PBSC"] [data-secret-row-status="stored"]'),
    ).not.toBeNull();
    expect($('[data-secret-row="DD_APP_KEY_PBSC"] [data-secret-row-status="open"]')).not.toBeNull();
    // only the open row can be saved; each Save names its own row
    expect(container.querySelectorAll("button[aria-label^='Save ']").length).toBe(1);
    await act(async () => $("button[aria-label='Save DD_APP_KEY_PBSC']")!.click());
    expect(hoisted.openEntry).toHaveBeenCalledWith("r1", "DD_APP_KEY_PBSC");
    expect(container.querySelectorAll("[data-agent-secret-never-sees]").length).toBe(1);
    expect(
      container.querySelectorAll("button[aria-label='Save DD_APP_KEY_PBSC'], button").length,
    ).toBeGreaterThan(2);
    expect(container.innerHTML).not.toContain(SENTINEL);
  });

  it("carries both warnings, in these words", async () => {
    await mount();
    expect($('[data-agent-secret-warning="agent"]')?.textContent).toBe(WRITTEN_BY_AGENT);
    expect($('[data-agent-secret-warning="scripts"]')?.textContent).toBe(TRUST_THE_SCRIPTS);
    expect(WRITTEN_BY_AGENT).toBe(
      "Written by the agent. It may come from something it read; check the service and the address before you paste.",
    );
    expect(TRUST_THE_SCRIPTS).toBe("Only add a secret you'd trust the scripts you approve with.");
  });
});

describe("the request reducer", () => {
  const event = (e: Record<string, unknown>) => e as unknown as AgentEvent;
  it("builds the rows, marks one stored, and clears the card when it resolves", () => {
    let chat = reduceEvent(
      createChat("c"),
      event({
        type: "secret-request",
        requestId: "r1",
        secrets: [
          { name: "A_KEY", reason: "a", exists: false, update: false },
          { name: "B_KEY", reason: "b", hint: "h", exists: true, update: true },
        ],
      }),
    );
    expect(chat.secretRequest?.secrets.map((r) => [r.name, r.stored, r.hint ?? null])).toEqual([
      ["A_KEY", false, null],
      ["B_KEY", false, "h"],
    ]);
    expect(chat.secretRequest?.secrets.map((r) => [r.name, r.update, r.exists])).toEqual([
      ["A_KEY", false, false],
      ["B_KEY", true, true],
    ]);
    chat = reduceEvent(
      chat,
      event({ type: "secret-row-stored", requestId: "other", name: "A_KEY" }),
    );
    expect(chat.secretRequest?.secrets[0]?.stored).toBe(false);
    chat = reduceEvent(chat, event({ type: "secret-row-stored", requestId: "r1", name: "A_KEY" }));
    expect(chat.secretRequest?.secrets.map((r) => r.stored)).toEqual([true, false]);
    chat = reduceEvent(
      chat,
      event({ type: "secret-resolved", requestId: "r1", outcome: "declined" }),
    );
    expect(chat.secretRequest).toBeNull();
  });
});

describe("Writer's own approval of an online run", () => {
  const INPUT = {
    code: "import os\nprint(os.environ['JIRA_TOKEN'])",
    dependencies: "requests",
    files: "Notes/a.csv",
    timeout: 30,
    secrets: "JIRA_TOKEN\nOTHER_TOKEN",
  };
  const RUN = {
    requestId: "run1",
    secrets: ["JIRA_TOKEN", "OTHER_TOKEN"],
    folders: [] as FolderRow[],
    online: true,
    input: INPUT,
    viaShell: false,
  };
  const mountRun = () => act(async () => root.render(<SecretRunCard run={RUN} />));

  it("says the agent is waiting only while a call waits on the card (D8)", async () => {
    await mountRun();
    expect($("[data-agent-waiting]")).toBeNull();
    await act(async () => root.render(<SecretRunCard run={RUN} waiting />));
    expect($("[data-agent-waiting]")?.textContent).toBe("The agent is waiting for your answer.");
  });

  it("names the secrets, says the agent never sees them and warns the script can send them anywhere", async () => {
    await mountRun();
    const names = [...container.querySelectorAll("[data-agent-secret-run-name]")].map(
      (n) => n.textContent,
    );
    expect(names).toEqual(["JIRA_TOKEN", "OTHER_TOKEN"]);
    expect($("[data-agent-secret-never-sees]")?.textContent).toBe(NEVER_SEES);
    expect($("[data-agent-secret-run-warning]")?.textContent).toContain("any host");
    expect(container.textContent).not.toMatch(/\bvalue of\b/i);
  });

  it("shows the script, the dependencies and the files the app observed", async () => {
    await mountRun();
    const shown = $("[data-agent-secret-run-input]")?.textContent ?? "";
    expect(shown).toContain("os.environ");
    expect(shown).toContain("requests");
    expect(shown).toContain("Notes/a.csv");
  });

  /** ADR 2026-12-02, addendum 3, point 2: an ad-hoc run that names a secret has no Always allow. */
  it("offers Allow once and Deny, no Always allow, and says how to allow it every time", async () => {
    await mountRun();
    const labels = [...container.querySelectorAll("button")].map((b) => b.textContent);
    // the chevron has no text: it is the dropdown of the split button
    expect(labels).toEqual(["Allow once", "", "Deny"]);
    expect(container.textContent).not.toMatch(/always allow/i);
    expect($("[data-agent-secret-run-skill]")?.textContent).toBe(
      "To allow this every time, make it a skill.",
    );
  });

  it("answers once or deny, and Escape denies", async () => {
    await mountRun();
    await act(async () => button("Allow once").click());
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "once", []);
    await act(async () => button("Deny").click());
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "deny", []);
    await act(async () => {
      $("[data-agent-secret-run]")!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
      );
    });
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "deny", []);
  });

  /** ADR 2026-11-30 addendum 2026-12-03: an online run with no secret is Writer's card too. */
  it("asks about the network alone, with Always allow, and names no secret", async () => {
    const plain = { ...RUN, secrets: [], input: { code: "print(1)", online: true } };
    await act(async () => root.render(<SecretRunCard run={plain} />));
    expect(container.textContent).toContain("Run uses the network");
    expect($("[data-agent-secret-run-name]")).toBeNull();
    expect($("[data-agent-secret-never-sees]")).toBeNull();
    expect([...container.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
      "Allow once",
      "Always allow",
      "Deny",
    ]);
    await act(async () => button("Always allow").click());
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "always", []);
    // not from the shell
    await act(async () => root.render(<SecretRunCard run={{ ...plain, viaShell: true }} />));
    expect([...container.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
      "Allow once",
      "Deny",
    ]);
  });

  /** Decided 2026-12-17: the saved results row is shown, never approved, so it changes no button. */
  it("an online run that reads the chat's saved tool results keeps Always allow", async () => {
    const copy = (await import("@shared/vault-write-copy.json")).default;
    const run = {
      ...RUN,
      secrets: [],
      folders: [row(copy.savedResultsRow)],
      online: true,
      input: { code: "print(1)", online: true },
    };
    await act(async () => root.render(<SecretRunCard run={run} />));
    expect($("[data-saved-results]")?.textContent).toBe(copy.savedResultsText);
    expect([...container.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
      "Allow once",
      "Always allow",
      "Deny",
    ]);
  });

  /** Decided 2026-12-17: the temp folder row is shown, never approved, and opens no card of its
   *  own (a run with only that row keeps the buttons of a run with none). */
  it("an online run given the chat's temp folder keeps Always allow and says so in one row", async () => {
    const copy = (await import("@shared/vault-write-copy.json")).default;
    const run = {
      ...RUN,
      secrets: [],
      folders: [row(copy.chatTempRow)],
      online: true,
      input: { code: "print(1)", online: true },
    };
    await act(async () => root.render(<SecretRunCard run={run} />));
    expect($("[data-chat-temp]")?.textContent).toBe(copy.chatTempText);
    expect([...container.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
      "Allow once",
      "Always allow",
      "Deny",
    ]);
  });

  /** ADR 2026-12-04: a run that reads folders of the home folder. */
  describe("folders of the home folder", () => {
    const rows3 = [row("~/.aws"), row("~/.aws/sso/cache", "readWrite")];
    const buttons = () => [...container.querySelectorAll("button")].map((b) => b.textContent);

    it("shows one row per folder with its mode and the keys sentence", async () => {
      const run = { ...RUN, secrets: [], folders: rows3, online: false };
      await act(async () => root.render(<SecretRunCard run={run} />));
      const rows = [...container.querySelectorAll("[data-folder-grant]")].map((r) => [
        r.querySelector("code")?.textContent,
        r.querySelector("[data-folder-grant-mode]")?.textContent,
      ]);
      // a row that asked read-only is only shown; one that asked to write has the picker, on
      // Read and write because the folder is on the write list
      expect(rows).toEqual([
        ["~/.aws", "read-only"],
        ["~/.aws/sso/cache", undefined],
      ]);
      expect(
        [...container.querySelectorAll('[data-folder-mode-option][aria-checked="true"]')].map((b) =>
          b.getAttribute("data-folder-mode-option"),
        ),
      ).toEqual(["readWrite"]);
      expect($("[data-folder-grants-keys]")?.textContent).toBe(
        "The script can read every file in these folders, keys included; Writer can't hide them from its output.",
      );
      // no network: it says folders, not the network, and warns of no host
      expect(container.textContent).toContain("Run reads your folders");
      expect(container.textContent).not.toContain("Run uses the network");
      expect($("[data-agent-secret-run-warning]")).toBeNull();
    });

    it("says what is not allowed yet, what is hidden and which name was a link", async () => {
      const run = {
        ...RUN,
        secrets: [],
        online: false,
        folders: [
          row("~/real", "read", { declared: "~/alias" }),
          row("~/.aws", "read", { hidden: ["credentials"], loginTokens: ["cache"] }),
          row("~/plain", "read", { writePending: true, sockets: true }),
        ],
      };
      await act(async () => root.render(<SecretRunCard run={run} />));
      const rows = [...container.querySelectorAll("[data-folder-grant]")];
      expect(rows[0]!.textContent).toContain("~/alias→~/real");
      expect(rows[1]!.querySelector("[data-folder-hidden]")?.textContent).toBe(
        "credentials hidden: use a Writer secret",
      );
      expect(rows[1]!.querySelector("[data-folder-login-tokens]")?.textContent).toBe(
        "cache hidden (login tokens): grant it by its own path",
      );
      // asked read-only: no picker; "not allowed to write yet" is only for a card with no picker
      expect(rows[2]!.querySelector("[data-folder-mode-option]")).toBeNull();
      expect(rows[2]!.querySelector("[data-folder-sockets]")?.textContent).toBe(
        "unix sockets allowed",
      );
    });

    it("is allowed once or for this chat, never for the project, whatever the network", async () => {
      for (const online of [false, true]) {
        const run = { ...RUN, secrets: [], folders: rows3, online };
        await act(async () => root.render(<SecretRunCard run={run} />));
        // the chevron has no text: it is the dropdown that holds Allow for this chat
        expect(buttons().slice(2)).toEqual(["Allow once", "", "Deny"]);
        expect(container.textContent).not.toMatch(/always allow/i);
      }
      const run = { ...RUN, secrets: [], folders: rows3, online: false };
      await act(async () => root.render(<SecretRunCard run={run} />));
      await act(async () => button("Allow once").click());
      expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "once", []);
    });

    it("an online run with folders keeps the host warning, and shows no row for none", async () => {
      const run = { ...RUN, secrets: [], folders: [row("~/.kube")], online: true };
      await act(async () => root.render(<SecretRunCard run={run} />));
      expect($("[data-agent-secret-run-warning]")).not.toBeNull();
      await act(async () => root.render(<SecretRunCard run={{ ...run, folders: [] }} />));
      expect($("[data-folder-grants]")).toBeNull();
    });
  });

  it("offers no Always allow for a run that came by the shell", async () => {
    await act(async () => root.render(<SecretRunCard run={{ ...RUN, viaShell: true }} />));
    expect([...container.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
      "Allow once",
      "",
      "Deny",
    ]);
  });

  const chevron = () => container.querySelector<HTMLButtonElement>("[aria-haspopup=menu]")!;
  const menuItems = () =>
    [...document.querySelectorAll("[role=menuitem]")].map((b) => b.textContent);

  it("Allow for this chat is in the dropdown of Allow once, with no sentence on the agent's route", async () => {
    await mountRun();
    expect(menuItems()).toEqual([]);
    await act(async () => chevron().click());
    expect(menuItems()).toEqual(["Allow for this chat"]);
    expect(document.querySelector("[data-row-menu-note]")).toBeNull();
    await act(async () => (document.querySelector("[role=menuitem]") as HTMLElement).click());
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "for-chat", []);
    expect(menuItems()).toEqual([]);
  });

  it("says on the shell route, and only there, that the shell's programs can use the secrets", async () => {
    await act(async () => root.render(<SecretRunCard run={{ ...RUN, viaShell: true }} />));
    await act(async () => chevron().click());
    expect(document.querySelector("[data-row-menu-note]")?.textContent).toBe(
      "Programs the agent's shell starts in this chat can use these secrets too.",
    );
    // the note is the item's description for a screen reader
    const note = document.querySelector("[data-row-menu-note]")!;
    expect(document.querySelector("[role=menuitem]")?.getAttribute("aria-describedby")).toBe(
      note.id,
    );
    expect(note.id).not.toBe("");
  });

  it("the dropdown opens and closes from the keyboard, Escape closing it without denying", async () => {
    hoisted.answerRun.mockClear();
    await mountRun();
    await act(async () => chevron().click());
    const item = document.querySelector<HTMLElement>("[role=menuitem]")!;
    await act(async () => {
      item.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    expect(menuItems()).toEqual([]);
    expect(hoisted.answerRun).not.toHaveBeenCalled();
  });

  it("a run without secrets has no dropdown", async () => {
    const plain = { ...RUN, secrets: [], input: { code: "print(1)", online: true } };
    await act(async () => root.render(<SecretRunCard run={plain} />));
    expect(container.querySelector("[aria-haspopup=menu]")).toBeNull();
  });

  it("the allowance lines are the latest event, a covered run is a row under its call", () => {
    const ev = (e: unknown) => e as AgentEvent;
    let chat = createChat("c");
    chat = reduceEvent(
      chat,
      ev({
        type: "chat-secret-allowances",
        allowances: [{ id: "a1", secrets: ["A", "B"], folders: [] }],
      }),
    );
    expect(chat.secretAllowances).toEqual([{ id: "a1", secrets: ["A", "B"], folders: [] }]);
    chat = reduceEvent(
      chat,
      ev({
        type: "tool-call-started",
        toolCallId: "t1",
        messageId: "m1",
        tool: "run_python",
        parentToolCallId: null,
      }),
    );
    chat = reduceEvent(chat, ev({ type: "secret-run-covered", secrets: ["A", "B"] }));
    const block = chat.turns[chat.turns.length - 1]!.blocks.find((b) => b.id === "t1");
    expect(block).toMatchObject({ kind: "tool", secretsUsed: ["A", "B"] });
    chat = reduceEvent(chat, ev({ type: "chat-secret-allowances", allowances: [] }));
    expect(chat.secretAllowances).toEqual([]);
  });

  /** Review M3: the row goes under the call the route named; a call that is not in the transcript
   *  (or none named and none running) leaves a line of its own, not silence. */
  it("a covered run is attached to the call the route named, else a line says it was used", () => {
    const ev = (e: unknown) => e as AgentEvent;
    const start = (id: string) =>
      ev({
        type: "tool-call-started",
        toolCallId: id,
        messageId: "m1",
        tool: "run_python",
        parentToolCallId: null,
      });
    let chat = reduceEvent(createChat("c"), start("t1"));
    chat = reduceEvent(chat, start("t2"));
    chat = reduceEvent(chat, ev({ type: "secret-run-covered", secrets: ["A"], toolCallId: "t1" }));
    const blocks = chat.turns[chat.turns.length - 1]!.blocks;
    expect(blocks.find((b) => b.id === "t1")).toMatchObject({ secretsUsed: ["A"] });
    expect(blocks.find((b) => b.id === "t2")).not.toHaveProperty("secretsUsed");
    expect(chat.localNotice ?? null).toBeNull();
    // none named: the working run_python, not merely the newest tool of the turn
    let mixed = reduceEvent(createChat("c"), start("t1"));
    mixed = reduceEvent(
      mixed,
      ev({
        type: "tool-call-started",
        toolCallId: "t2",
        messageId: "m1",
        tool: "mcp__writer__search",
        parentToolCallId: null,
      }),
    );
    mixed = reduceEvent(mixed, ev({ type: "secret-run-covered", secrets: ["A"] }));
    const rows = mixed.turns[mixed.turns.length - 1]!.blocks;
    expect(rows.find((b) => b.id === "t1")).toMatchObject({ secretsUsed: ["A"] });
    expect(rows.find((b) => b.id === "t2")).not.toHaveProperty("secretsUsed");
    chat = reduceEvent(
      chat,
      ev({ type: "secret-run-covered", secrets: ["A", "B"], toolCallId: "gone" }),
    );
    expect(chat.localNotice).toBe("A, B used (allowed for this chat)");
    const bare = reduceEvent(createChat("c"), ev({ type: "secret-run-covered", secrets: ["A"] }));
    expect(bare.localNotice).toBe("A used (allowed for this chat)");
  });

  it("the line names the secrets and Stop revokes by id", async () => {
    await act(async () =>
      root.render(<ChatAllowanceLine allowance={{ id: "a1", secrets: ["A", "B"], folders: [] }} />),
    );
    expect($("[data-agent-chat-allowance]")?.textContent).toBe("A, B allowed for this chatStop");
    await act(async () => button("Stop").click());
    expect(hoisted.revoke).toHaveBeenCalledWith("a1");
  });

  it("a shell rule allowed for this chat is the same line, with the same Stop", async () => {
    await act(async () =>
      root.render(
        <ChatAllowanceLine
          allowance={{ id: "a2", secrets: [], folders: [], shell: "make build:*" }}
        />,
      ),
    );
    expect($("[data-agent-chat-allowance]")?.textContent).toBe(
      "make build:* allowed for this chatStop",
    );
    await act(async () => button("Stop").click());
    expect(hoisted.revoke).toHaveBeenCalledWith("a2");
  });

  it("a skill allowed for this chat is the same line, naming the skill, with the same Stop", async () => {
    await act(async () =>
      root.render(
        <ChatAllowanceLine
          allowance={{ id: "a3", secrets: ["JIRA_API_TOKEN"], folders: [], skill: "jira-api" }}
        />,
      ),
    );
    expect($("[data-agent-chat-allowance]")?.textContent).toBe(
      "jira-api: JIRA_API_TOKEN allowed for this chatStop",
    );
    await act(async () => button("Stop").click());
    expect(hoisted.revoke).toHaveBeenCalledWith("a3");
  });

  it("the line names the folders next to the secrets", async () => {
    await act(async () =>
      root.render(
        <ChatAllowanceLine
          allowance={{ id: "a1", secrets: ["A"], folders: [row("~/.aws/sso/cache", "readWrite")] }}
        />,
      ),
    );
    expect($("[data-agent-chat-allowance]")?.textContent).toBe(
      "A, ~/.aws/sso/cache (read and write) allowed for this chatStop",
    );
    await act(async () =>
      root.render(
        <ChatAllowanceLine allowance={{ id: "a2", secrets: [], folders: [row("~/.kube")] }} />,
      ),
    );
    expect($("[data-agent-chat-allowance]")?.textContent).toBe("~/.kube allowed for this chatStop");
  });

  it("shows a failed Stop inline", async () => {
    hoisted.revoke.mockResolvedValueOnce("This allowance is gone");
    await act(async () =>
      root.render(<ChatAllowanceLine allowance={{ id: "a1", secrets: ["A"], folders: [] }} />),
    );
    await act(async () => button("Stop").click());
    expect($("[data-agent-allowance-problem]")?.textContent).toBe("This allowance is gone");
  });

  it("shows a failed answer and stays open", async () => {
    hoisted.answerRun.mockResolvedValueOnce("Writer could not save the approval");
    await mountRun();
    await act(async () => button("Allow once").click());
    expect($("[data-agent-secret-problem]")?.textContent).toContain("could not save");
    expect($("[data-agent-secret-run]")).not.toBeNull();
  });

  it("is one transient view closed by its resolution, never part of the transcript", () => {
    const ev = (e: unknown) => e as AgentEvent;
    let chat = createChat("c");
    chat = reduceEvent(
      chat,
      ev({
        type: "secret-run-request",
        requestId: "run1",
        secrets: ["JIRA_TOKEN"],
        folders: [row("~/.aws")],
        online: false,
        input: { code: "print(1)" },
        viaShell: true,
      }),
    );
    expect(chat.secretRun).toEqual({
      requestId: "run1",
      secrets: ["JIRA_TOKEN"],
      folders: [row("~/.aws")],
      online: false,
      input: { code: "print(1)" },
      viaShell: true,
    });
    chat = reduceEvent(chat, ev({ type: "secret-resolved", requestId: "x", outcome: "denied" }));
    expect(chat.secretRun).not.toBeNull();
    chat = reduceEvent(
      chat,
      ev({ type: "secret-resolved", requestId: "run1", outcome: "approved" }),
    );
    expect(chat.secretRun).toBeNull();
    expect(JSON.stringify(chat.turns)).not.toContain("JIRA_TOKEN");
  });
});
