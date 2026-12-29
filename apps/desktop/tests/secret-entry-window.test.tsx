// @vitest-environment jsdom
// The separate secret-entry window (ADR 2026-12-02, addendum 3, point 4): a small Writer page of its
// own that never loads the plugin host, where a secret's value is typed. These tests pin its entry
// point and import graph, what it shows, that a value goes only to `submit`, and where else in
// the app a password field may be.
import { readFileSync } from "node:fs";
import { relative, resolve } from "node:path";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));

import codes from "@shared/secret-errors.json";
import { SecretEntry } from "../src/secret-entry/secret-entry";
import { tauriEntryClient, type EntryClient, type EntryInfo } from "../src/secret-entry/client";
import { NEVER_SEES } from "../src/lib/secret-copy";
import { importsOf, resolveSpec, sourceFiles, staticGraph, DESKTOP } from "./helpers/import-graph";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const ENTRY = resolve(DESKTOP, "src/secret-entry/main.tsx");
const rel = (f: string) => relative(DESKTOP, f);

describe("the window's entry point", () => {
  it("is its own page, secret-entry.html, that loads only src/secret-entry/main.tsx", () => {
    const html = readFileSync(resolve(DESKTOP, "secret-entry.html"), "utf8");
    expect([...html.matchAll(/<script[^>]*src="([^"]+)"/g)].map((m) => m[1])).toEqual([
      "/src/secret-entry/main.tsx",
    ]);
    // the app's own page is another file, and the build has both as inputs
    expect(readFileSync(resolve(DESKTOP, "index.html"), "utf8")).toContain("/src/main.tsx");
    const config = readFileSync(resolve(DESKTOP, "vite.config.ts"), "utf8");
    expect(config).toContain("secret-entry.html");
    expect(config).toContain("index.html");
  });

  it("matches the page Rust opens and the label its capability names", () => {
    const rust = readFileSync(resolve(DESKTOP, "src-tauri/src/secret_entry.rs"), "utf8");
    expect(rust).toContain('pub const PAGE: &str = "secret-entry.html";');
    expect(rust).toContain('pub const LABEL_PREFIX: &str = "secret-entry-";');
    const cap = JSON.parse(
      readFileSync(resolve(DESKTOP, "src-tauri/capabilities/secret-entry.json"), "utf8"),
    ) as { windows: string[]; permissions: string[] };
    expect(cap.windows).toEqual(["secret-entry-*"]);
    // the commands the page calls are exactly the ones its capability grants
    const client = readFileSync(resolve(DESKTOP, "src/secret-entry/client.ts"), "utf8");
    const called = [...client.matchAll(/plugin:secret-entry\|(\w+)/g)]
      .map((m) => m[1]!)
      .sort((a, b) => a.localeCompare(b));
    // plus the clipboard clear after a paste, its one clipboard permission
    expect(client).toContain("plugin:clipboard-manager|clear");
    expect(client.match(/plugin:clipboard-manager\|(\w+)/g)).toEqual([
      "plugin:clipboard-manager|clear",
    ]);
    expect(
      [...called.map((c) => `secret-entry:allow-${c}`), "clipboard-manager:allow-clear"].sort(
        (a, b) => a.localeCompare(b),
      ),
    ).toEqual([...cap.permissions].sort((a, b) => a.localeCompare(b)));
  });

  /** The plugin host runs community code in the main webview; this window is where a value is
   *  typed so that code cannot read the field or hook the call. So nothing of it may be loaded
   *  here, by a static import or a dynamic one. */
  it("never imports the plugin host, the Obsidian shim or any feature, statically or lazily", () => {
    const graph = staticGraph(ENTRY);
    const files = [...graph].map(rel);
    expect(files.length).toBeGreaterThan(3);
    for (const f of files) {
      expect(f, f).not.toMatch(/obsidian-host|community-plugins|plugin-host|^features\//);
      expect(f.startsWith("src/secret-entry/") || f.startsWith("src/lib/"), f).toBe(true);
    }
    // not even a lazy import, and not a package that carries a host
    for (const file of graph) {
      for (const i of importsOf(file)) {
        expect(i.spec, `${rel(file)} imports ${i.spec}`).not.toMatch(
          /obsidian|plugin-host|community-plugin|@features\//,
        );
        if (i.dynamic) expect(resolveSpec(file, i.spec), rel(file)).toBeNull();
      }
    }
    // what it does load is small: React, the window's own files and the shared rules
    expect(files).toEqual(
      expect.arrayContaining([
        "src/secret-entry/main.tsx",
        "src/secret-entry/secret-entry.tsx",
        "src/secret-entry/client.ts",
        "src/lib/secret-copy.ts",
        "src/lib/secrets-client.ts",
      ]),
    );
  });

  it("is the only place in the app that Writer itself types a secret's value, and the other password fields are known", () => {
    const withPassword = [
      ...sourceFiles(resolve(DESKTOP, "src"), (n) => n.endsWith(".tsx")),
      ...sourceFiles(resolve(DESKTOP, "features"), (n) => n.endsWith(".tsx")),
    ]
      .filter(
        (f) => !f.includes("/tests/") && /type=["']password["']/.test(readFileSync(f, "utf8")),
      )
      .map(rel)
      .sort((a, b) => a.localeCompare(b));
    expect(withPassword).toEqual(
      [
        // the window itself
        "src/secret-entry/secret-entry.tsx",
        // the server setup's gateway login: a one-shot control credential sent straight to the
        // host and cleared, never stored on the desktop and never a vault/plugin secret
        "features/server/web/components/gateway-step.tsx",
        // the Claude token of a server, pasted when no login can run here: sent once, cleared
        "features/server/web/components/setup-dialog.tsx",
      ].sort((a, b) => a.localeCompare(b)),
    );
  });
});

const INFO: EntryInfo = {
  name: "JIRA_TOKEN",
  suggested: null,
  hasPrefill: false,
  agent: true,
  folder: "Work",
  feature: null,
  server: null,
  serverAddress: null,
  replaces: false,
};
const VALUE = "sentinel-Zq93-VALUE";

describe("the window", () => {
  let container: HTMLElement;
  let root: Root;
  let calls: {
    info: number;
    submit: [string | null, string | null][];
    cancel: number;
    cleared: number;
  };
  let client: EntryClient;
  const $ = (sel: string) => container.querySelector<HTMLElement>(sel);
  const button = (label: string) =>
    [...container.querySelectorAll("button")].find((b) => b.textContent === label)!;
  async function type(el: HTMLInputElement, value: string) {
    await act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      set.call(el, value);
      el.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }
  const mount = async (info: EntryInfo = INFO, over: Partial<EntryClient> = {}) => {
    client = {
      info: async () => {
        calls.info += 1;
        return info;
      },
      submit: async (n, v) => {
        calls.submit.push([n, v]);
      },
      cancel: async () => {
        calls.cancel += 1;
      },
      clearClipboard: async () => {
        calls.cleared += 1;
      },
      ...over,
    };
    await act(async () => root.render(<SecretEntry client={client} />));
    await act(async () => {});
  };
  beforeEach(() => {
    calls = { info: 0, submit: [], cancel: 0, cleared: 0 };
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  it("shows what is asked, the promise and where the value goes, with one password field", async () => {
    await mount();
    expect($("[data-entry-name]")?.textContent).toBe("JIRA_TOKEN");
    expect(container.querySelector("h1")?.textContent).toBe("Add JIRA_TOKEN");
    expect($("[data-entry-never-sees]")?.textContent).toBe(NEVER_SEES);
    expect($("[data-entry-where]")?.textContent).toContain('granted to the agent in "Work" only');
    expect(container.querySelectorAll("input")).toHaveLength(1);
    expect(container.querySelector<HTMLInputElement>("input")!.type).toBe("password");
    expect(button("Save")).toBeDefined();
    expect(calls.info).toBe(1);
  });

  it("says Replace for a secret that exists and a settings entry says nothing of the agent", async () => {
    await mount({ ...INFO, agent: false, folder: null, replaces: true });
    expect(container.querySelector("h1")?.textContent).toBe("Replace JIRA_TOKEN");
    expect(button("Replace")).toBeDefined();
    expect($("[data-entry-where]")?.textContent).not.toContain("agent");
  });

  it("names the server the value goes to, never this computer's keychain", async () => {
    await mount({ ...INFO, folder: null, server: "Studio", serverAddress: "studio:8443" });
    const where = $("[data-entry-where]")?.textContent;
    expect(where).toContain("Stored on Studio (studio:8443), for its agent");
    expect(where).not.toContain("keychain");
  });

  it("says that a value sent to a server may have been saved, and only then", async () => {
    const submit = () => Promise.reject(`${codes.maybeStored}: no answer in time`);
    for (const [server, text] of [
      ["Studio", "It may have been saved: check the server."],
      [null, "no answer in time"],
    ] as const) {
      await mount({ ...INFO, server, serverAddress: server }, { submit });
      await type(container.querySelector<HTMLInputElement>("input")!, VALUE);
      await act(async () => button("Save").click());
      expect($("[data-entry-problem]")?.textContent).toBe(text);
      await act(async () => root.unmount());
      root = createRoot(container);
    }
  });

  it("says every project for the user's own skill form and names the feature for a feature's secret", async () => {
    await mount({ ...INFO, folder: null });
    expect($("[data-entry-where]")?.textContent).toContain("granted to the agent in every project");
    await act(async () => root.unmount());
    root = createRoot(container);
    await mount({ ...INFO, agent: false, folder: null, feature: "git" });
    expect($("[data-entry-where]")?.textContent).toContain("for git only");
    expect($("[data-entry-where]")?.textContent).not.toContain("agent");
  });

  it("hands the typed value to submit once and clears it, echoing nothing", async () => {
    await mount();
    const field = container.querySelector<HTMLInputElement>("input")!;
    await type(field, VALUE);
    await act(async () => button("Save").click());
    expect(calls.submit).toEqual([[null, VALUE]]);
    expect(field.value).toBe("");
    expect(container.innerHTML).not.toContain(VALUE);
  });

  it("empties the clipboard after a paste into the value field, and only then", async () => {
    vi.useFakeTimers();
    try {
      await mount();
      const field = container.querySelector<HTMLInputElement>("[data-entry-value]")!;
      await type(field, "typed by hand");
      await act(async () => void vi.runAllTimers());
      expect(calls.cleared).toBe(0);
      await act(async () => {
        field.dispatchEvent(new Event("paste", { bubbles: true }));
      });
      await act(async () => void vi.runAllTimers());
      expect(calls.cleared).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("Enter saves and Escape cancels", async () => {
    await mount();
    const field = container.querySelector<HTMLInputElement>("input")!;
    await type(field, VALUE);
    await act(async () => {
      field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    });
    expect(calls.submit).toHaveLength(1);
    await act(async () => {
      $("main")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    expect(calls.cancel).toBe(1);
  });

  it("Cancel and Escape close the window at once while a save is under way", async () => {
    for (const how of ["click", "Escape"]) {
      calls.cancel = 0;
      await mount(INFO, { submit: () => new Promise(() => {}) });
      await type(container.querySelector<HTMLInputElement>("input")!, VALUE);
      await act(async () => button("Save").click());
      expect((button("Saving…") as HTMLButtonElement).disabled).toBe(true);
      expect((button("Cancel") as HTMLButtonElement).disabled).toBe(false);
      await act(async () => {
        if (how === "click") button("Cancel").click();
        else
          $("main")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      });
      expect(calls.cancel).toBe(1);
      await act(async () => root.unmount());
      root = createRoot(container);
    }
  });

  it("needs a value, and for the agent a value of at least eight characters, before any dialog", async () => {
    await mount();
    await act(async () => button("Save").click());
    expect($("[data-entry-problem]")?.textContent).toContain("Enter a value");
    await type(container.querySelector<HTMLInputElement>("input")!, "short");
    await act(async () => button("Save").click());
    expect($("[data-entry-problem]")?.textContent).toContain("at least 8");
    expect(calls.submit).toEqual([]);
  });

  it("shows a refusal (a declined dialog, a locked keychain), clears the value and stays open", async () => {
    await mount(INFO, {
      submit: async () => {
        throw "EPERM: not confirmed in the dialog; nothing was changed";
      },
    });
    const field = container.querySelector<HTMLInputElement>("input")!;
    await type(field, VALUE);
    await act(async () => button("Save").click());
    expect($("[data-entry-problem]")?.textContent).toBe(
      "not confirmed in the dialog; nothing was changed",
    );
    expect(field.value).toBe("");
    expect(container.innerHTML).not.toContain(VALUE);
    expect(button("Save")).toBeDefined();
  });

  it("asks for the name when the request has none, and checks it like the agent's rule", async () => {
    await mount({ ...INFO, name: null, suggested: "GITHUB_TOKEN", replaces: false });
    const name = $("[data-entry-name-input]") as HTMLInputElement;
    expect(name.value).toBe("GITHUB_TOKEN");
    await type(name, "github-token");
    await type(container.querySelector<HTMLInputElement>("[data-entry-value]")!, VALUE);
    await act(async () => button("Save").click());
    expect($("[data-entry-problem]")?.textContent).toContain("JIRA_TOKEN");
    expect(calls.submit).toEqual([]);
    await type(name, "GITHUB_TOKEN");
    await act(async () => button("Save").click());
    expect(calls.submit).toEqual([["GITHUB_TOKEN", VALUE]]);
  });

  it("holds a value that came with the request without ever seeing it: Save sends no value, Change types another", async () => {
    await mount({ ...INFO, name: null, suggested: "GITHUB_TOKEN", hasPrefill: true });
    expect($("[data-entry-held]")).not.toBeNull();
    expect(container.querySelector("[data-entry-value]")).toBeNull();
    expect(container.textContent).toContain("Value from your message (hidden)");
    await act(async () => button("Save").click());
    expect(calls.submit).toEqual([["GITHUB_TOKEN", null]]);
    // changing it asks for a typed one instead
    await act(async () => button("Change").click());
    expect(container.querySelector("[data-entry-value]")).not.toBeNull();
  });

  it("says so, and offers Close, when the request is gone", async () => {
    await mount(INFO, {
      info: async () => {
        throw new Error("gone");
      },
    });
    expect($("[role=alert]")?.textContent).toContain("no longer asking");
    await act(async () => button("Close").click());
    expect(calls.cancel).toBe(1);
  });
});

describe("the client", () => {
  it("calls only the three commands of the entry plugin and the clipboard clear, and none returns a value", async () => {
    const core = await import("@tauri-apps/api/core");
    const invoke = vi.mocked(core.invoke);
    invoke.mockClear();
    await tauriEntryClient.info();
    await tauriEntryClient.submit("A_KEY", VALUE);
    await tauriEntryClient.cancel();
    await tauriEntryClient.clearClipboard();
    expect(invoke.mock.calls).toEqual([
      ["plugin:secret-entry|info"],
      ["plugin:secret-entry|submit", { name: "A_KEY", value: VALUE }],
      ["plugin:secret-entry|cancel"],
      ["plugin:clipboard-manager|clear"],
    ]);
  });
});
