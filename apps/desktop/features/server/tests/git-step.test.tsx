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
    expect(ipc.gitPrepare.mock.calls).toEqual([["h1", SSH, "made", false]]);
    await answer.ok(waiting());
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
      ["h1", { url: null, auth: null, hostKeys: [], name: "Ada", email: "ada@example.test" }],
    ]);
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

  it("with a token goes over https, and waits for the token of the entry window", async () => {
    await open();
    await pick("token");
    expect(ipc.gitDefaults).toHaveBeenLastCalledWith(SSH);
    expect(url().value).toBe(HTTPS);
    expect(text("[data-test=server-git-access-hint]")).toBe(DEFAULTS.tokenHint);
    expect(button("continue")!.disabled).toBe(true);
    ipc.secretEnter.mockResolvedValue(null);
    await click("token");
    expect(ipc.secretEnter.mock.calls).toEqual([["h1", "features.git.token"]]);
    ipc.secretsList.mockResolvedValue([{ name: "features.git.token", set: true }]);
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
        { url: SSH, auth: "deploy-key", hostKeys: [PRINT], name: "Ada", email: DEFAULTS.email },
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
    expect(button("add")!.textContent).toBe("Add it on GitHub for me");
    const answer = later<object>(ipc.gitKeyAdd);
    ipc.gitSetup.mockResolvedValue(linked());
    await click("add");
    expect(button("add")!.textContent).toBe("Adding…");
    await click("add");
    expect(ipc.gitKeyAdd).toHaveBeenCalledTimes(1);
    expect(ipc.gitSetup).not.toHaveBeenCalled();
    await answer.ok({});
    expect(ipc.gitSetup).toHaveBeenCalledTimes(1);
    expect(text("[data-test=server-git-remote]")).toBe("github.com/ada/notes");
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
    expect(ipc.gitPrepare.mock.calls).toEqual([["h1", SSH, "made", true]]);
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

  it("that is not the published one is asked about by the app, and a no changes nothing", async () => {
    await open(waiting({}, { hostKey: "mismatch" }));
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
    expect(ipc.gitPrepare.mock.calls).toEqual([["h1", SSH, "made", false]]);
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
    };
    ipc.gitTidy.mockResolvedValue([left]);
    await open(linked());
    expect(ipc.gitTidy).toHaveBeenCalledTimes(1);
    expect(text("[data-server-keys-left]")).toContain(left.line);
    ipc.gitSync.mockResolvedValue(linked());
    await click("sync");
    expect(ipc.gitTidy.mock.calls.length).toBeLessThanOrEqual(2);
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
  it("says the gravest thing first", () => {
    const cases: [GitView, string | RegExp][] = [
      [view(), "Not set up"],
      [view({ kind: "clone" }), "This folder is a clone: shown only"],
      [view({ kind: "private", identityError: false }), "Versions stay on this server"],
      [view({ kind: "private" }), "No name and email for the versions"],
      [linked(), "Deploy key · Not synced yet"],
      [linked({}, { lastSync: at9 }), /^Deploy key · Synced .*9.05/],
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
    const show = (reread: number) => act(() => root.render(<GitRow host={HOST} reread={reread} />));
    show(0);
    await flush();
    expect(line()).toBe("Git: Deploy key · Not synced yet");
    const answer = later<GitView>(ipc.gitSync);
    const sync = at("[data-server-git-sync]") as HTMLButtonElement;
    act(() => sync.click());
    act(() => sync.click());
    expect(ipc.gitSync).toHaveBeenCalledTimes(1);
    await answer.no("already running");
    expect(text("[role=alert]")).toBe("already running");
    ipc.gitView.mockResolvedValue(linked({}, { conflicts: 1 }));
    show(1);
    await flush();
    expect(line()).toBe("Git: 1 conflict");
  });

  it("is not there for a server that does not answer", async () => {
    ipc.gitView.mockRejectedValue(new Error("away"));
    act(() => root.render(<GitRow host={HOST} reread={0} />));
    await flush();
    expect(container.textContent).toBe("");
  });
});
