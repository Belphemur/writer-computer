import { useActiveTab, useActiveTabId, useOpenTabs } from "@/hooks/use-tabs";
import { pageKind } from "./page-kinds";
import { pageKindView } from "./page-kinds/views";
import { PageBody } from "./page-body";
import { EditorSearchOverlay } from "./editor-search-overlay";
import { EditorNoticeBanner } from "./editor-notice-banner";
import { useEffect, useRef, type ReactNode, type RefObject } from "react";
import { logger } from "@/lib/logger";
import { PAGE_KIND_ATTR, isPaneShown, pageSlotProps } from "@/lib/page-visibility";
import { registerOsDropTarget, useOsDrop } from "@/lib/os-drop";
import { editorOsDropTarget } from "./editor-image-insert";

/**
 * The one rule for page visibility: a tab's body is drawn only while its tab is active. The body
 * mounts every kept-alive tab, so each one sits in this slot, which takes an inactive page out of
 * the flow (`absolute inset-0 invisible pointer-events-none`, the active one `relative z-10 h-full` so it paints above) and out of focus and assistive
 * tech (`inert`) whatever the view does with `isActive` (which is only for its internals). A view that ignored
 * it (Tasks, Graph) once stayed drawn over the active tab. Every descendant is hidden too, with
 * `!important` (`**:invisible!`): `visibility: hidden` is inherited but a child may set `visible`
 * again, as Excalidraw's footer (`.zen-mode-visibility`) does, which once drew a drawing tab's
 * zoom and undo controls over every other tab.
 */
function PageSlot({
  kind,
  isActive,
  children,
}: {
  kind: string;
  isActive: boolean;
  children: ReactNode;
}) {
  return (
    <div
      {...pageSlotProps(kind, isActive)}
      className={
        isActive
          ? "relative z-10 h-full"
          : "absolute inset-0 invisible pointer-events-none **:invisible!"
      }
    >
      {children}
    </div>
  );
}

/** The kinds in the page body that are drawn: not inert and not `visibility: hidden`. */
function visibleKinds(body: HTMLElement): string[] {
  return [...body.querySelectorAll<HTMLElement>(`[${PAGE_KIND_ATTR}]`)]
    .filter((el) => isPaneShown(el) && getComputedStyle(el).visibility !== "hidden")
    .map((el) => el.getAttribute(PAGE_KIND_ATTR)!);
}

/** One debug line when the active page changes: what is mounted and what is drawn. Kinds only,
 *  never a path or a note name. */
function usePageActivationLog(
  bodyRef: RefObject<HTMLDivElement | null>,
  kind: string | null,
  tabId: string | null,
  index: number,
  count: number,
  mounted: string,
) {
  // Runs only when the active tab or the mounted set changes; the logger drops repeats.
  useEffect(() => {
    if (!kind || !bodyRef.current) return;
    const visible = visibleKinds(bodyRef.current).join(",");
    const line = `page activate: kind=${kind} tab=${index + 1} of ${count} mounted=${mounted} visible=${visible}`;
    logger.log("debug", "app", line);
  }, [bodyRef, kind, tabId, index, count, mounted]);
}

interface EditorAreaProps {
  showFooter?: boolean;
}

function EditorArea({ showFooter = true }: EditorAreaProps) {
  const activeTab = useActiveTab();
  const activeTabId = useActiveTabId();
  const tabs = useOpenTabs();
  const bodyRef = useRef<HTMLDivElement>(null);
  // The one mount rule: the active tab and every kept-alive one. Render and log read this list.
  const mountedTabs = tabs.filter((t) => t.id === activeTabId || pageKind(t.location).keepAlive);
  const mounted = mountedTabs.map((t) => t.location.kind).join(",");
  usePageActivationLog(
    bodyRef,
    activeTab?.location.kind ?? null,
    activeTabId,
    tabs.findIndex((t) => t.id === activeTabId),
    tabs.length,
    mounted,
  );
  useOsDrop();
  useEffect(() => registerOsDropTarget(editorOsDropTarget), []);

  return (
    <div className="relative h-full overflow-clip">
      <PageBody ref={bodyRef}>
        {mountedTabs.map((tab) => {
          const isActive = tab.id === activeTabId;
          const Component = pageKindView(tab.location).Component as React.ComponentType<{
            location: typeof tab.location;
            isActive: boolean;
            tabId: string;
          }>;
          return (
            <PageSlot key={tab.id} kind={tab.location.kind} isActive={isActive}>
              <Component location={tab.location} isActive={isActive} tabId={tab.id} />
            </PageSlot>
          );
        })}
      </PageBody>
      {showFooter && activeTab
        ? pageKindView(activeTab.location).renderFooter?.(activeTab.location)
        : null}
      <EditorSearchOverlay />
      <EditorNoticeBanner />
    </div>
  );
}

export { EditorArea };
