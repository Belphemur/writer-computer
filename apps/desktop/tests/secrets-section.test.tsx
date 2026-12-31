// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../src/lib/tauri", () => ({ confirmAction: vi.fn(async () => true) }));

import { SecretsSection } from "../src/components/settings-panel/secrets-section";
import { confirmAction } from "../src/lib/tauri";
import { secretStoreLabelForPlatform } from "../src/lib/platform-labels";
import { detectPlatform } from "../src/lib/platform";
import { setSecretsClient, useSecretsStore } from "../src/stores/secrets-store";
import type { SecretsClient } from "../src/lib/secrets-client";
import { workspaceListeners } from "../src/lib/features/workspace-events";
import { SecretStorage } from "../features/obsidian-host/web/host/api/secret-storage";
import { SecretComponent } from "../features/obsidian-host/web/host/api/ui";
import { installDomHelpers } from "../features/obsidian-host/web/host/api/dom";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const VALUE = "synthetic-value-12345";
let store: Map<string, string>;
let access: Map<string, string[]>;
let failList: string | null;
/** The ids the page asked the secret-entry window to open for, and what the window "stored". */
let opened: string[];
let transfers: string[];
let scope: Map<string, string[]>;
let widened: string[];
let doneCb: (() => void) | null;
const CONSUMERS = [
  { id: "plugins", label: "Plugins" },
  { id: "agent", label: "Agent" },
];

/** The Rust store's rules, faked: a new secret added by hand has no consumer, a replaced one keeps
 *  its grants, one nobody gave an entry (the plugin default) has Plugins. */
function fakeClient(): SecretsClient {
  return {
    listIds: async () => [...store.keys()].sort(),
    listEntries: async () => {
      if (failList) throw new Error(failList);
      return {
        entries: [...store.keys()].sort().map((id) => ({
          id,
          consumers: access.get(id) ?? ["plugins"],
          agentProjects: scope.get(id) ?? null,
        })),
        consumers: CONSUMERS,
      };
    },
    openEntry: async (id: string) => {
      opened.push(id);
    },
    openExport: async () => {
      transfers.push("export");
    },
    openImport: async () => {
      transfers.push("import");
    },
    widenAgent: async (id: string) => {
      widened.push(id);
      scope.delete(id);
    },
    onEntryDone: async (cb: () => void) => {
      doneCb = cb;
      return () => {
        doneCb = null;
      };
    },
    delete: async (id: string) => {
      store.delete(id);
      access.delete(id);
    },
    setAccess: async (id: string, consumer: string, on: boolean) => {
      const next = (access.get(id) ?? ["plugins"]).filter((c) => c !== consumer);
      if (on) next.push(consumer);
      access.set(id, next);
    },
    approvals: async () => [],
    revokeApproval: async () => {},
  };
}
let container: HTMLElement;
let root: Root;

beforeEach(() => {
  installDomHelpers(window);
  store = new Map([["alpha-key", VALUE]]);
  access = new Map();
  failList = null;
  opened = [];
  transfers = [];
  scope = new Map();
  widened = [];
  doneCb = null;
  setSecretsClient(fakeClient());
  useSecretsStore.setState({
    ids: [],
    entries: [],
    consumers: [],
    status: "idle",
    error: null,
    actionError: null,
    busy: false,
  });
  const confirm = vi.mocked(confirmAction);
  confirm.mockResolvedValue(true);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

async function mount() {
  await act(async () => root.render(<SecretsSection />));
}
/** What the secret-entry window does in Rust (`Entries::submit`): stores the value; a new secret
 *  starts with every consumer off. The page is told only that something was stored. */
async function typedInTheWindow(id: string, value: string) {
  if (!store.has(id)) access.set(id, []);
  store.set(id, value);
  await act(async () => {
    await useSecretsStore.getState().entered();
  });
}
async function type(el: HTMLInputElement, value: string) {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}
const button = (label: string) =>
  [...container.querySelectorAll("button")].find(
    (b) => b.textContent === label || b.getAttribute("aria-label") === label,
  )!;

describe("Settings > Secrets", () => {
  it("lists names, never the value, and has no reveal or copy control", async () => {
    await mount();
    expect(container.querySelector('[data-secret="alpha-key"]')).not.toBeNull();
    expect(container.innerHTML).not.toContain(VALUE);
    expect(container.textContent).not.toMatch(/reveal|show value|copy/i);
    // no value is typed on this page: the value goes in the secret-entry window
    expect(container.querySelectorAll('input[type="password"]').length).toBe(0);
  });

  it("says where secrets live, and offers one toggle per live consumer", async () => {
    await mount();
    expect(container.querySelector("[data-secrets-keychain]")?.textContent).toMatch(
      /^Stored in your system/,
    );
    const toggles = [...container.querySelectorAll("[data-secret-consumer]")].map(
      (el) => el.textContent,
    );
    expect(toggles).toEqual(["Plugins", "Agent"]);
  });

  it("a hand-added secret starts with every consumer off and a toggle applies at once", async () => {
    await mount();
    await typedInTheWindow("NEW_TOKEN", "value-12345678");
    const box = (id: string, consumer: string) =>
      container.querySelector<HTMLInputElement>(
        `[data-secret="${id}"] [data-secret-consumer="${consumer}"] input`,
      )!;
    expect(box("NEW_TOKEN", "plugins").checked).toBe(false);
    expect(box("NEW_TOKEN", "agent").checked).toBe(false);
    // the existing one keeps Plugins
    expect(box("alpha-key", "plugins").checked).toBe(true);
    await act(async () => box("NEW_TOKEN", "agent").click());
    expect(access.get("NEW_TOKEN")).toEqual(["agent"]);
    expect(box("NEW_TOKEN", "agent").checked).toBe(true);
    await act(async () => box("NEW_TOKEN", "agent").click());
    expect(box("NEW_TOKEN", "agent").checked).toBe(false);
  });

  it("shows an empty state", async () => {
    store.clear();
    await mount();
    expect(container.querySelector("[data-secrets-empty]")).not.toBeNull();
  });

  it("shows a keychain error with a retry that recovers", async () => {
    failList = "keychain locked";
    await mount();
    const notice = container.querySelector("[data-secrets-error]")?.textContent ?? "";
    expect(notice).toContain("keychain locked");
    expect(notice).toContain(`couldn't read the ${secretStoreLabelForPlatform(detectPlatform())}`);
    expect(notice).toContain("run without them");
    failList = null;
    await act(async () => button("Retry").click());
    expect(container.querySelector("[data-secrets-error]")).toBeNull();
    expect(container.querySelector('[data-secret="alpha-key"]')).not.toBeNull();
  });

  it("adds a secret by name: the value is typed in the entry window, never on this page", async () => {
    await mount();
    const name = container.querySelector<HTMLInputElement>('input[aria-label="Secret name"]')!;
    expect(container.querySelector('input[aria-label="Secret value"]')).toBeNull();
    await type(name, "Bad Name");
    await act(async () => button("Enter value…").click());
    expect(container.textContent).toContain("lowercase letters, digits and dashes");
    expect(opened).toEqual([]);
    // an environment-variable name is accepted too: the shape an agent secret needs
    await type(name, "JIRA_TOKEN");
    await act(async () => button("Enter value…").click());
    await type(name, "beta-2");
    await act(async () => button("Enter value…").click());
    expect(opened).toEqual(["JIRA_TOKEN", "beta-2"]);
    expect(name.value).toBe("");
    expect(container.querySelectorAll('input[type="password"]').length).toBe(0);
    // the window stored one: the list reads again, and the page was told no value
    await typedInTheWindow("beta-2", "v1");
    expect(container.querySelector('[data-secret="beta-2"]')).not.toBeNull();
    expect(container.innerHTML).not.toContain(">v1<");
  });

  it("reads the list again when the entry window says a value was stored", async () => {
    await mount();
    expect(doneCb).not.toBeNull();
    store.set("gamma", "g1");
    access.set("gamma", []);
    await act(async () => {
      doneCb!();
    });
    await vi.waitFor(() => expect(container.querySelector('[data-secret="gamma"]')).not.toBeNull());
  });

  it("replaces a value in the entry window and shows no field for it", async () => {
    await mount();
    await act(async () => button("Replace value of alpha-key").click());
    expect(opened).toEqual(["alpha-key"]);
    expect(container.querySelector('input[type="password"]')).toBeNull();
    await typedInTheWindow("alpha-key", "rotated");
    expect(store.get("alpha-key")).toBe("rotated");
    expect(container.innerHTML).not.toContain("rotated");
  });

  it("opens the entry window to export and to import, and asks for nothing here", async () => {
    await mount();
    await act(async () => button("Export…").click());
    await act(async () => button("Import…").click());
    expect(transfers).toEqual(["export", "import"]);
    expect(container.querySelectorAll('input[type="password"], input[type="file"]')).toHaveLength(
      0,
    );
  });

  it("has nothing to export without a secret, and can still import", async () => {
    store.clear();
    await mount();
    expect((button("Export…") as HTMLButtonElement).disabled).toBe(true);
    expect((button("Import…") as HTMLButtonElement).disabled).toBe(false);
  });

  it("deletes only after confirmation", async () => {
    await mount();
    vi.mocked(confirmAction).mockResolvedValueOnce(false);
    await act(async () => button("Delete alpha-key").click());
    expect(store.has("alpha-key")).toBe(true);
    await act(async () => button("Delete alpha-key").click());
    expect(store.has("alpha-key")).toBe(false);
    expect(container.querySelector("[data-secrets-empty]")).not.toBeNull();
  });

  it("shows a window that could not open and keeps the list", async () => {
    setSecretsClient({
      ...fakeClient(),
      openEntry: async () => {
        throw new Error("IO error: denied");
      },
    });
    await mount();
    await act(async () => button("Replace value of alpha-key").click());
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("denied");
    expect(container.querySelector('[data-secret="alpha-key"]')).not.toBeNull();
  });

  /** ADR 2026-12-02, addendum 3, point 7. */
  it("shows a secret the agent may use in some projects only, and widens it", async () => {
    access.set("alpha-key", ["agent"]);
    scope.set("alpha-key", ["/vault/Work"]);
    await mount();
    const row = container.querySelector('[data-secret="alpha-key"]')!;
    expect(row.querySelector("[data-secret-agent-scope]")?.textContent).toBe("(Work only)");
    expect(row.querySelector("[data-secret-agent-scope]")?.getAttribute("title")).toBe("Work");
    await act(async () => button("Let the agent use alpha-key in every project").click());
    expect(widened).toEqual(["alpha-key"]);
    expect(container.querySelector("[data-secret-agent-scope]")).toBeNull();
    expect(container.textContent).not.toContain("All projects");
  });

  it("says how many projects when the agent has more than one, and not when it is off", async () => {
    access.set("alpha-key", ["agent"]);
    scope.set("alpha-key", ["/vault/Work", "/vault/Home"]);
    await mount();
    expect(container.querySelector("[data-secret-agent-scope]")?.textContent).toBe(
      "(2 projects only)",
    );
    // a secret the agent may not use shows no scope, even if a stale one came with it
    access.set("alpha-key", []);
    await act(async () => {
      await useSecretsStore.getState().refresh();
    });
    expect(container.querySelector("[data-secret-agent-scope]")).toBeNull();
  });
});

describe("one store for the section and plugins' SecretComponent", () => {
  it("a secret saved in Settings reaches a running plugin's storage only while granted to Plugins, and back", async () => {
    const storage = new SecretStorage();
    // What Rust answers the plugin host: only what is granted to Plugins.
    const granted = () =>
      Object.fromEntries(
        [...store.entries()].filter(([id]) => (access.get(id) ?? ["plugins"]).includes("plugins")),
      );
    storage.hydrate({
      secretsLoad: async () => granted(),
      secretSet: async () => {},
      secretDelete: async () => {},
    });
    await vi.waitFor(() => expect(storage.getSecret("alpha-key")).toBe(VALUE));
    // What the Obsidian host feature registers: it reads its grants from Rust again; the store
    // decides nothing about who may see a value.
    const off = workspaceListeners.add("t.secrets", {
      owner: "t",
      id: "t.secrets",
      onSecretsChanged: () => storage.reconcile(),
    });
    try {
      // added by hand: granted to no consumer, so a plugin does not get the value
      await typedInTheWindow("gamma", "g1");
      expect(storage.getSecret("gamma")).toBeNull();
      // turned on for Plugins, the plugin host reads it again
      await useSecretsStore.getState().setAccess("gamma", "plugins", true);
      expect(access.get("gamma")).toEqual(["plugins"]);
      expect(storage.getSecret("gamma")).toBe("g1");
      await typedInTheWindow("alpha-key", "rotated");
      expect(storage.getSecret("alpha-key")).toBe("rotated");
      await useSecretsStore.getState().remove("alpha-key");
      expect(storage.getSecret("alpha-key")).toBeNull();
    } finally {
      off();
    }
  });

  it("SecretComponent picks from listSecrets, creates through setSecret, and returns only the name", () => {
    const storage = new SecretStorage();
    storage.setSecret("from-settings", VALUE);
    const host = document.createElement("div");
    const picked: string[] = [];
    const c = new SecretComponent({ secretStorage: storage } as never, host).onChange(
      (n) => void picked.push(n),
    );
    const options = () => [...host.querySelectorAll("option")].map((o) => o.textContent);
    expect(options()).toEqual(["Select secret…", "from-settings", "Create new secret…"]);
    expect(host.innerHTML).not.toContain(VALUE);

    c.selectEl.value = "from-settings";
    c.selectEl.dispatchEvent(new Event("change"));
    expect(picked).toEqual(["from-settings"]);
    expect(c.getValue()).toBe("from-settings");

    c.selectEl.value = "\u0000create";
    c.selectEl.dispatchEvent(new Event("change"));
    const [name, pw] = host.querySelectorAll<HTMLInputElement>(".secret-component-form input");
    expect(pw.type).toBe("password");
    name.value = "Bad";
    pw.value = "v";
    host.querySelector<HTMLButtonElement>(".secret-component-form .mod-cta")!.click();
    expect(storage.getSecret("Bad")).toBeNull();
    name.value = "new-one";
    host.querySelector<HTMLButtonElement>(".secret-component-form .mod-cta")!.click();
    expect(storage.getSecret("new-one")).toBe("v");
    expect(picked).toEqual(["from-settings", "new-one"]);
    expect(host.querySelector(".secret-component-form")).toBeNull();
    expect(options()).toContain("new-one");
  });
});
