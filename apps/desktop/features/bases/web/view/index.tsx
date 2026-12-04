import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { filterResult } from "../lib/row-search";
import { registerSearch } from "../lib/search-controller";
import { viewChoices, viewNames, viewOfResult } from "../lib/grid";
import { listBaseViews, subscribeBaseViews, type BaseViewProps } from "../lib/view-registry";
import * as editorApi from "@/hooks/editor-api";
import { getFileName } from "@/lib/paths";
import type { BaseLocation } from "@/components/editor-area/page-kinds/base";
import { BaseToolbar } from "./base-toolbar";
import "./builtin-views";
import { ConfigMenus } from "./config-menus";
import type { MenuContext } from "./menu-context";
import { useBaseConfig } from "./use-base-config";
import { useBaseEdits } from "./use-base-edits";
import { useBaseQuery } from "./use-base-query";
import { useCellActions } from "./use-cell-actions";
import { usePendingBaseView } from "./use-pending-view";
import { SearchBox } from "./search-box";
import { BaseViewBody, extrasFor } from "./view-content";

/** Table view of a `.base` file: the tab body of the `base` page kind. */
export function BaseView({
  location,
  isActive,
  tabId,
}: {
  location: BaseLocation;
  isActive: boolean;
  tabId: string;
}) {
  const { state, refresh, reload } = useBaseQuery({
    source: { kind: "file", path: location.path },
    view: location.view,
    isActive,
    extras: extrasFor,
  });
  // The search filter is this tab's own, transient state: never written to the `.base`, gone with
  // the tab, and for the base it was typed on only (another base in the tab starts clean). It
  // narrows the result here, once, so every view type and the cell edits (which address rows by
  // index) see the same rows.
  const [search, setSearch] = useState({ path: location.path, query: "" });
  const query = search.path === location.path ? search.query : "";
  const onQuery = useCallback(
    (q: string) => setSearch((s) => (s.query === q ? s : { path: location.path, query: q })),
    [location.path],
  );
  const searchRef = useRef<HTMLInputElement>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const shownColumns = state.result ? Math.min(state.shown, state.result.columns.length) : 0;
  const visible = useMemo(
    () => (state.result ? filterResult(state.result, shownColumns, query) : null),
    [state.result, shownColumns, query],
  );
  useEffect(
    () =>
      isActive
        ? registerSearch({
            focus: () => {
              searchRef.current?.focus();
              searchRef.current?.select();
            },
          })
        : undefined,
    [isActive],
  );
  const edits = useBaseEdits({ result: visible, fullResult: state.result, refresh });
  const actions = useCellActions(edits.notify);
  const configApi = useBaseConfig({ path: location.path, reload, notify: edits.notify });
  usePendingBaseView(location.path, tabId);
  // Re-render when a view type is (un)registered, e.g. a plugin is disabled.
  useSyncExternalStore(subscribeBaseViews, listBaseViews, listBaseViews);

  const { document, result } = state;
  const names = useMemo(
    () =>
      result && result.availableViews.length > 0 ? result.availableViews : viewNames(document),
    [result, document],
  );
  const choices = useMemo(() => viewChoices(names, document), [names, document]);
  const view = viewOfResult(document, result);
  const title = getFileName(location.path);
  const viewIndex = result?.view.index ?? null;
  const viewType = result?.view.type || view?.type || "table";
  const viewConfig = useMemo(
    () => configApi.viewConfig(viewIndex, view),
    [configApi, viewIndex, view],
  );
  const menuContext: MenuContext | null =
    document && view && viewIndex !== null
      ? {
          path: location.path,
          tabId,
          document,
          view,
          viewIndex,
          result,
          shown: result ? Math.min(state.shown, result.columns.length) : 0,
          apply: configApi.apply,
          notify: edits.notify,
        }
      : null;
  const editYaml = () =>
    editorApi
      .openFileAsTextInNewTab(location.path)
      .catch((e) =>
        edits.notify(
          "error",
          `Could not open ${location.path}: ${e instanceof Error ? e.message : String(e)}`,
        ),
      );
  const viewProps: BaseViewProps | null = visible
    ? {
        path: location.path,
        result: visible,
        shown: shownColumns,
        view,
        viewIndex,
        document,
        label: title,
        actions,
        config: viewConfig,
      }
    : null;
  const selected = location.view ?? result?.view.name ?? names[0];

  return (
    <div
      ref={bodyRef}
      tabIndex={-1}
      data-base-view={location.path}
      className="relative flex h-full min-h-0 flex-col outline-none"
    >
      <BaseToolbar
        views={choices}
        selected={selected}
        onSelect={(name) => editorApi.setBaseTabView(tabId, name)}
        counts={
          visible && result
            ? {
                shown: visible.rows.length,
                matched: visible === result ? result.totalMatched : result.rows.length,
                ...(visible === result ? {} : { search: true }),
              }
            : null
        }
        search={
          <SearchBox
            ref={searchRef}
            key={location.path}
            onQuery={onQuery}
            onLeave={() => bodyRef.current?.focus()}
          />
        }
        querying={state.querying}
        onEditYaml={editYaml}
        menus={menuContext ? <ConfigMenus ctx={menuContext} config={viewConfig} /> : null}
      />
      <BaseViewBody
        state={state}
        title={title}
        viewProps={viewProps}
        viewType={viewType}
        edits={edits}
        onEditYaml={editYaml}
        noMatches={visible !== null && visible !== result && visible.rows.length === 0}
      />
    </div>
  );
}
