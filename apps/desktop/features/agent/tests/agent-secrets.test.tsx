// @vitest-environment jsdom
// Secrets in the agent pane (ADR 2026-12-02): the request card, the approval card that names the
// secrets, and the reducer that keeps a request out of the transcript. A sentinel stands for the
// value typed in the card.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const hoisted = vi.hoisted(() => ({
  answerSecret: vi.fn(async (_id: string, _a: string): Promise<string | null> => null),
  openEntry: vi.fn(async (_id: string): Promise<string | null> => null),
  decide: vi.fn(async (..._a: unknown[]) => {}),
  answerRun: vi.fn(async (_id: string, _a: string): Promise<string | null> => null),
}));
vi.mock("@features/agent/web/hooks/agent-api", () => ({
  answerAgentSecret: (id: string, a: string) => hoisted.answerSecret(id, a),
  openAgentSecretEntry: (id: string) => hoisted.openEntry(id),
  answerAgentSecretRun: (id: string, a: string) => hoisted.answerRun(id, a),
  decideAgentPermission: (...a: unknown[]) => hoisted.decide(...a),
}));

import { PermissionCard } from "@features/agent/web/components/permission-card";
import {
  NEVER_SEES,
  SecretCard,
  TRUST_THE_SCRIPTS,
  WRITTEN_BY_AGENT,
} from "@features/agent/web/components/secret-card";
import { SecretRunCard } from "@features/agent/web/components/secret-run-card";
import { createChat, reduceEvent } from "@features/agent/web/lib/reduce";
import { permissionChoices } from "@features/agent/web/lib/tool-kinds";
import type { AgentEvent, PermissionSuggestion } from "@features/agent/web/lib/events";
import type { PermissionView, SecretRequestView } from "@features/agent/web/lib/transcript";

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
const REQUEST: SecretRequestView = {
  requestId: "r1",
  name: "JIRA_TOKEN",
  reason: "to update the sprint",
  hint: "Atlassian > Account settings",
  exists: false,
};

describe("the request card", () => {
  const mount = (r: SecretRequestView = REQUEST) =>
    act(async () => root.render(<SecretCard request={r} />));

  it("names the secret, labels the agent's words and says the agent never sees the value", async () => {
    await mount();
    expect($("[data-agent-secret-name]")?.textContent).toBe("JIRA_TOKEN");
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
    expect(button("Save")).toBeDefined();
    expect(button("Not now")).toBeDefined();
    expect(container.textContent).not.toContain("Grant");
  });

  /** ADR 2026-12-02, addendum 3, point 4: the card only says what is asked. The value is typed in
   *  the secret-entry window, so the card has no field at all. */
  it("has no value field: Save opens the entry window, and no value passes through the card", async () => {
    await mount();
    expect(container.querySelector("input")).toBeNull();
    expect(container.querySelector("textarea")).toBeNull();
    await act(async () => button("Save").click());
    expect(hoisted.openEntry).toHaveBeenCalledWith("r1");
    expect(hoisted.answerSecret).not.toHaveBeenCalled();
    expect(container.innerHTML).not.toContain(SENTINEL);
  });

  it("Not now answers without a value", async () => {
    await mount();
    await act(async () => button("Not now").click());
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "not-now");
  });

  it("offers to grant or replace a secret that already exists", async () => {
    await mount({ ...REQUEST, exists: true });
    expect(button("Replace")).toBeDefined();
    await act(async () => button("Grant").click());
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "grant");
    await act(async () => button("Replace").click());
    expect(hoisted.openEntry).toHaveBeenCalledWith("r1");
  });

  it("has Don't ask again in this chat, which answers mute", async () => {
    await mount();
    await act(async () => button("Don't ask again in this chat").click());
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "mute");
  });

  it("Escape is Not now", async () => {
    await mount();
    await act(async () => {
      $("[data-agent-secret]")!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
      );
    });
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "not-now");
  });

  it("shows a failed answer and stays open", async () => {
    hoisted.openEntry.mockResolvedValueOnce("Writer could not open the window");
    await mount();
    await act(async () => button("Save").click());
    expect($("[data-agent-secret-problem]")?.textContent).toContain("could not open");
    expect($("[data-agent-secret]")).not.toBeNull();
  });

  /** Point 3: the agent's reason and hint are plain text, URLs are not links and their domain is
   *  bold, and both warnings are there. */
  it("shows the agent's words as plain text: no links, no markdown, the domain of a URL in bold", async () => {
    await mount({
      ...REQUEST,
      reason:
        "Open [your account](https://evil.example.com/login) and **paste** it. See <a href='https://x.test'>x</a>",
      hint: "Get it at https://id.atlassian.com/manage/api-tokens, or www.example.org.",
    });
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

describe("the approval card of a secret-taking tool that names no secret", () => {
  const suggestions: PermissionSuggestion[] = [{ type: "writerApproval", behavior: "allow" }];
  const REQ: PermissionView = {
    requestId: "p1",
    toolCallId: "t1",
    tool: "mcp__writer__run_python_online",
    displayName: "run_python_online",
    input: { code: "print(1)" },
    description: null,
    decisionReason: null,
    suggestions,
  };

  it("keeps its card and offers Always allow in this project, and nothing wider", async () => {
    expect(permissionChoices(suggestions)).toEqual([
      { persist: "project", label: "In this project", rule: null },
    ]);
    await act(async () => root.render(<PermissionCard request={REQ} more={0} />));
    expect($("[data-agent-permission-secrets]")).toBeNull();
    await act(async () => button("Always allow").click());
    expect(hoisted.decide).toHaveBeenCalledWith("p1", "allow", "project", undefined, undefined);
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
    input: INPUT,
    viaShell: false,
  };
  const mountRun = () => act(async () => root.render(<SecretRunCard run={RUN} />));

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
    expect(labels).toEqual(["Allow once", "Deny"]);
    expect(container.textContent).not.toMatch(/always allow/i);
    expect($("[data-agent-secret-run-skill]")?.textContent).toBe(
      "To allow this every time, make it a skill.",
    );
  });

  it("answers once or deny, and Escape denies", async () => {
    await mountRun();
    await act(async () => button("Allow once").click());
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "once");
    await act(async () => button("Deny").click());
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "deny");
    await act(async () => {
      $("[data-agent-secret-run]")!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
      );
    });
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "deny");
  });

  it("offers no Always allow for a run that came by the shell", async () => {
    await act(async () => root.render(<SecretRunCard run={{ ...RUN, viaShell: true }} />));
    expect([...container.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
      "Allow once",
      "Deny",
    ]);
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
        input: { code: "print(1)" },
        viaShell: true,
      }),
    );
    expect(chat.secretRun).toEqual({
      requestId: "run1",
      secrets: ["JIRA_TOKEN"],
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
