// @vitest-environment jsdom
// Secrets in the agent pane (ADR 2026-12-02): the request card, the approval card that names the
// secrets, and the reducer that keeps a request out of the transcript. A sentinel stands for the
// value typed in the card.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const hoisted = vi.hoisted(() => ({
  answerSecret: vi.fn(async (_id: string, _a: string, _v?: string): Promise<string | null> => null),
  decide: vi.fn(async (..._a: unknown[]) => {}),
  answerRun: vi.fn(async (_id: string, _a: string): Promise<string | null> => null),
}));
vi.mock("@features/agent/web/hooks/agent-api", () => ({
  answerAgentSecret: (id: string, a: string, v?: string) => hoisted.answerSecret(id, a, v),
  answerAgentSecretRun: (id: string, a: string) => hoisted.answerRun(id, a),
  decideAgentPermission: (...a: unknown[]) => hoisted.decide(...a),
}));

import { PermissionCard } from "@features/agent/web/components/permission-card";
import { NEVER_SEES, SecretCard } from "@features/agent/web/components/secret-card";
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
async function type(el: HTMLInputElement, value: string) {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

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
    expect(container.textContent).toContain("Stored in your system keychain");
    const field = $("input")! as HTMLInputElement;
    expect(field.type).toBe("password");
    expect(button("Save")).toBeDefined();
    expect(button("Not now")).toBeDefined();
    expect(container.textContent).not.toContain("Grant");
  });

  it("sends the value to the store through the answer and clears it, echoing nothing", async () => {
    await mount();
    const field = $("input") as HTMLInputElement;
    await type(field, SENTINEL);
    await act(async () => button("Save").click());
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "save", SENTINEL);
    expect(field.value).toBe("");
    expect(container.innerHTML).not.toContain(SENTINEL);
  });

  it("needs a value to save, and Not now sends none", async () => {
    await mount();
    await act(async () => button("Save").click());
    expect(hoisted.answerSecret).not.toHaveBeenCalled();
    expect($("[data-agent-secret-problem]")).not.toBeNull();
    await act(async () => button("Not now").click());
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "not-now", undefined);
  });

  it("offers to grant or replace a secret that already exists", async () => {
    await mount({ ...REQUEST, exists: true });
    expect(button("Replace")).toBeDefined();
    await act(async () => button("Grant").click());
    expect(hoisted.answerSecret).toHaveBeenCalledWith("r1", "grant", undefined);
  });

  it("shows a failed save and stays open", async () => {
    hoisted.answerSecret.mockResolvedValueOnce("Writer could not read its secrets");
    await mount();
    await type($("input") as HTMLInputElement, SENTINEL);
    await act(async () => button("Save").click());
    expect($("[data-agent-secret-problem]")?.textContent).toContain("could not read");
    expect($("[data-agent-secret]")).not.toBeNull();
    expect(container.innerHTML).not.toContain(SENTINEL);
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
  const RUN = { requestId: "run1", secrets: ["JIRA_TOKEN", "OTHER_TOKEN"], input: INPUT };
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

  it("answers once, always or deny, and Escape denies", async () => {
    await mountRun();
    await act(async () => button("Allow once").click());
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "once");
    await act(async () => button("Always allow").click());
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "always");
    await act(async () => button("Deny").click());
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "deny");
    await act(async () => {
      $("[data-agent-secret-run]")!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
      );
    });
    expect(hoisted.answerRun).toHaveBeenLastCalledWith("run1", "deny");
  });

  it("shows a failed answer and stays open", async () => {
    hoisted.answerRun.mockResolvedValueOnce("Writer could not save the approval");
    await mountRun();
    await act(async () => button("Always allow").click());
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
      }),
    );
    expect(chat.secretRun).toEqual({
      requestId: "run1",
      secrets: ["JIRA_TOKEN"],
      input: { code: "print(1)" },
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
