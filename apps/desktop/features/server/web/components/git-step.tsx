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
import {
  gitLine,
  hostKeyWaits,
  isBusy,
  isRemote,
  keyWaits,
  NEXT_TOKEN_SECRET,
  shownKey,
  TOKEN_SECRET,
} from "../lib/git-state";
import { BUTTON, INPUT, LINK, MUTED } from "../lib/ui";
import { useServerGit } from "../hooks/use-server-git";
import { showKeysLeft, type GitJob } from "../stores/server-git-store";
import { GitLineText, KeysLeft } from "./git-row";

const HINT = "text-[12px] text-[var(--text-muted)]";

const ROWS = [
  ["host-key", "Host key"],
  ["read", "Read"],
  ["write", "Write"],
  ["sync", "Sync"],
] as const;

type Access = ipc.GitAuth;

const formOf = (d: ipc.GitDefaults, way: Access) => (way === "token" ? d.https : d.ssh) ?? "";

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
  const { view, job } = git;
  /** The remote of the vault in this window, and who signs its versions. */
  const [own, setOwn] = useState<ipc.GitDefaults | null>(null);
  /** The same of the address that was typed. */
  const [typedForms, setTypedForms] = useState<ipc.GitDefaults | null>(null);
  const defaults = typedForms ?? own;
  const [formError, setFormError] = useState<string | null>(null);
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

  /** The access the user chose last: an answer to an earlier choice changes nothing. */
  const [newestChoice] = useState(() => newestQuestion());
  const chosen = useRef<Access | null>(null);

  useEffect(() => {
    let open = true;
    void ipc
      .gitDefaults(null)
      .then((d) => {
        if (!open) return;
        setOwn(d);
        // what was chosen and typed meanwhile stays
        const way = chosen.current ?? (d.deployKey ? "deploy-key" : "token");
        setAccess(way);
        setUrl((was) => was || formOf(d, way));
      })
      .catch((e) => open && setFormError(errorMessage(e)));
    return () => {
      open = false;
      newestChoice();
    };
  }, [newestChoice]);

  // a server that knows no SSH takes a token only
  const way: Access = sshReady ? access : "token";
  const known = view !== null;
  useEffect(() => {
    if (known && !sshReady && defaults?.https)
      setUrl((was) => (was === defaults.ssh ? (defaults.https ?? "") : was));
  }, [known, sshReady, defaults]);

  const changeAccess = async (next: Access) => {
    const isNewest = newestChoice();
    chosen.current = next;
    setAccess(next);
    const typed = url.trim();
    if (!typed) return;
    try {
      const d = await ipc.gitDefaults(typed);
      if (!isNewest()) return;
      setTypedForms(d);
      setUrl((was) => (was.trim() === typed ? formOf(d, next) : was));
      setFormError(null);
    } catch (e) {
      if (isNewest()) setFormError(errorMessage(e));
    }
  };

  // ---- the token ---------------------------------------------------------------------------------

  const readToken = useCallback(async () => {
    const listed = await ipc.secretsList(host.id).catch(() => []);
    const names = [TOKEN_SECRET, NEXT_TOKEN_SECRET];
    setTokenSet(listed.some((s) => names.includes(s.name) && s.set));
  }, [host.id]);
  useEffect(() => void readToken(), [readToken]);
  useSecretEntryDone(readToken);

  // ---- the jobs ----------------------------------------------------------------------------------

  const run = (name: GitJob, work: () => Promise<ipc.GitView | null | void>) => {
    setFormError(null);
    return git.run(name, work);
  };

  const setup = (more: Partial<ipc.GitSetup>, address: string | null) =>
    ipc.gitSetup(host.id, {
      url: address,
      auth: null,
      hostKeys: [],
      byItself: false,
      // the versions are signed as here, and a name that is there already stays
      name: status?.identityError ? (own?.name ?? null) : null,
      email: status?.identityError ? (own?.email ?? null) : null,
      ...more,
    });

  /** `ofUser`: the address is the one they confirmed in the form, not one that only the server says. */
  const prepare = async (
    address: string,
    source: ipc.GitKeySource,
    newKey: boolean,
    ofUser: boolean,
  ) => {
    const next = await ipc.gitPrepare(host.id, address, source, newKey, ofUser);
    setEditing(false);
    setNotAdded(null);
    return next;
  };

  /** The remote and its key go, on the user's yes to the app. */
  const unlink = async () => {
    const done = await ipc.gitRemove(host.id);
    if (!done) return null;
    showKeysLeft(host.id, done.keysLeft);
    setEditing(false);
    setNotAdded(null);
    setUrl("");
    return done.view;
  };

  const goOn = () =>
    run("continue", async () => {
      const address = url.trim();
      if (address && way !== "token")
        return prepare(address, way === "mounted-key" ? "mounted" : "made", false, true);
      if (!address && (linked || waits)) {
        const alone = await unlink();
        // (one with a remote has its versions already)
        if (!alone || linked) return alone;
      }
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

  const checkKey = async (byItself: boolean) => {
    if (!ssh) return null;
    setNotAdded(null);
    setPatient(byItself);
    const mounted = shownKey(view!)?.source === "mounted";
    return setup(
      { auth: mounted ? "mounted-key" : "deploy-key", hostKeys: fingerprints, byItself },
      ssh.url,
    );
  };
  const check = (byItself = false) => run("check", () => checkKey(byItself));

  /** One job with its check: closing the dialog in between ends neither. */
  const add = () =>
    run("add", async () => {
      if (!ssh || !toAdd) return null;
      // null: they said no to the app
      const done = await ipc.gitKeyAdd(host.id, ssh.url, toAdd);
      if (done && !done.line) return checkKey(false);
      setNotAdded(done);
      return null;
    });

  const scanAgain = (newKey: boolean) =>
    run(newKey ? "new-key" : "continue", async () => {
      if (!ssh) return null;
      const source = newKey ? "made" : (shownKey(view!)?.source ?? "made");
      return prepare(ssh.url, source, newKey, false);
    });

  const remove = () => run("remove", unlink);

  /** The token in use stays until the new one is seen to work. An older server has one place only. */
  const enterToken = () => {
    const name = status?.sshReady == null ? TOKEN_SECRET : NEXT_TOKEN_SECRET;
    return run("token", () => ipc.secretEnter(host.id, name).then(() => {}));
  };

  /** No repository is an answer too: the versions begin on the server, also when it is not waited for. */
  const next = () => {
    const alone = stage === "form" && !waits && status?.kind === "not-set-up" && !url.trim();
    if (alone && !busy && (own || formError)) void goOn();
    onNext();
  };

  // ---- the forge ---------------------------------------------------------------------------------

  const key = view && shownKey(view);
  const toAdd = stage === "key" && key?.source === "made" ? key.public.trim() : null;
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

  const shownError = formError ?? git.error ?? git.readError;
  const { read } = git;
  const line = view && gitLine(view, patient);
  const scanned = ssh?.scanned ?? [];
  const site = view?.site ?? "your forge";
  const repo = view?.repo ?? "this repository";
  const sameAsHere = url.trim() !== "" && [own?.ssh, own?.https].includes(url.trim());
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
          {git.readError && !git.error && !formError && (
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
            {(sameAsHere || !url.trim()) && (
              <p className={HINT} data-test="server-git-url-hint">
                {url.trim()
                  ? "The same repository as this vault."
                  : "Versions stay on this server."}
              </p>
            )}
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
              url.trim() !== "" && way === "token" && !tokenSet,
            )}
          </div>
        </>
      )}

      {stage === "key" && view && ssh && key && (
        <>
          {key.source === "made" ? (
            <div className="space-y-1">
              <span className={MUTED} data-test="server-git-key-for">
                Deploy key for {repo}
              </span>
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
          {scanned.length > 0 && (
            // every key of the host: what is not shown here is not accepted
            <div className="space-y-1" data-test="server-git-host-key">
              <ul className={`${HINT} break-all`}>
                {scanned.map(({ algorithm, fingerprint }) => (
                  <li key={fingerprint}>
                    {ssh.host} · {algorithm} <span data-selectable>{fingerprint}</span>
                    {(view.hostKey === "published" || view.hostKey === "mismatch") &&
                      ` · ${view.unpublished.includes(fingerprint) ? "not " : ""}published by ${site}`}
                  </li>
                ))}
              </ul>
              {view.hostKey === "mismatch" && !ssh.hostKeyAccepted && (
                <p role="alert" className="text-[13px]">
                  {scanned.length === 1
                    ? `This is not a key ${site} publishes.`
                    : `Not all of these are keys ${site} publishes.`}
                </p>
              )}
              {view.hostKey === "unknown" && !ssh.hostKeyAccepted && (
                <div className="flex items-center justify-between gap-2">
                  <p className={HINT}>
                    Compare {scanned.length === 1 ? "it" : "each"} with your forge's.
                  </p>
                  {button(
                    accepted
                      ? "Trusted"
                      : scanned.length === 1
                        ? "Trust this key"
                        : "Trust these keys",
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
            {button(
              job === "remove" ? "Removing…" : linked ? "Remove remote" : "Cancel",
              "remove",
              () => void remove(),
            )}
            {button("Change", "change", () => {
              setUrl(ssh.url);
              setEditing(true);
            })}
            {ssh.verified &&
              !ssh.nextKey &&
              notAdded?.next !== "new-key" &&
              button("Make a new key", "new-key", () => void scanAgain(true))}
            {key.source === "made" &&
              view.keysPage &&
              button("Open deploy keys", "open-page", () => openPage(view.keysPage!))}
            {canAdd &&
              button(
                job === "add" ? "Adding…" : `Add it to ${repo} for me`,
                "add",
                () => void add(),
                !accepted,
              )}
            {scanned.length === 0 || failed === "host-key" || failed === "offline"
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
              const same = own?.https && isRemote(own.https, status.remote!) ? own.https : null;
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
      <KeysLeft keys={git.keysLeft} onDismiss={git.dismiss} />

      <div className="flex items-center justify-between gap-2 border-t border-[var(--line-subtler)] pt-3">
        <button type="button" className={LINK} onClick={onClose}>
          Close
        </button>
        <button type="button" className={BUTTON} data-test="server-git-next" onClick={next}>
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
