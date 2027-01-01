// Git on a server, from the desktop: the dialog's step (repository, access, the key, the host key, one
// check), the row's line, and what each of them does when it is slow, refused or clicked twice. The
// server is played by the ipc mock: `rust/git_setup_tests.rs` has the commands themselves.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
const ipc = vi.hoisted(() => ({
  gitDefaults: vi.fn(),
  gitView: vi.fn(),
  gitPrepare: vi.fn(),
  gitSetup: vi.fn(),
  gitSync: vi.fn(),
  gitCanAdd: vi.fn(),
  gitKeyAdd: vi.fn(),
  gitTidy: vi.fn(),
  gitRemove: vi.fn(),
  secretsList: vi.fn(),
  secretEnter: vi.fn(),
}));
vi.mock("../web/ipc", () => ipc);
const openExternal = vi.hoisted(() => vi.fn());
vi.mock("@/lib/link-activation", () => ({ openExternal }));
const copyText = vi.hoisted(() => vi.fn(async (_text: string) => true));
vi.mock("@/lib/copy-text", () => ({ copyText }));

import { tauriSecretsClient } from "@/lib/secrets-client";
import { setSecretsClient } from "@/stores/secrets-store";
import { GitRow } from "../web/components/git-row";
import { GitStep } from "../web/components/git-step";
import type { GitView } from "../web/ipc";
import { gitLine } from "../web/lib/git-state";
import { readGit, resetServerGits } from "../web/stores/server-git-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const HOST = { id: "h1", name: "Studio", address: "127.0.0.1:8443", hostId: "host-1" } as never;
const SSH = "git@github.com:ada/notes.git";
const HTTPS = "https://github.com/ada/notes.git";
const PRINT = "SHA256:abc";
const PUBLIC = "ssh-ed25519 AAAA writer-server";
const DEFAULTS = {
  ssh: SSH,
  https: HTTPS,
  deployKey: true,
  tokenHint: "A fine-grained token for this repository",
  name: "Ada",
  email: "ada@example.test",
};

type Ssh = NonNullable<GitView["status"]["ssh"]>;
const made = { source: "made" as const, public: `${PUBLIC}\n`, fingerprint: "SHA256:key" };
const view = (status: Partial<GitView["status"]> = {}, more: Partial<GitView> = {}): GitView => ({
  status: { kind: "not-set-up", sshReady: true, identityError: true, ...status },
  addHint: "Allow write access",
  oldKeys: false,
  unpublished: [],
  ...more,
});
/** A key was made and the host showed its key. */
const waiting = (
  ssh: Partial<Ssh> = {},
  more: Partial<GitView> = {},
  status: Partial<GitView["status"]> = {},
) =>
  view(
    {
      kind: "private",
      ssh: {
        url: SSH,
        host: "github.com",
        port: 22,
        key: made,
        scanned: [{ algorithm: "ED25519", fingerprint: PRINT }],
        hostKeyAccepted: false,
        verified: false,
        ...ssh,
      },
      ...status,
    },
    {
      site: "GitHub",
      repo: "ada/notes",
      keysPage: "https://github.com/ada/notes/settings/keys",
      hostKey: "published",
      ...more,
    },
  );
const LINKED = {
  remote: "github.com/ada/notes",
  auth: "deploy-key" as const,
  identityError: false,
};
const linked = (more: Partial<GitView> = {}, status: Partial<GitView["status"]> = {}) =>
  waiting({ verified: true, hostKeyAccepted: true }, more, { ...LINKED, ...status });

let container: HTMLDivElement;
let root: Root;
let entryDone: () => void = () => {};
const onNext = vi.fn();
const onClose = vi.fn();
const at = (selector: string) => container.querySelector<HTMLElement>(selector);
const button = (name: string) => at(`[data-test=server-git-${name}]`) as HTMLButtonElement | null;
const flush = () => act(async () => {});
const click = async (name: string) => {
  act(() => button(name)!.click());
  await flush();
};
const text = (selector: string) => at(selector)?.textContent;
const line = () => text("[data-server-git-line]");
const error = () => text("[data-test=server-git-error]");
const url = () => at("[data-test=server-git-url]") as HTMLInputElement;
const type = (value: string) => {
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  act(() => {
    set.call(url(), value);
    url().dispatchEvent(new Event("input", { bubbles: true }));
  });
};
const openAccess = async () => {
  act(() => at('[data-dropdown-trigger="Access"]')!.click());
  await flush();
};
const options = () =>
  [...document.querySelectorAll<HTMLElement>("[data-dropdown-option]")].map((o) => o.textContent);
const pick = async (value: string) => {
  await openAccess();
  act(() => document.querySelector<HTMLElement>(`[data-dropdown-option="${value}"]`)!.click());
  await flush();
};
const open = async (now: GitView = view()) => {
  ipc.gitView.mockResolvedValue(now);
  act(() => root.render(<GitStep host={HOST} onNext={onNext} onClose={onClose} />));
  await flush();
};
/** An answer that comes when the test says. */
const later = <T,>(mock: ReturnType<typeof vi.fn>) => {
  let resolve: (v: T) => void = () => {};
  let reject: (e: Error) => void = () => {};
  mock.mockImplementation(
    () =>
      new Promise<T>((ok, no) => {
        resolve = ok;
        reject = no;
      }),
  );
  return {
    ok: (v: T) => act(async () => resolve(v)),
    no: (line: string) => act(async () => reject(new Error(line))),
  };
};

beforeEach(() => {
  for (const f of Object.values(ipc)) f.mockReset();
  for (const f of [onNext, onClose, openExternal, copyText]) f.mockClear();
  setSecretsClient({
    ...tauriSecretsClient,
    onEntryDone: async (cb) => {
      entryDone = cb;
      return () => {};
    },
  });
  ipc.gitDefaults.mockResolvedValue(DEFAULTS);
  ipc.secretsList.mockResolvedValue([]);
  ipc.gitCanAdd.mockResolvedValue(false);
  ipc.gitTidy.mockResolvedValue([]);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  vi.useRealTimers();
  act(() => root.unmount());
  container.remove();
  resetServerGits();
});

describe("the repository of a server", () => {
  it("is the one this vault has, over SSH, and Continue makes one key however often it is clicked", async () => {
    await open();
    expect(url().value).toBe(SSH);
    expect(text("[data-test=server-git-url-hint]")).toBe("The same repository as this vault.");
    expect(text("[data-test=server-git-access-hint]")).toBe(
      "Use a deploy key: it opens this repository only.",
    );
    const answer = later<GitView>(ipc.gitPrepare);
    await click("continue");
    expect(button("continue")!.textContent).toBe("Starting…");
    await click("continue");
    expect(ipc.gitPrepare.mock.calls).toEqual([["h1", SSH, "made", false, true]]);
    await answer.ok(waiting());
    expect(text("[data-test=server-git-key-for]")).toBe("Deploy key for ada/notes");
    expect(text("[data-test=server-git-key]")).toBe(PUBLIC);
    expect(line()).toBe("Add the deploy key on GitHub");
  });

  it("can be none: the versions stay on the server, signed as here", async () => {
    await open();
    type("");
    expect(text("[data-test=server-git-url-hint]")).toBe("Versions stay on this server.");
    ipc.gitSetup.mockResolvedValue(view({ kind: "private", identityError: false }));
    await click("continue");
    expect(ipc.gitSetup.mock.calls).toEqual([
      [
        "h1",
        {
          url: null,
          auth: null,
          hostKeys: [],
          byItself: false,
          name: "Ada",
          email: "ada@example.test",
        },
      ],
    ]);
  });

  it("is called the vault's own only when it is", async () => {
    await open();
    type("git@github.com:ada/other.git");
    expect(at("[data-test=server-git-url-hint]")).toBeNull();
    type(HTTPS);
    expect(text("[data-test=server-git-url-hint]")).toBe("The same repository as this vault.");
  });

  it("signs the versions as this vault does, whatever address was typed", async () => {
    await open();
    ipc.secretsList.mockResolvedValue([{ name: "features.git.token", set: true }]);
    await act(async () => entryDone());
    type("git@codeberg.org:ada/other.git");
    const other = "https://codeberg.org/ada/other.git";
    ipc.gitDefaults.mockResolvedValue({ ...DEFAULTS, https: other, name: null, email: null });
    await pick("token");
    ipc.gitSetup.mockResolvedValue(view());
    await click("continue");
    expect(ipc.gitSetup.mock.calls[0]![1]).toMatchObject({ url: other, name: "Ada" });
  });

  it("follows the access that was chosen last, whichever answer comes last", async () => {
    await open();
    const first = later<typeof DEFAULTS>(ipc.gitDefaults);
    await pick("token");
    const second = later<typeof DEFAULTS>(ipc.gitDefaults);
    await pick("deploy-key");
    await second.ok(DEFAULTS);
    await first.no("late");
    expect(url().value).toBe(SSH);
    expect(error()).toBeUndefined();
  });

  it("keeps what was typed before the vault's own came", async () => {
    const answer = later<typeof DEFAULTS>(ipc.gitDefaults);
    await open();
    type("git@codeberg.org:ada/other.git");
    await answer.ok(DEFAULTS);
    expect(url().value).toBe("git@codeberg.org:ada/other.git");
  });

  it("says why Continue failed, and it can be clicked again", async () => {
    await open();
    ipc.gitPrepare.mockRejectedValue(new Error("Use the full address of the repository"));
    await click("continue");
    expect(error()).toBe("Use the full address of the repository");
    expect(button("continue")!.disabled).toBe(false);
    expect(url().value).toBe(SSH);
  });

  it("can be none by Next alone, which waits for nothing", async () => {
    await open();
    await click("next");
    expect(ipc.gitSetup).not.toHaveBeenCalled();
    type("");
    const answer = later<GitView>(ipc.gitSetup);
    onNext.mockImplementation(() => root.render(<></>));
    await click("next");
    expect(onNext).toHaveBeenCalledTimes(2);
    expect(ipc.gitSetup.mock.calls[0]![1]).toMatchObject({ url: null, auth: null, name: "Ada" });
    await answer.ok(view({ kind: "private", identityError: false }));
    onNext.mockReset();
    // one that is set up already is left as it is
    ipc.gitSetup.mockClear();
    await open(view({ kind: "private", identityError: false }));
    type("");
    await click("next");
    expect(ipc.gitSetup).not.toHaveBeenCalled();
  });

  it("keeps the token in use while another one is entered, and an older server has one place", async () => {
    ipc.secretsList.mockResolvedValue([{ name: "features.git.token", set: true }]);
    ipc.secretEnter.mockResolvedValue(null);
    for (const [sshReady, name] of [
      [true, "features.git.token-next"],
      [null, "features.git.token"],
    ] as const) {
      await open(
        view({ kind: "private", remote: "github.com/ada/notes", auth: "token", sshReady }),
      );
      await click("change");
      expect(button("token")!.textContent).toBe("Replace token…");
      await click("token");
      expect(ipc.secretEnter).toHaveBeenLastCalledWith("h1", name);
      act(() => root.render(<></>));
    }
  });

  it("with a token goes over https, and waits for the token of the entry window", async () => {
    await open();
    await pick("token");
    expect(ipc.gitDefaults).toHaveBeenLastCalledWith(SSH);
    expect(url().value).toBe(HTTPS);
    expect(text("[data-test=server-git-access-hint]")).toBe(DEFAULTS.tokenHint);
    expect(button("continue")!.disabled).toBe(true);
    ipc.secretEnter.mockResolvedValue(null);
    await click("token");
    expect(ipc.secretEnter.mock.calls).toEqual([["h1", "features.git.token-next"]]);
    ipc.secretsList.mockResolvedValue([{ name: "features.git.token-next", set: true }]);
    await act(async () => entryDone());
    ipc.gitSetup.mockResolvedValue(view({ ...LINKED, kind: "private", auth: "token" }));
    await click("continue");
    expect(ipc.gitSetup.mock.calls[0]![1]).toMatchObject({
      url: HTTPS,
      auth: "token",
      hostKeys: [],
    });
    expect(text("[data-test=server-git-remote]")).toBe("github.com/ada/notes");
  });

  it("offers a server only what it can do", async () => {
    for (const [status, labels, hint] of [
      [{ sshReady: null }, ["Token"], "Update the server to use a deploy key."],
      [{ sshReady: false }, ["Token"], "This server has no SSH client. Update it."],
      [{}, ["Deploy key (recommended)", "Token"], undefined],
      [{ keyFile: true }, ["Deploy key (recommended)", "Key file", "Token"], undefined],
    ] as const) {
      await open(view(status));
      expect(text("[data-test=server-git-old]")).toBe(hint);
      if (hint) expect(url().value).toBe(HTTPS);
      await openAccess();
      expect(options()).toEqual(labels);
      act(() => root.render(<></>));
    }
  });
});

describe("a deploy key that waits", () => {
  it("is copied, added by hand, and one check runs when the window is looked at again", async () => {
    await open(waiting());
    expect(button("add")).toBeNull();
    act(() => at('[aria-label="Copy deploy key"]')!.click());
    await flush();
    expect(copyText).toHaveBeenCalledWith(PUBLIC);
    const back = () => act(async () => void window.dispatchEvent(new Event("focus")));
    await back();
    expect(ipc.gitSetup).not.toHaveBeenCalled();
    await click("open-page");
    expect(openExternal).toHaveBeenCalledWith("https://github.com/ada/notes/settings/keys");
    // not added yet: it still waits, and nothing is called a failure
    const refused = { error: "The remote does not know this key", errorKind: "auth" };
    ipc.gitSetup.mockResolvedValue(waiting({ hostKeyAccepted: true }, {}, refused));
    await back();
    await back();
    expect(ipc.gitSetup.mock.calls).toEqual([
      [
        "h1",
        {
          url: SSH,
          auth: "deploy-key",
          hostKeys: [PRINT],
          byItself: true,
          name: "Ada",
          email: DEFAULTS.email,
        },
      ],
    ]);
    expect(line()).toBe("Add the deploy key on GitHub");
    // asked for by the user, it is
    await click("check");
    expect(line()).toBe("GitHub does not know this key");
  });

  it("is added with the user's login in one action, which checks and syncs", async () => {
    ipc.gitCanAdd.mockResolvedValue(true);
    await open(waiting());
    expect(button("add")!.textContent).toBe("Add it to ada/notes for me");
    const answer = later<object>(ipc.gitKeyAdd);
    ipc.gitSetup.mockResolvedValue(linked());
    await click("add");
    expect(button("add")!.textContent).toBe("Adding…");
    await click("add");
    // the repository and the key that are on the screen
    expect(ipc.gitKeyAdd.mock.calls).toEqual([["h1", SSH, PUBLIC]]);
    expect(ipc.gitSetup).not.toHaveBeenCalled();
    await answer.ok({});
    expect(ipc.gitSetup).toHaveBeenCalledTimes(1);
    expect(text("[data-test=server-git-remote]")).toBe("github.com/ada/notes");
  });

  it("is checked too when everything that shows it was closed while it was added", async () => {
    ipc.gitCanAdd.mockResolvedValue(true);
    await open(waiting());
    const answer = later<object>(ipc.gitKeyAdd);
    ipc.gitSetup.mockResolvedValue(linked());
    await click("add");
    act(() => root.render(<></>));
    await answer.ok({});
    expect(ipc.gitSetup).toHaveBeenCalledTimes(1);
    expect(ipc.gitSetup.mock.calls[0]![1]).toMatchObject({ url: SSH, hostKeys: [PRINT] });
  });

  it("is not checked when the user said no to adding it", async () => {
    ipc.gitCanAdd.mockResolvedValue(true);
    await open(waiting());
    ipc.gitKeyAdd.mockResolvedValue(null);
    await click("add");
    expect(ipc.gitSetup).not.toHaveBeenCalled();
    expect(at("[data-test=server-git-not-added]")).toBeNull();
    expect(button("add")!.disabled).toBe(false);
  });

  it("of another repository than the shown one is refused, and the page shows what is there", async () => {
    ipc.gitCanAdd.mockResolvedValue(true);
    await open(waiting());
    ipc.gitKeyAdd.mockRejectedValue(new Error("The server names another repository now"));
    ipc.gitView.mockResolvedValue(waiting({}, { repo: "eve/notes" }));
    await click("add");
    expect(error()).toBe("The server names another repository now");
    expect(text("[data-test=server-git-key-for]")).toBe("Deploy key for eve/notes");
    expect(ipc.gitSetup).not.toHaveBeenCalled();
  });

  it("can be given up, with a remote and without one", async () => {
    for (const [now, label] of [
      [waiting(), "Cancel"],
      [linked({}, { error: "x", errorKind: "auth" }), "Remove remote"],
    ] as const) {
      await open(now);
      expect(button("remove")!.textContent).toBe(label);
      ipc.gitRemove.mockResolvedValue({ view: view({ kind: "private" }), keysLeft: [] });
      await click("remove");
      expect(url().value).toBe("");
      expect(text("[data-test=server-git-url-hint]")).toBe("Versions stay on this server.");
      expect(button("continue")!.disabled).toBe(false);
      act(() => root.render(<></>));
    }
  });

  it("is given up by an empty address too, on the app's yes only", async () => {
    for (const now of [waiting(), linked({}, { error: "x", errorKind: "auth" })]) {
      ipc.gitRemove.mockReset();
      ipc.gitSetup.mockReset();
      await open(now);
      await click("change");
      type("");
      ipc.gitRemove.mockResolvedValue(null);
      await click("continue");
      expect(ipc.gitRemove).toHaveBeenCalledTimes(1);
      expect(ipc.gitSetup).not.toHaveBeenCalled();
      const alone = view({ kind: "private", identityError: false });
      ipc.gitRemove.mockResolvedValue({ view: alone, keysLeft: [] });
      ipc.gitSetup.mockResolvedValue(alone);
      await click("continue");
      expect(text("[data-test=server-git-url-hint]")).toBe("Versions stay on this server.");
      act(() => root.render(<></>));
    }
  });

  it("that worked and was deleted on the forge can be added again", async () => {
    ipc.gitCanAdd.mockResolvedValue(true);
    await open(linked({}, { error: "x", errorKind: "auth" }));
    expect(line()).toBe("GitHub does not know this key");
    expect(button("open-page")).not.toBeNull();
    expect(button("add")!.disabled).toBe(false);
    ipc.gitPrepare.mockResolvedValue(waiting());
    await click("new-key");
    expect(ipc.gitPrepare.mock.calls).toEqual([["h1", SSH, "made", true, false]]);
  });

  it("that the forge refuses leads to what works instead", async () => {
    ipc.gitCanAdd.mockResolvedValue(true);
    await open(waiting());
    ipc.gitKeyAdd.mockResolvedValue({ line: "Deploy keys are off there", next: "token" });
    await click("add");
    expect(ipc.gitSetup).not.toHaveBeenCalled();
    expect(text("[data-test=server-git-not-added]")).toBe("Deploy keys are off there");
    ipc.gitKeyAdd.mockResolvedValue({ line: "Used elsewhere", next: "new-key" });
    await click("add");
    ipc.gitPrepare.mockResolvedValue(waiting());
    await click("new-key");
    expect(ipc.gitPrepare.mock.calls).toEqual([["h1", SSH, "made", true, false]]);
    ipc.gitKeyAdd.mockResolvedValue({ line: "Deploy keys are off there", next: "token" });
    await click("add");
    await click("use-token");
    expect(text('[data-dropdown-trigger="Access"]')).toContain("Token");
    expect(url().value).toBe(HTTPS);
  });

  it("is checked once at a time, and the check's failure says what to do", async () => {
    await open(waiting());
    const answer = later<GitView>(ipc.gitSetup);
    await click("check");
    expect(button("check")!.textContent).toBe("Checking…");
    await click("check");
    expect(ipc.gitSetup).toHaveBeenCalledTimes(1);
    await answer.ok(waiting({ hostKeyAccepted: true }, {}, { error: "x", errorKind: "read-only" }));
    expect(line()).toBe("The key cannot writeAdd it again with write access");
    const again = later<GitView>(ipc.gitSetup);
    await click("check");
    await again.no("The server is away");
    expect(error()).toBe("The server is away");
    expect(button("check")!.disabled).toBe(false);
  });
});

describe("the key of the host", () => {
  it("that nobody publishes is trusted by the user first, and only what they saw", async () => {
    await open(waiting({}, { hostKey: "unknown" }));
    expect(button("check")!.disabled).toBe(true);
    await click("trust");
    expect(button("check")!.disabled).toBe(false);
    // the host shows another one: the yes was not about it
    const other = [{ algorithm: "ED25519", fingerprint: "SHA256:other" }];
    ipc.gitSetup.mockResolvedValue(waiting({ scanned: other }, { hostKey: "unknown" }));
    await click("check");
    expect(ipc.gitSetup.mock.calls[0]![1]).toMatchObject({ hostKeys: [PRINT] });
    expect(button("check")!.disabled).toBe(true);
  });

  it("is every key it showed, and the yes is about all of them", async () => {
    const scanned = [
      { algorithm: "ED25519", fingerprint: PRINT },
      { algorithm: "RSA", fingerprint: "SHA256:rsa" },
    ];
    await open(waiting({ scanned }, { hostKey: "unknown" }));
    const shown = text("[data-test=server-git-host-key]")!;
    for (const { algorithm, fingerprint } of scanned)
      expect(shown).toContain(`${algorithm} ${fingerprint}`);
    expect(button("trust")!.textContent).toBe("Trust these keys");
    await click("trust");
    ipc.gitSetup.mockResolvedValue(linked());
    await click("check");
    expect(ipc.gitSetup.mock.calls[0]![1]).toMatchObject({ hostKeys: [PRINT, "SHA256:rsa"] });
  });

  it("that a stranger added beside the published one is named", async () => {
    const scanned = [
      { algorithm: "ED25519", fingerprint: PRINT },
      { algorithm: "RSA", fingerprint: "SHA256:rsa" },
    ];
    await open(waiting({ scanned }, { hostKey: "mismatch", unpublished: ["SHA256:rsa"] }));
    const rows = [...at("[data-test=server-git-host-key]")!.querySelectorAll("li")];
    expect(rows.map((r) => r.textContent)).toEqual([
      `github.com · ED25519 ${PRINT} · published by GitHub`,
      "github.com · RSA SHA256:rsa · not published by GitHub",
    ]);
  });

  it("that is not published is never asked about because the window was looked at", async () => {
    await open(waiting({}, { hostKey: "mismatch", unpublished: [PRINT] }));
    await click("open-page");
    await act(async () => void window.dispatchEvent(new Event("focus")));
    expect(ipc.gitSetup).not.toHaveBeenCalled();
  });

  it("that is not the published one is asked about by the app, and a no changes nothing", async () => {
    await open(waiting({}, { hostKey: "mismatch", unpublished: [PRINT] }));
    expect(text("[data-test=server-git-host-key]")).toContain(
      "This is not a key GitHub publishes.",
    );
    expect(button("trust")).toBeNull();
    ipc.gitSetup.mockResolvedValue(null);
    await click("check");
    expect(text("[data-test=server-git-key]")).toBe(PUBLIC);
    expect(error()).toBeUndefined();
    expect(button("check")!.disabled).toBe(false);
  });

  it("that changed on a server that worked is read and accepted again", async () => {
    await open(linked({}, { error: "x", errorKind: "host-key" }));
    expect(line()).toBe("The host key of github.com changed. Nothing was sent.");
    ipc.gitPrepare.mockResolvedValue(waiting({ verified: true }, {}, LINKED));
    await click("scan");
    expect(ipc.gitPrepare.mock.calls).toEqual([["h1", SSH, "made", false, false]]);
    expect(line()).toBe("Check the host key");
    expect(button("check")!.disabled).toBe(false);
  });
});

describe("a server that works", () => {
  it("is followed each second while it is busy, and no longer", async () => {
    vi.useFakeTimers();
    await open(waiting({ hostKeyAccepted: true }, {}, { syncing: true, step: "read" }));
    expect(line()).toBe("Checking read access…");
    expect(at("[aria-current=step]")!.textContent).toBe("Read");
    expect(button("check")!.disabled).toBe(true);
    ipc.gitView.mockResolvedValue(linked());
    await act(async () => void vi.advanceTimersByTime(1000));
    expect(button("sync")).not.toBeNull();
    const asked = ipc.gitView.mock.calls.length;
    await act(async () => void vi.advanceTimersByTime(60_000));
    expect(ipc.gitView).toHaveBeenCalledTimes(asked);
  });

  it("that stops answering is not asked for ever, and Check again asks once more", async () => {
    vi.useFakeTimers();
    await open(waiting({}, {}, { syncing: true }));
    ipc.gitView.mockRejectedValue(new Error("The server is away"));
    for (let i = 0; i < 20; i++) await act(async () => void vi.advanceTimersByTime(1000));
    const asked = ipc.gitView.mock.calls.length;
    expect(asked).toBeLessThan(10);
    expect(error()).toBe("The server is away");
    ipc.gitView.mockResolvedValue(linked());
    await click("reread");
    expect(error()).toBeUndefined();
    expect(button("sync")).not.toBeNull();
  });

  it("goes on after one answer was missing", async () => {
    vi.useFakeTimers();
    await open(waiting({}, {}, { syncing: true }));
    ipc.gitView.mockRejectedValueOnce(new Error("away")).mockResolvedValue(linked());
    await act(async () => void vi.advanceTimersByTime(1000));
    await act(async () => void vi.advanceTimersByTime(1000));
    expect(error()).toBeUndefined();
    expect(button("sync")).not.toBeNull();
  });

  it("has an old key taken off once, and names the one the user has to delete", async () => {
    const left = {
      line: "Delete the deploy key “Writer: Studio” on GitHub",
      page: "https://g/keys",
      public: "ssh-ed25519 OLD",
    };
    ipc.gitTidy.mockResolvedValue([left]);
    await open(linked());
    expect(ipc.gitTidy.mock.calls).toEqual([["h1", []]]);
    expect(text("[data-server-keys-left]")).toContain(left.line);
    ipc.gitSync.mockResolvedValue(linked());
    await click("sync");
    expect(ipc.gitTidy).toHaveBeenCalledTimes(1);
    // the user did it
    ipc.gitTidy.mockResolvedValue([]);
    const dismiss = [...at("[data-server-keys-left]")!.querySelectorAll("button")].find(
      (b) => b.textContent === "Dismiss",
    );
    act(() => dismiss!.click());
    await flush();
    expect(ipc.gitTidy).toHaveBeenLastCalledWith("h1", [left.public]);
    expect(at("[data-server-keys-left]")).toBeNull();
  });

  it("is tidied again when a key that waited is given up for what worked before", async () => {
    const token = view({ kind: "private", ...LINKED, auth: "token" });
    await open(token);
    expect(ipc.gitTidy).toHaveBeenCalledTimes(1);
    ipc.gitView.mockResolvedValue(waiting({}, {}, { ...LINKED, auth: "token" }));
    await act(() => readGit("h1"));
    expect(ipc.gitTidy).toHaveBeenCalledTimes(1);
    ipc.gitView.mockResolvedValue(token);
    await act(() => readGit("h1"));
    expect(ipc.gitTidy).toHaveBeenCalledTimes(2);
  });

  it("is changed from its own address, not from the one of a repository with a longer name", async () => {
    for (const [https, shown] of [
      ["https://github.com/ada/notes-archive.git", "https://github.com/ada/notes"],
      ["https://github.com/ada/notes.git", "https://github.com/ada/notes.git"],
    ]) {
      ipc.gitDefaults.mockResolvedValue({ ...DEFAULTS, https });
      await open(view({ kind: "private", ...LINKED, auth: "token" }));
      await click("change");
      expect(url().value).toBe(shown);
      act(() => root.render(<></>));
    }
  });

  it("goes on with its job when the dialog closes, and the row says how it ended", async () => {
    const both = (dialog: boolean) =>
      act(() =>
        root.render(
          <>
            <GitRow host={HOST} />
            {dialog && <GitStep host={HOST} onNext={onNext} onClose={onClose} />}
          </>,
        ),
      );
    ipc.gitView.mockResolvedValue(linked());
    both(true);
    await flush();
    const answer = later<GitView>(ipc.gitSync);
    await click("sync");
    const rowSync = () => at("[data-server-git-sync]") as HTMLButtonElement;
    expect(rowSync().disabled).toBe(true);
    both(false);
    await flush();
    act(() => rowSync().click());
    expect(ipc.gitSync).toHaveBeenCalledTimes(1);
    await answer.ok(linked({}, { conflicts: 1 }));
    expect(line()).toBe("Git: 1 conflict");
    expect(rowSync().disabled).toBe(false);
  });

  it("has its key added and checked also when the dialog closes in between", async () => {
    const both = (dialog: boolean) =>
      act(() =>
        root.render(
          <>
            <GitRow host={HOST} />
            {dialog && <GitStep host={HOST} onNext={onNext} onClose={onClose} />}
          </>,
        ),
      );
    ipc.gitCanAdd.mockResolvedValue(true);
    ipc.gitView.mockResolvedValue(waiting());
    both(true);
    await flush();
    const answer = later<object>(ipc.gitKeyAdd);
    await click("add");
    both(false);
    await flush();
    expect(line()).toBe("Git: Add the deploy key on GitHub");
    ipc.gitSetup.mockResolvedValue(linked());
    await answer.ok({});
    expect(ipc.gitSetup).toHaveBeenCalledTimes(1);
    expect(line()).toBe("Git: Deploy key · Not synced yet");
  });

  it("that did a job is not called away because of an answer that was missing before", async () => {
    await open(linked());
    const answer = later<GitView>(ipc.gitSync);
    await click("sync");
    ipc.gitView.mockRejectedValue(new Error("The server is away"));
    await act(() => readGit("h1"));
    expect(error()).toBe("The server is away");
    await answer.ok(linked());
    expect(error()).toBeUndefined();
  });

  it("loses its remote on the app's yes only", async () => {
    await open(linked());
    ipc.gitRemove.mockResolvedValue(null);
    await click("remove");
    expect(text("[data-test=server-git-remote]")).toBe("github.com/ada/notes");
    ipc.gitRemove.mockResolvedValue({ view: view({ kind: "private" }), keysLeft: [] });
    await click("remove");
    expect(url()).not.toBeNull();
  });

  it("with an account's key says so", async () => {
    const key = { ...made, source: "mounted" as const, opensAccount: true };
    await open(waiting({ key, verified: true, hostKeyAccepted: true }, {}, LINKED));
    expect(text("[data-test=server-git-account-key]")).toBe(
      "This key opens your whole account. Use a deploy key.",
    );
  });

  it("can always be left, also while it works", async () => {
    await open();
    later<GitView>(ipc.gitPrepare);
    await click("continue");
    await click("next");
    expect(onNext).toHaveBeenCalledTimes(1);
    expect((button("next") as HTMLButtonElement).disabled).toBe(false);
  });
});

describe("the line of a server", () => {
  const at9 = new Date(2026, 11, 31, 9, 5).getTime() / 1000;
  const token = { auth: "token" as const, error: "The token was refused", errorKind: "auth" };
  it("says the gravest thing first", () => {
    const cases: [GitView, string | RegExp][] = [
      [view(), "Not set up"],
      [view({ kind: "clone" }), "This folder is a clone: shown only"],
      [view({ kind: "private", identityError: false }), "Versions stay on this server"],
      [view({ kind: "private" }), "No name and email for the versions"],
      [linked(), "Deploy key · Not synced yet"],
      [linked({}, { lastSync: at9 }), /^Deploy key · Synced \S/],
      [linked({}, token), "The token was refused"],
      [linked({}, { conflicts: 1, attention: "x" }), "1 conflict"],
      [linked({}, { conflicts: 2 }), "2 conflicts"],
      [linked({}, { attention: "Notes are ignored" }), "Notes are ignored"],
      [linked({}, { error: "e", errorKind: "not-found" }), "This key does not open ada/notes"],
      [linked({}, { error: "e", errorKind: "offline" }), "github.com did not answer on port 22"],
      [linked({}, { error: "It broke", errorKind: "other" }), "It broke"],
      [linked({}, { cloning: true, conflicts: 1 }), "Downloading the notes…"],
      [linked({}, { syncing: true, error: "e" }), "Syncing…"],
    ];
    for (const [v, said] of cases) expect(gitLine(v).text).toMatch(said);
  });

  it("is in the row with Sync now, and is read again after the dialog", async () => {
    ipc.gitView.mockResolvedValue(linked());
    const show = (dialog: boolean) =>
      act(() =>
        root.render(
          <>
            <GitRow host={HOST} />
            {dialog && <GitStep host={HOST} onNext={onNext} onClose={onClose} />}
          </>,
        ),
      );
    show(false);
    await flush();
    expect(line()).toBe("Git: Deploy key · Not synced yet");
    const answer = later<GitView>(ipc.gitSync);
    const sync = at("[data-server-git-sync]") as HTMLButtonElement;
    act(() => sync.click());
    act(() => sync.click());
    expect(ipc.gitSync).toHaveBeenCalledTimes(1);
    await answer.no("already running");
    expect(text("[role=alert]")).toBe("already running");
    show(true);
    await flush();
    ipc.gitView.mockResolvedValue(linked({}, { conflicts: 1 }));
    show(false);
    await flush();
    expect(line()).toBe("Git: 1 conflict");
  });

  it("says why it could not be read, and is asked again by the user", async () => {
    ipc.gitView.mockRejectedValue(new Error("The server is away"));
    act(() => root.render(<GitRow host={HOST} />));
    await flush();
    expect(text("[role=alert]")).toBe("Git: The server is away");
    ipc.gitView.mockResolvedValue(linked());
    act(() => at("[data-server-git-reread]")!.click());
    await flush();
    expect(line()).toBe("Git: Deploy key · Not synced yet");
    expect(at("[role=alert]")).toBeNull();
  });

  it("offers no sync while the server works", async () => {
    ipc.gitView.mockResolvedValue(linked({}, { cloning: true }));
    act(() => root.render(<GitRow host={HOST} />));
    await flush();
    expect((at("[data-server-git-sync]") as HTMLButtonElement).disabled).toBe(true);
  });
});
