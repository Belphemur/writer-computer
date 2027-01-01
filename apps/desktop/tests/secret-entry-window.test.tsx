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
import {
  tauriEntryClient,
  type EntryClient,
  type EntryInfo,
  type ImportPlan,
} from "../src/secret-entry/client";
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
      .map((m) => m[1]!.replaceAll("_", "-"))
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

  it("holds no cryptography: Rust makes and opens the file of an export", () => {
    for (const file of staticGraph(ENTRY)) {
      const code = readFileSync(file, "utf8").replace(/\/\*[\s\S]*?\*\/|\/\/.*$/gm, "");
      expect(code, rel(file)).not.toMatch(/crypto|argon|\baes\b|cipher|\bsiv\b|btoa|atob/i);
    }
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
        // the window itself: one field, for a value and for the password of an export
        "src/secret-entry/secret-field.tsx",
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
  task: "save",
  names: [],
  ticked: [],
  name: "JIRA_TOKEN",
  suggested: null,
  hasPrefill: false,
  agent: true,
  folder: "Work",
  feature: null,
  server: null,
  serverAddress: null,
  replaces: false,
  held: false,
  note: null,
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
    exported: [string[], string, string][];
    chosen: number;
    previewed: string[];
    asked: string[][];
    imported: number;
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
      export: async (names, password, repeated) => {
        calls.exported.push([names, password, repeated]);
        return true;
      },
      chooseFile: async () => {
        calls.chosen += 1;
        return "mine.writer-secrets";
      },
      preview: async (password) => {
        calls.previewed.push(password);
        return { added: ["NEW_A", "NEW_B"], replaced: ["JIRA_TOKEN"], skipped: [] };
      },
      previewSend: async (names) => {
        calls.asked.push(names);
        return { added: ["JIRA_TOKEN"], replaced: ["OTHER"], skipped: ["TINY"] };
      },
      import: async () => {
        calls.imported += 1;
        return null;
      },
      ...over,
    };
    await act(async () => root.render(<SecretEntry client={client} />));
    await act(async () => {});
  };
  beforeEach(() => {
    calls = {
      info: 0,
      submit: [],
      cancel: 0,
      cleared: 0,
      exported: [],
      chosen: 0,
      previewed: [],
      asked: [],
      imported: 0,
    };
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

  it("says that a value of a list is only kept until the list is sent", async () => {
    const to = { server: "Studio", serverAddress: "studio:8443" };
    await mount({ ...INFO, ...to, agent: false, folder: null, held: true });
    expect($("[data-entry-where]")?.textContent).toBe(
      "Kept until you press Send, then stored on Studio (studio:8443), for its agent.",
    );
  });

  it("says how a value that is held was read, and how another is typed", async () => {
    const note = "Read as 3 arguments, one at each space.";
    await mount({ ...INFO, agent: false, folder: null, held: true, hasPrefill: true, note });
    expect($("[data-entry-note]")?.textContent).toBe(note);
    expect($("[data-entry-held]")?.textContent).toContain("As Writer read it (hidden)");
    await act(async () => button("Change").click());
    expect($("[data-entry-note]")?.textContent).toBe(note);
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

  const EXPORT: EntryInfo = {
    ...INFO,
    task: "export",
    name: null,
    agent: false,
    folder: null,
    names: ["JIRA_TOKEN", "OTHER", "plug"],
    ticked: ["JIRA_TOKEN", "OTHER", "plug"],
  };
  const IMPORT: EntryInfo = { ...EXPORT, task: "import", names: [], ticked: [] };
  const STUDIO = { server: "Studio", serverAddress: "studio:8443" };
  const SEND: EntryInfo = {
    ...EXPORT,
    ...STUDIO,
    task: "send",
    names: ["JIRA_TOKEN", "OTHER", "TINY"],
    ticked: ["JIRA_TOKEN"],
  };
  const PASSWORD = "correct horse battery";
  const input = (sel: string) => container.querySelector<HTMLInputElement>(sel)!;
  const click = (label: string) => act(async () => button(label).click());
  const escape = () =>
    act(async () => {
      $("main")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
  const paste = async (el: HTMLElement) => {
    vi.useFakeTimers();
    try {
      await act(async () => void el.dispatchEvent(new Event("paste", { bubbles: true })));
      await act(async () => void vi.runAllTimers());
    } finally {
      vi.useRealTimers();
    }
  };
  /** An import whose file and password are given. */
  const readyToImport = async (over: Partial<EntryClient> = {}) => {
    await mount(IMPORT, over);
    await click("Choose file…");
    await type(input("[data-entry-password]"), PASSWORD);
  };

  it("exports every secret but the ones the person leaves out, with the password typed twice", async () => {
    await mount(EXPORT);
    const ticks = () =>
      [...container.querySelectorAll<HTMLInputElement>("[data-entry-choose]")].map(
        (b) => b.checked,
      );
    expect(ticks()).toEqual([true, true, true]);
    await act(async () => input('[data-entry-choose="OTHER"]').click());
    expect(ticks()).toEqual([true, false, true]);
    await type(input("[data-entry-password]"), PASSWORD);
    await type(input("[data-entry-repeated]"), "something else");
    await click("Export");
    // Rust judges the two
    expect(calls.exported).toEqual([[["JIRA_TOKEN", "plug"], PASSWORD, "something else"]]);
    expect(container.textContent).toContain("At least 12 characters. Writer cannot recover it.");
  });

  it("ticks all or none at once, and exports nothing when none is ticked", async () => {
    await mount(EXPORT);
    await act(async () => input("[data-entry-all]").click());
    expect(container.querySelectorAll("[data-entry-choose]:checked")).toHaveLength(0);
    expect((button("Export") as HTMLButtonElement).disabled).toBe(true);
    await act(async () => input("[data-entry-all]").click());
    expect(container.querySelectorAll("[data-entry-choose]:checked")).toHaveLength(3);
    expect((button("Export") as HTMLButtonElement).disabled).toBe(false);
  });

  it("keeps the form after a cancelled save dialog and after a refusal", async () => {
    let answer: () => Promise<boolean> = async () => false;
    await mount(EXPORT, { export: () => answer() });
    await type(input("[data-entry-password]"), PASSWORD);
    await type(input("[data-entry-repeated]"), PASSWORD);
    await click("Export");
    expect($("[data-entry-problem]")).toBeNull();
    answer = () => Promise.reject("The two passwords are not the same");
    await click("Export");
    expect($("[data-entry-problem]")?.textContent).toBe("The two passwords are not the same");
    expect(input("[data-entry-password]").value).toBe(PASSWORD);
    expect((button("Export") as HTMLButtonElement).disabled).toBe(false);
  });

  it("empties the clipboard after a paste into the second password only", async () => {
    await mount(EXPORT);
    await paste(input("[data-entry-password]"));
    expect(calls.cleared).toBe(0);
    await paste(input("[data-entry-repeated]"));
    expect(calls.cleared).toBe(1);
  });

  it("asks for a file and its password, shows what an import does, then imports", async () => {
    await mount(IMPORT);
    expect((button("Continue") as HTMLButtonElement).disabled).toBe(true);
    await click("Choose file…");
    expect($("[data-entry-file]")?.textContent).toBe("mine.writer-secrets");
    await type(input("[data-entry-password]"), PASSWORD);
    await click("Continue");
    expect(calls.previewed).toEqual([PASSWORD]);
    const part = (does: string) => $(`[data-entry-plan="${does}"]`)?.textContent;
    expect(part("Replaces")).toBe("Replaces 1JIRA_TOKEN");
    expect(part("Adds")).toBe("Adds 2NEW_ANEW_B");
    expect(container.textContent).toContain("New secrets start with no access.");
    expect(calls.imported).toBe(0);
    // the focus is in the window, so Escape is heard
    expect($("main")!.contains(document.activeElement)).toBe(true);
    await click("Import");
    expect(calls.imported).toBe(1);
  });

  it("says nothing of new secrets when there are none", async () => {
    await readyToImport({ preview: async () => ({ added: [], replaced: ["A"], skipped: [] }) });
    await click("Continue");
    expect($('[data-entry-plan="Adds"]')).toBeNull();
    expect(container.textContent).not.toContain("no access");
  });

  it("clears a wrong password and keeps the file", async () => {
    await readyToImport({ preview: () => Promise.reject("Wrong password or damaged file") });
    await click("Continue");
    expect($("[data-entry-problem]")?.textContent).toBe("Wrong password or damaged file");
    expect(input("[data-entry-password]").value).toBe("");
    expect(document.activeElement).toBe(input("[data-entry-password]"));
    expect($("[data-entry-file]")?.textContent).toBe("mine.writer-secrets");
  });

  it("keeps the file chosen before when the dialog is cancelled, and the preview after a no", async () => {
    let name: string | null = "mine.writer-secrets";
    await readyToImport({
      chooseFile: async () => name,
      import: () => Promise.reject("EPERM: not confirmed in the dialog; nothing was changed"),
    });
    name = null;
    await click("Choose file…");
    expect($("[data-entry-file]")?.textContent).toBe("mine.writer-secrets");
    await click("Continue");
    await click("Import");
    expect($("[data-entry-problem]")?.textContent).toContain("not confirmed");
    expect((button("Import") as HTMLButtonElement).disabled).toBe(false);
  });

  it("shows what an import would do now when the secrets changed since the preview", async () => {
    let answer: ImportPlan | null = {
      added: [],
      replaced: ["JIRA_TOKEN", "NEW_A"],
      skipped: [],
    };
    await readyToImport({
      preview: async () => ({ added: ["NEW_A"], replaced: ["JIRA_TOKEN"], skipped: [] }),
      import: async () => {
        calls.imported += 1;
        return answer;
      },
    });
    await click("Continue");
    await click("Import");
    expect($('[data-entry-plan="Replaces"]')?.textContent).toBe("Replaces 2JIRA_TOKENNEW_A");
    expect($('[data-entry-plan="Adds"]')).toBeNull();
    expect($("[data-entry-problem]")?.textContent).toBe("The secrets changed. Check the list.");
    answer = null;
    await click("Import");
    expect(calls.imported).toBe(2);
    expect($("[data-entry-problem]")).toBeNull();
  });

  it("sends the ticked secrets to the server, after what it says it would do", async () => {
    await mount(SEND);
    const ticks = () =>
      [...container.querySelectorAll("[data-entry-choose]:checked")].map((b) =>
        b.getAttribute("data-entry-choose"),
      );
    // what the agent here may use is ticked at first; no password is asked for
    expect(ticks()).toEqual(["JIRA_TOKEN"]);
    expect(container.querySelector('[type="password"]')).toBeNull();
    const to = "Stored on Studio (studio:8443), for its agent.";
    expect($("[data-entry-where]")?.textContent).toBe(to);
    await act(async () => input("[data-entry-all]").click());
    await act(async () => input("[data-entry-all]").click());
    expect((button("Continue") as HTMLButtonElement).disabled).toBe(true);
    await act(async () => input('[data-entry-choose="OTHER"]').click());
    await act(async () => input('[data-entry-choose="TINY"]').click());
    await click("Continue");
    expect(calls.asked).toEqual([["OTHER", "TINY"]]);
    const plan = [...container.querySelectorAll("[data-entry-plan]")].map((p) => p.textContent);
    expect(plan).toEqual(["Replaces 1OTHER", "Adds 1JIRA_TOKEN", "Skipped 1TINY"]);
    expect($("[data-entry-where]")?.textContent).toBe(to);
    expect(container.textContent).toContain(
      "New secrets work in every project. The agent cannot use the skipped ones.",
    );
    expect(calls.imported).toBe(0);
    await click("Send");
    expect(calls.imported).toBe(1);
  });

  it("sends nothing when there is nothing the server's agent could use", async () => {
    await mount({ ...SEND, names: [], ticked: [] });
    expect(container.textContent).toContain("No secret here is one an agent can use.");
    expect((button("Continue") as HTMLButtonElement).disabled).toBe(true);
    await act(async () => root.unmount());
    root = createRoot(container);
    await mount(SEND, {
      previewSend: async () => ({ added: [], replaced: [], skipped: ["JIRA_TOKEN"] }),
    });
    await click("Continue");
    expect((button("Send") as HTMLButtonElement).disabled).toBe(true);
  });

  it("imports a file on the server with its password, and names the server at each step", async () => {
    await mount({ ...IMPORT, ...STUDIO });
    expect($("[data-entry-where]")?.textContent).toContain("Studio (studio:8443)");
    await click("Choose file…");
    await type(input("[data-entry-password]"), PASSWORD);
    await click("Continue");
    expect(calls.previewed).toEqual([PASSWORD]);
    expect($("[data-entry-where]")?.textContent).toContain("Studio (studio:8443)");
    expect(container.textContent).toContain("New secrets work in every project.");
    expect(container.textContent).not.toContain("no access");
    await click("Import");
    expect(calls.imported).toBe(1);
  });

  it("says that sent secrets may have been saved when the server did not answer", async () => {
    await mount(SEND, { import: () => Promise.reject(`${codes.maybeStored}: no answer in time`) });
    await click("Continue");
    await click("Send");
    expect($("[data-entry-problem]")?.textContent).toBe(
      "The secrets may have been saved: check the server.",
    );
  });

  it("hears Escape after a button pressed by keyboard was disabled or went away", async () => {
    const never = () => new Promise<never>(() => {});
    const press = async (label: string) => {
      button(label).focus();
      await click(label);
      // what a browser does when the focused button is disabled
      (document.activeElement as HTMLElement).blur();
    };
    const steps: (() => Promise<void>)[] = [
      async () => {
        await mount(INFO, { submit: never });
        await type(input("[data-entry-value]"), VALUE);
        await press("Save");
      },
      async () => {
        await mount(EXPORT, { export: never });
        await press("Export");
      },
      async () => {
        await mount(IMPORT, { chooseFile: never });
        await press("Choose file…");
      },
      async () => {
        await readyToImport({ preview: never });
        await press("Continue");
      },
      async () => {
        await readyToImport({ import: never });
        await click("Continue");
        await press("Import");
      },
      () => mount(INFO, { info: () => Promise.reject(new Error("gone")) }),
    ];
    for (const [i, step] of steps.entries()) {
      calls.cancel = 0;
      await step();
      expect(document.activeElement, String(i)).toBe(document.body);
      await act(async () => {
        document.activeElement!.dispatchEvent(
          new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
        );
      });
      expect(calls.cancel, String(i)).toBe(1);
      await act(async () => root.unmount());
      root = createRoot(container);
    }
  });

  it("shows the keyboard focus of the list of names, which scrolls", () => {
    const css = readFileSync(resolve(DESKTOP, "src/secret-entry/secret-entry.css"), "utf8");
    expect(css).toMatch(/\.names:focus-visible \{\s*outline: 2px solid var\(--focus\)/);
    expect(css).not.toMatch(/\.names:focus[^{]*\{\s*outline: none/);
  });

  it("shows slow work at once, takes no second click, and Cancel and Escape do not wait for it", async () => {
    const never = () => new Promise<never>(() => {});
    let started = 0;
    const slow = () => {
      started += 1;
      return never();
    };
    const steps: [string, string, () => Promise<void>][] = [
      ["Export", "Exporting…", () => mount(EXPORT, { export: slow })],
      ["Continue", "Checking…", () => readyToImport({ preview: slow })],
      [
        "Import",
        "Importing…",
        async () => {
          await readyToImport({ import: slow });
          await click("Continue");
        },
      ],
      ["Continue", "Checking…", () => mount(SEND, { previewSend: slow })],
      [
        "Send",
        "Sending…",
        async () => {
          await mount(SEND, { import: slow });
          await click("Continue");
        },
      ],
    ];
    for (const [label, says, open] of steps) {
      calls.cancel = started = 0;
      await open();
      await click(label);
      expect((button(says) as HTMLButtonElement).disabled).toBe(true);
      await click(says);
      expect(started, label).toBe(1);
      await click("Cancel");
      await escape();
      expect(calls.cancel).toBe(2);
      await act(async () => root.unmount());
      root = createRoot(container);
    }
  });

  it("opens one file dialog at a time", async () => {
    let asked = 0;
    await mount(IMPORT, {
      chooseFile: () => {
        asked += 1;
        return new Promise(() => {});
      },
    });
    await click("Choose file…");
    await click("Choose file…");
    expect(asked).toBe(1);
    await escape();
    expect(calls.cancel).toBe(1);
  });

  it("says so, and offers Close, when the request is gone", async () => {
    await mount(INFO, {
      info: async () => {
        throw new Error("gone");
      },
    });
    expect($("[role=alert]")?.textContent).toContain("no longer in use");
    await act(async () => button("Close").click());
    expect(calls.cancel).toBe(1);
  });
});

describe("the client", () => {
  it("calls only the commands of the entry plugin and the clipboard clear", async () => {
    const core = await import("@tauri-apps/api/core");
    const invoke = vi.mocked(core.invoke);
    invoke.mockClear();
    await tauriEntryClient.info();
    await tauriEntryClient.submit("A_KEY", VALUE);
    await tauriEntryClient.cancel();
    await tauriEntryClient.export(["A_KEY"], "one", "two");
    await tauriEntryClient.chooseFile();
    await tauriEntryClient.preview("one");
    await tauriEntryClient.previewSend(["A_KEY"]);
    await tauriEntryClient.import();
    await tauriEntryClient.clearClipboard();
    expect(invoke.mock.calls).toEqual([
      ["plugin:secret-entry|info"],
      ["plugin:secret-entry|submit", { name: "A_KEY", value: VALUE }],
      ["plugin:secret-entry|cancel"],
      ["plugin:secret-entry|export", { names: ["A_KEY"], password: "one", repeated: "two" }],
      ["plugin:secret-entry|choose_file"],
      ["plugin:secret-entry|preview", { password: "one" }],
      ["plugin:secret-entry|preview_send", { names: ["A_KEY"] }],
      ["plugin:secret-entry|import"],
      ["plugin:clipboard-manager|clear"],
    ]);
  });
});
