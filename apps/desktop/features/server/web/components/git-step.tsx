// The Git step of the server dialog (SPECs/server-mode-spec.md §5.2, ADR 2026-12-30 "sync a server's
// vault over SSH"): the repository this vault has, how the server gets in, and one check that reads,
// writes and syncs. The server makes its key and keeps the private half; what is shown here is the
// public one. A token is typed in the secret-entry window and goes to the server from there.
import { useCallback, useEffect, useRef, useState } from "react";
import { CopyButton } from "@/components/copy-button";
import { Dropdown, DROPDOWN_SETTINGS_CLASS } from "@/components/dropdown/dropdown";
import { useSecretEntryDone } from "@/hooks/use-secret-entry-done";
import { errorMessage } from "@/lib/error-message";
import { openExternal } from "@/lib/link-activation";
import { newestQuestion } from "@/lib/newest";
import * as ipc from "../ipc";
import { gitLine, hostKeyWaits, isBusy, isSettled, keyWaits, shownKey } from "../lib/git-state";
import { BUTTON, INPUT, LINK, MUTED } from "../lib/ui";
import { useServerGit } from "../hooks/use-server-git";
import { GitLineText, KeysLeft } from "./git-row";

const HINT = "text-[12px] text-[var(--text-muted)]";
const TOKEN_SECRET = "features.git.token";

const ROWS = [
  ["host-key", "Host key"],
  ["read", "Read"],
  ["write", "Write"],
  ["sync", "Sync"],
] as const;

type Access = ipc.GitAuth;

export function GitStep({
  host,
  onNext,
  onClose,
}: {
  host: ipc.HostRecord;
  onNext: () => void;
  onClose: () => void;
}) {
  const git = useServerGit(host.id);
  const { view, job, run } = git;
  const [defaults, setDefaults] = useState<ipc.GitDefaults | null>(null);
  const [url, setUrl] = useState("");
  const [access, setAccess] = useState<Access>("deploy-key");
  /** The user goes back to the address of what is set up. */
  const [editing, setEditing] = useState(false);
  /** Null: not known yet. */
  const [tokenSet, setTokenSet] = useState<boolean | null>(null);
  const [canAdd, setCanAdd] = useState(false);
  /** Why the key was not added, with what to do instead. */
  const [notAdded, setNotAdded] = useState<ipc.KeyAdded | null>(null);
  /** The host keys the user said they trust, for a forge that publishes none. */
  const [trusted, setTrusted] = useState<string | null>(null);
  const [keysLeft, setKeysLeft] = useState<readonly ipc.KeyLeft[]>([]);
  /** The last check came by itself: a key that is not added yet is no failure. */
  const [patient, setPatient] = useState(false);

  const status = view?.status;
  const ssh = status?.ssh;
  const busy = job !== null || (view !== null && isBusy(view));
  const sshReady = status?.sshReady === true;
  const waits = view !== null && (keyWaits(view) || hostKeyWaits(view));
  const linked = Boolean(status?.remote);
  const stage =
    view === null
      ? "loading"
      : status?.kind === "clone"
        ? "clone"
        : editing || (!waits && !linked)
          ? "form"
          : waits
            ? "key"
            : "linked";

  // ---- the address -------------------------------------------------------------------------------

  const [newestForms] = useState(() => newestQuestion());
  /** Both ways to write `typed`, or this vault's own remote. */
  const readForms = useCallback(
    async (typed: string | null) => {
      const isNewest = newestForms();
      const next = await ipc.gitDefaults(typed);
      if (isNewest()) setDefaults(next);
      return next;
    },
    [newestForms],
  );
  const formOf = (d: ipc.GitDefaults, way: Access) => (way === "token" ? d.https : d.ssh) ?? "";

  const { setError } = git;
  useEffect(() => {
    let open = true;
    void readForms(null)
      .then((d) => {
        if (!open) return;
        const way: Access = d.deployKey ? "deploy-key" : "token";
        setAccess(way);
        // what was typed meanwhile stays
        setUrl((was) => was || formOf(d, way));
      })
      .catch((e) => open && setError(errorMessage(e)));
    return () => {
      open = false;
      newestForms();
    };
  }, [readForms, newestForms, setError]);

  // a server that knows no SSH takes a token only
  const way: Access = sshReady ? access : "token";
  const known = view !== null;
  useEffect(() => {
    if (known && !sshReady && defaults?.https)
      setUrl((was) => (was === defaults.ssh ? (defaults.https ?? "") : was));
  }, [known, sshReady, defaults]);

  const changeAccess = async (next: Access) => {
    setAccess(next);
    const typed = url.trim();
    if (!typed) return;
    try {
      const d = await readForms(typed);
      setUrl((was) => (was.trim() === typed ? formOf(d, next) : was));
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  // ---- the token ---------------------------------------------------------------------------------

  const readToken = useCallback(async () => {
    const listed = await ipc.secretsList(host.id).catch(() => []);
    setTokenSet(listed.some((s) => s.name === TOKEN_SECRET && s.set));
  }, [host.id]);
  useEffect(() => void readToken(), [readToken]);
  useSecretEntryDone(readToken);

  // ---- the jobs ----------------------------------------------------------------------------------

  const setup = (more: Partial<ipc.GitSetup>, address: string | null) =>
    ipc.gitSetup(host.id, {
      url: address,
      auth: null,
      hostKeys: [],
      // the versions are signed as here, and a name that is there already stays
      name: status?.identityError ? (defaults?.name ?? null) : null,
      email: status?.identityError ? (defaults?.email ?? null) : null,
      ...more,
    });

  const prepare = async (address: string, source: ipc.GitKeySource, newKey: boolean) => {
    const next = await ipc.gitPrepare(host.id, address, source, newKey);
    setEditing(false);
    setNotAdded(null);
    return next;
  };

  const goOn = () =>
    run("continue", async () => {
      const address = url.trim();
      if (address && way !== "token")
        return prepare(address, way === "mounted-key" ? "mounted" : "made", false);
      const next = await setup(address ? { auth: "token" } : {}, address || null);
      if (next) setEditing(false);
      return next;
    });

  const fingerprints = ssh?.scanned.map((k) => k.fingerprint) ?? [];
  const scan = fingerprints.join(" ");
  const accepted =
    ssh?.hostKeyAccepted || view?.hostKey === "published" || (scan !== "" && trusted === scan);
  /** What the button does: a key the forge does not publish is asked about by the app itself. */
  const mayCheck = fingerprints.length > 0 && (accepted || view?.hostKey === "mismatch");

  const check = (byItself = false) =>
    run("check", async () => {
      if (!ssh) return null;
      setNotAdded(null);
      setPatient(byItself);
      const mounted = shownKey(view!)?.source === "mounted";
      return setup(
        { auth: mounted ? "mounted-key" : "deploy-key", hostKeys: fingerprints },
        ssh.url,
      );
    });

  const add = async () => {
    let added = false;
    await run("add", async () => {
      const done = await ipc.gitKeyAdd(host.id);
      added = !done.line;
      setNotAdded(added ? null : done);
    });
    if (added) await check();
  };

  const scanAgain = (newKey: boolean) =>
    run(newKey ? "new-key" : "continue", async () => {
      if (!ssh) return null;
      const source = newKey ? "made" : (shownKey(view!)?.source ?? "made");
      return prepare(ssh.url, source, newKey);
    });

  const remove = () =>
    run("remove", async () => {
      const done = await ipc.gitRemove(host.id);
      if (!done) return null;
      setKeysLeft(done.keysLeft);
      return done.view;
    });

  const enterToken = () =>
    run("token", () => ipc.secretEnter(host.id, TOKEN_SECRET).then(() => {}));

  // ---- the forge ---------------------------------------------------------------------------------

  const key = view && shownKey(view);
  const toAdd = stage === "key" && key?.source === "made" ? key.public : null;
  useEffect(() => {
    setCanAdd(false);
    if (toAdd === null) return;
    let open = true;
    void ipc
      .gitCanAdd(host.id)
      .then((can) => open && setCanAdd(can))
      .catch(() => {});
    return () => {
      open = false;
    };
  }, [host.id, toAdd]);

  /** The page was opened: the first time this window is looked at again, one check comes by itself. */
  const checkOnReturn = useRef(false);
  const latest = useRef({ check, accepted, busy });
  latest.current = { check, accepted, busy };
  useEffect(() => {
    const back = () => {
      if (!checkOnReturn.current) return;
      checkOnReturn.current = false;
      if (latest.current.accepted && !latest.current.busy) void latest.current.check(true);
    };
    window.addEventListener("focus", back);
    return () => window.removeEventListener("focus", back);
  }, []);
  const openPage = (page: string) => {
    checkOnReturn.current = true;
    void openExternal(page);
  };

  // once what is set up works: the key it has is on record, and one that is of no use any more is
  // taken off the forge
  const worksWith =
    view && job === null && isSettled(view) ? (ssh?.key?.fingerprint ?? "no key") : null;
  useEffect(() => {
    if (worksWith === null) return;
    void ipc
      .gitTidy(host.id)
      .then((left) => left.length > 0 && setKeysLeft(left))
      .catch(() => {});
  }, [host.id, worksWith]);

  const shownError = git.error ?? git.readError;
  const { read } = git;
  const line = view && gitLine(view, patient);
  const first = ssh?.scanned[0];
  const site = view?.site ?? "your forge";
  const failed = status?.errorKind;
  const button = (label: string, test: string, onClick: () => void, off = false) => (
    <button
      type="button"
      className={BUTTON}
      disabled={busy || off}
      data-test={`server-git-${test}`}
      onClick={onClick}
    >
      {label}
    </button>
  );

  return (
    <div className="space-y-3" data-test="server-step-git">
      {stage === "loading" && !shownError && <p className={MUTED}>Loading…</p>}
      {shownError && (
        <div className="flex items-center justify-between gap-3">
          <p role="alert" className="text-[13px]" data-test="server-git-error">
            {shownError}
          </p>
          {git.readError && !git.error && (
            // (what was busy when it was last read holds nothing back here)
            <button
              type="button"
              className={BUTTON}
              data-test="server-git-reread"
              onClick={() => void read()}
            >
              Check again
            </button>
          )}
        </div>
      )}
      {line && !(stage === "form" && !linked && line.tone === "muted" && !busy) && (
        <GitLineText line={line} />
      )}
      {status?.step && status.step !== "key" && <Progress step={status.step} />}

      {stage === "form" && (
        <>
          <label className="block space-y-1">
            <span className={MUTED}>Repository</span>
            <input
              className={INPUT}
              value={url}
              spellCheck={false}
              placeholder="git@github.com:owner/repo.git"
              onChange={(e) => setUrl(e.target.value)}
              data-test="server-git-url"
            />
            <p className={HINT} data-test="server-git-url-hint">
              {url.trim() ? "The same repository as this vault." : "Versions stay on this server."}
            </p>
          </label>
          {url.trim() && (
            <div className="space-y-1">
              <span className={MUTED}>Access</span>
              <Dropdown
                value={way}
                options={[
                  ...(sshReady ? [{ value: "deploy-key", label: "Deploy key (recommended)" }] : []),
                  ...(sshReady && status?.keyFile
                    ? [{ value: "mounted-key", label: "Key file" }]
                    : []),
                  { value: "token", label: "Token" },
                ]}
                onChange={(next) => void changeAccess(next as Access)}
                ariaLabel="Access"
                className={`${DROPDOWN_SETTINGS_CLASS} w-full max-w-none`}
              />
              <p className={HINT} data-test="server-git-access-hint">
                {way === "deploy-key"
                  ? "Use a deploy key: it opens this repository only."
                  : way === "mounted-key"
                    ? "Use a deploy key, not your own key. Writer mounts it read-only."
                    : defaults?.tokenHint}
              </p>
              {!sshReady && (
                <p className={HINT} data-test="server-git-old">
                  {status?.sshReady === false
                    ? "This server has no SSH client. Update it."
                    : "Update the server to use a deploy key."}
                </p>
              )}
              {way === "token" && (
                <div className="flex items-center gap-2">
                  {button(
                    job === "token" ? "Opening…" : tokenSet ? "Replace token…" : "Enter token…",
                    "token",
                    () => void enterToken(),
                  )}
                  <span className={MUTED}>{tokenSet ? "Set" : "Not set"}</span>
                </div>
              )}
            </div>
          )}
          <div className="flex items-center justify-end gap-2">
            {(waits || linked) && button("Back", "form-back", () => setEditing(false))}
            {button(
              job === "continue" ? "Starting…" : "Continue",
              "continue",
              () => void goOn(),
              url.trim() ? way === "token" && !tokenSet : linked,
            )}
          </div>
        </>
      )}

      {stage === "key" && view && ssh && key && (
        <>
          {key.source === "made" ? (
            <div className="space-y-1">
              <span className={MUTED}>Deploy key</span>
              <div className="flex items-start gap-2 rounded-lg border border-[var(--border-subtle)] p-2">
                <code
                  data-selectable
                  className="min-w-0 flex-1 break-all text-[11px] text-[var(--text-primary)]"
                  data-test="server-git-key"
                >
                  {key.public.trim()}
                </code>
                <CopyButton text={key.public.trim()} label="Copy deploy key" />
              </div>
              <p className={HINT}>{view.addHint}</p>
            </div>
          ) : null}
          {first && (
            <div className="space-y-1" data-test="server-git-host-key">
              <p className={`${HINT} break-all`}>
                {ssh.host} · {first.algorithm} <span data-selectable>{first.fingerprint}</span>
                {view.hostKey === "published" && ` · the key ${site} publishes`}
              </p>
              {view.hostKey === "mismatch" && !ssh.hostKeyAccepted && (
                <p role="alert" className="text-[13px]">
                  This is not a key {site} publishes.
                </p>
              )}
              {view.hostKey === "unknown" && !ssh.hostKeyAccepted && (
                <div className="flex items-center justify-between gap-2">
                  <p className={HINT}>Compare it with your forge's.</p>
                  {button(
                    accepted ? "Trusted" : "Trust this key",
                    "trust",
                    () => setTrusted(scan),
                    Boolean(accepted),
                  )}
                </div>
              )}
            </div>
          )}
          {notAdded?.line && (
            <div className="flex items-center justify-between gap-2">
              <p role="alert" className="text-[13px]" data-test="server-git-not-added">
                {notAdded.line}
              </p>
              {notAdded.next === "token" &&
                button("Use a token", "use-token", () => {
                  setEditing(true);
                  void changeAccess("token");
                })}
              {notAdded.next === "new-key" &&
                button("Make a new key", "new-key", () => void scanAgain(true))}
            </div>
          )}
          <div className="flex flex-wrap items-center justify-end gap-2">
            {button("Change", "change", () => {
              setUrl(ssh.url);
              setEditing(true);
            })}
            {key.source === "made" &&
              view.keysPage &&
              button("Open deploy keys", "open-page", () => openPage(view.keysPage!))}
            {canAdd &&
              button(
                job === "add" ? "Adding…" : `Add it on ${site} for me`,
                "add",
                () => void add(),
                !accepted,
              )}
            {!first || failed === "host-key" || failed === "offline"
              ? button("Check again", "scan", () => void scanAgain(false))
              : button(
                  job === "check" ? "Checking…" : "Check and sync",
                  "check",
                  () => void check(),
                  !mayCheck,
                )}
          </div>
        </>
      )}

      {stage === "linked" && status && (
        <>
          <p className={MUTED} data-test="server-git-remote">
            {status.remote}
          </p>
          <div className="flex flex-wrap items-center justify-end gap-2">
            {button(
              job === "remove" ? "Removing…" : "Remove remote",
              "remove",
              () => void remove(),
            )}
            {button("Change", "change", () => {
              // (the server says where its `https` remote is without the scheme)
              const own = defaults?.https;
              const same = own?.includes(`//${status.remote}`) ? own : null;
              setUrl(ssh?.url ?? same ?? `https://${status.remote}`);
              if (status.auth) setAccess(status.auth);
              setEditing(true);
            })}
            {status.auth === "deploy-key" &&
              button("Make a new key", "new-key", () => void scanAgain(true))}
            {ssh && failed === "host-key" ? (
              <>{button("Check again", "scan", () => void scanAgain(false))}</>
            ) : (
              button("Sync now", "sync", () => void run("sync", () => ipc.gitSync(host.id)))
            )}
          </div>
        </>
      )}
      {key?.opensAccount && (
        <p role="alert" className="text-[13px]" data-test="server-git-account-key">
          This key opens your whole account. Use a deploy key.
        </p>
      )}
      <KeysLeft keys={keysLeft} onDismiss={() => setKeysLeft([])} />

      <div className="flex items-center justify-between gap-2 border-t border-[var(--line-subtler)] pt-3">
        <button type="button" className={LINK} onClick={onClose}>
          Close
        </button>
        <button type="button" className={BUTTON} data-test="server-git-next" onClick={onNext}>
          Next
        </button>
      </div>
    </div>
  );
}

/** What was looked at, and what is being looked at now. */
function Progress({ step }: { step: string }) {
  const at = ROWS.findIndex(([id]) => id === step);
  return (
    <ol className={`${HINT} flex gap-3`} data-test="server-git-progress">
      {ROWS.map(([id, label], i) => (
        <li
          key={id}
          aria-current={i === at ? "step" : undefined}
          className={i === at ? "text-[var(--text-primary)]" : ""}
        >
          {i < at ? `${label} ✓` : label}
        </li>
      ))}
    </ol>
  );
}
