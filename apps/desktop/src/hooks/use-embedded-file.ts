import { useEffect, useState } from "react";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import { useIndexChanged } from "@/hooks/use-index-changed";
import { INDEX_BUILDING_TEXT, isIndexBuildingError } from "@/lib/content-search";
import { resolveVaultLink } from "@/lib/link-activation";
import { errorMessage } from "@/lib/error-message";

export type EmbeddedFile =
  | { status: "loading" }
  | { status: "ready"; path: string }
  | { status: "missing" }
  /** Not found while the vault is still being indexed: it may be there. */
  | { status: "building" }
  | { status: "error"; message: string };

/**
 * Resolves the target of an embed (`![[x.base]]`, a drawing, a PDF, a chart; relative to the
 * embedding note) to an absolute path, for every one of them.
 * Until it is found it is resolved again whenever the index reports a change: a file created later,
 * or one the first scan had not reached, makes the embed appear. It listens from the start, so a
 * change that comes with the first answer is not lost. Failures are surfaced, never swallowed.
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
        if (!current) return;
        setState({
          key,
          value: isIndexBuildingError(e)
            ? { status: "building" }
            : { status: "error", message: errorMessage(e) },
        });
      },
    );
    return () => {
      current = false;
    };
  }, [key, target, notePath, attempt]);

  const file: EmbeddedFile = state?.key === key ? state.value : { status: "loading" };
  useIndexChanged(() => setAttempt((n) => n + 1), { enabled: file.status !== "ready" });
  return file;
}

/** What an embed says in place of its picture; `noun` is what it embeds ("Chart"). */
export function embeddedFileText(
  file: Exclude<EmbeddedFile, { status: "ready" }>,
  noun: string,
  target: string,
): string {
  switch (file.status) {
    case "loading":
      return `Loading ${target}`;
    case "missing":
      return `${noun} not found: ${target}`;
    case "building":
      return INDEX_BUILDING_TEXT;
    case "error":
      return file.message;
  }
}
