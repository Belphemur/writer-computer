import { useCallback, useEffect, useState } from "react";
import { SettingRows } from "@/components/settings-panel/setting-rows";
import { BUTTON, ROW } from "@/components/settings-panel/secret-form";
import { appliesHere, FEATURE_SETTINGS } from "@/lib/settings-schema";
import { secretErrorText, type SecretApproval, tauriSecretsClient } from "@/lib/secrets-client";
import manifest from "../feature.json";
import { Folders } from "./folders-section";

/** The projects the user chose "Always allow" for, each revocable (the next run asks again). Only
 *  online runs that use no secret can be allowed this way (`*`): a run that uses a secret is
 *  allowed once at a time, and a skill's own "Always allow" is on the Skills page (ADR 2026-12-02,
 *  addendum 3). */
function Approvals() {
  const [rows, setRows] = useState<SecretApproval[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(async () => {
    try {
      setRows(await tauriSecretsClient.approvals());
      setError(null);
    } catch (e) {
      setError(secretErrorText(e));
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);

  async function revoke(r: SecretApproval) {
    let failed: string | null = null;
    try {
      await tauriSecretsClient.revokeApproval(r.secret, r.project);
    } catch (e) {
      failed = secretErrorText(e);
    }
    await load();
    // after the read, which clears the error of the last one
    if (failed) setError(failed);
  }

  return (
    <div data-python-approvals>
      <h3 className="mb-2 mt-4 text-[13px] font-medium text-[var(--text-muted)]">Always allowed</h3>
      {error && (
        <div role="alert" className="mb-2 text-[13px] text-red-500">
          {error}
        </div>
      )}
      <div className="overflow-hidden rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)]">
        {rows === null || rows.length === 0 ? (
          <div
            data-python-approvals-empty
            className="px-4 py-3.5 text-[13px] text-[var(--text-muted)]"
          >
            None.
          </div>
        ) : (
          rows.map((r, i) => (
            <div
              key={`${r.secret}\u0000${r.project}`}
              data-python-approval={r.secret}
              className={`${ROW}${i === 0 ? "" : " border-t border-[var(--line-subtler)]"}`}
            >
              <div className="min-w-0 flex-1">
                <div className="truncate font-mono text-[13px] text-[var(--text-primary)]">
                  {r.secret === "*" ? "Runs without secrets" : r.secret}
                </div>
                <div className="truncate text-[12px] text-[var(--text-muted)]" title={r.project}>
                  {r.project}
                </div>
              </div>
              <button
                type="button"
                className={BUTTON}
                aria-label={`Revoke ${r.secret} in ${r.project}`}
                onClick={() => void revoke(r)}
              >
                Revoke
              </button>
            </div>
          ))
        )}
      </div>
    </div>
  );
}

/** The Python sandbox page: the settings of its fragment, then the per-project approvals and the folders. */
export default function PythonSection() {
  const defs = (FEATURE_SETTINGS[manifest.id] ?? []).filter((d) => appliesHere(d));
  return (
    <>
      {defs.length > 0 && <SettingRows defs={defs} />}
      <Approvals />
      <Folders />
    </>
  );
}
