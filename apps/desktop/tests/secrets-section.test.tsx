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
        })),
        consumers: CONSUMERS,
      };
    },
    set: async (id: string, v: string) => {
      if (!store.has(id)) access.set(id, []);
      store.set(id, v);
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
    expect(container.querySelectorAll('input[type="password"]').length).toBe(1);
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
    await act(async () => {
      await useSecretsStore.getState().save("NEW_TOKEN", "value-12345678");
    });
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

  it("adds a secret write-only, validates the name, and clears the value field", async () => {
    await mount();
    const [name, value] = [
      container.querySelector<HTMLInputElement>('input[aria-label="Secret name"]')!,
      container.querySelector<HTMLInputElement>('input[aria-label="Secret value"]')!,
    ];
    await type(name, "Bad Name");
    await type(value, "v1");
    await act(async () => button("Add").click());
    expect(container.textContent).toContain("lowercase letters, digits and dashes");
    expect(store.has("Bad Name")).toBe(false);
    // an environment-variable name is accepted too: the shape an agent secret needs
    await type(name, "JIRA_TOKEN");
    await act(async () => button("Add").click());
    expect(store.get("JIRA_TOKEN")).toBe("v1");
    await type(value, "v1");

    await type(name, "beta-2");
    await act(async () => button("Add").click());
    expect(store.get("beta-2")).toBe("v1");
    expect(container.querySelector('[data-secret="beta-2"]')).not.toBeNull();
    expect(
      container.querySelector<HTMLInputElement>('input[aria-label="Secret value"]')!.value,
    ).toBe("");
    expect(container.innerHTML).not.toContain(">v1<");
  });

  it("replaces a value without showing the old one", async () => {
    await mount();
    await act(async () => button("Replace value of alpha-key").click());
    const field = container.querySelector<HTMLInputElement>(
      'input[aria-label="New value for alpha-key"]',
    )!;
    expect(field.value).toBe("");
    await type(field, "rotated");
    await act(async () => button("Save").click());
    expect(store.get("alpha-key")).toBe("rotated");
    expect(container.querySelector('input[aria-label="New value for alpha-key"]')).toBeNull();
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

  it("shows a failed write and keeps the list", async () => {
    setSecretsClient({
      ...fakeClient(),
      set: async () => {
        throw new Error("IO error: denied");
      },
    });
    await mount();
    await act(async () => button("Replace value of alpha-key").click());
    await type(
      container.querySelector<HTMLInputElement>('input[aria-label="New value for alpha-key"]')!,
      "x",
    );
    await act(async () => button("Save").click());
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("denied");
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
      await useSecretsStore.getState().save("gamma", "g1");
      expect(storage.getSecret("gamma")).toBeNull();
      // turned on for Plugins, the plugin host reads it again
      await useSecretsStore.getState().setAccess("gamma", "plugins", true);
      expect(access.get("gamma")).toEqual(["plugins"]);
      expect(storage.getSecret("gamma")).toBe("g1");
      await useSecretsStore.getState().save("alpha-key", "rotated");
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
