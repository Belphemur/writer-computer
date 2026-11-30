import { useEffect } from "react";
import * as editorApi from "@/hooks/editor-api";
import { useEditorStore } from "@/stores/editor-store";
import { consumePendingAnchor, registerAnchorReveal } from "@/lib/pending-anchor";

/**
 * `[[x.base#View]]` and `[x](x.base#View)` leave the view name as the pending anchor of the base
 * path (the same hand-off headings use). On mount the tab takes it as its selected view; while
 * the tab is mounted it also registers the path's `AnchorReveal` (`lib/pending-anchor.ts`), so an
 * already-open base takes a new anchor by switching its view instead of leaving the anchor parked
 * for a later open (the deduped link open of `SPECs/link-activation-spec.md`).
 */
export function usePendingBaseView(path: string, tabId: string) {
  useEffect(() => {
    const view = consumePendingAnchor(path);
    if (view) editorApi.setBaseTabView(tabId, view);
  }, [path, tabId]);

  useEffect(() => {
    return registerAnchorReveal((anchorPath, anchor) => {
      const tab = useEditorStore.getState().tabs.find((candidate) => candidate.id === tabId);
      if (anchorPath !== path || !tab || tab.location.kind !== "base") return false;
      editorApi.setBaseTabView(tabId, anchor);
      return true;
    });
  }, [path, tabId]);
}
