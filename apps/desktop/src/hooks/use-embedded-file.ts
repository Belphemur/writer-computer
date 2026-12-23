import { useEffect, useState } from "react";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import { useIndexChanged } from "@/hooks/use-index-changed";
import { resolveVaultLink } from "@/lib/link-activation";
import { errorMessage } from "@/lib/error-message";

export type EmbeddedFile =
  | { status: "loading" }
  | { status: "ready"; path: string }
  | { status: "missing" }
  | { status: "error"; message: string };

/**
 * Resolves the target of an embed, `![[x.base]]` or `![[x.chart]]` (relative to the embedding note),
 * to an absolute path.
 * A missing file is a state, not an error: it re-resolves when the index reports a change, so
 * creating the file makes the embed appear. Resolution failures are surfaced, never swallowed.
 */
export function useEmbeddedFile(target: string, notePath: string | undefined): EmbeddedFile {
  const [state, setState] = useState<{ key: string; value: EmbeddedFile } | null>(null);
  const [attempt, setAttempt] = useState(0);
  const key = `${notePath ?? ""}\0${target}`;

  useEffect(() => {
    let current = true;
    const root = getWorkspaceRoot();
    if (!root) {
      setState({ key, value: { status: "error", message: "No workspace is open" } });
      return;
    }
    resolveVaultLink(target, notePath ?? null).then(
      (result) => {
        if (!current) return;
        setState({
          key,
          value:
            result.kind === "internal"
              ? { status: "ready", path: result.path }
              : { status: "missing" },
        });
      },
      (e) => {
        if (current) setState({ key, value: { status: "error", message: errorMessage(e) } });
      },
    );
    return () => {
      current = false;
    };
  }, [key, target, notePath, attempt]);

  const missing = state?.key === key && state.value.status === "missing";
  useIndexChanged(() => setAttempt((n) => n + 1), missing);

  return state?.key === key ? state.value : { status: "loading" };
}
