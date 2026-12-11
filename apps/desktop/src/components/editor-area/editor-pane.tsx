import type { EditorView } from "@codemirror/view";
import { ProseMarkEditor } from "./prosemark-editor";
import { PropertiesPanel } from "./properties-panel";
import { EditorScrollContainer } from "./editor-scroll-container";
import { EditorSearchOverview } from "./editor-search-overview";
import { SectionRail } from "./section-rail";
import { useCloseEditorSearchWhenInactive } from "./use-close-editor-search-when-inactive";
import { nonEmptyRanges, updateSelections } from "@/hooks/editor-api";
import { useIsFileLoading } from "@/hooks/use-tabs";
import { useZoomGestures } from "@/hooks/use-zoom-gestures";
import { noteZoomGestures } from "@/hooks/zoom-api";
import { memo, useCallback, useEffect, useRef, useState } from "react";

const SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

function AsciiSpinner() {
  const [frame, setFrame] = useState(0);
  useEffect(() => {
    const id = setInterval(() => setFrame((f) => (f + 1) % SPINNER_FRAMES.length), 80);
    return () => clearInterval(id);
  }, []);
  return <span>{SPINNER_FRAMES[frame]}</span>;
}

interface EditorPaneProps {
  path: string;
  isActive: boolean;
}

export const EditorPane = memo(function EditorPane({ path, isActive }: EditorPaneProps) {
  const isLoading = useIsFileLoading(path);
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const [editorView, setEditorView] = useState<EditorView | null>(null);
  useCloseEditorSearchWhenInactive(isActive);
  // A pane becoming active re-asserts its own view's selection into the store mirror: the mirror
  // is per path, but the editors are per tab, so the twin tab of the same note must not ship
  // what the other (now hidden) editor held.
  useEffect(() => {
    if (!isActive || !editorView) return;
    updateSelections(path, nonEmptyRanges(editorView.state.selection));
  }, [isActive, editorView, path]);

  // Pinch and Cmd+scroll zoom the note text (no `scroll` handler: a plain wheel scrolls); the
  // active note only. The zoom keeps the reading position itself (`./note-zoom.ts`).
  useZoomGestures(scrollContainerRef, noteZoomGestures, isActive && !isLoading);

  const getScrollContainer = useCallback(() => scrollContainerRef.current, []);

  if (isLoading) {
    return (
      <div className="relative h-full">
        <div className="flex h-full items-center justify-center text-[13px] text-[var(--text-muted)]">
          <AsciiSpinner />
        </div>
      </div>
    );
  }

  return (
    <div data-pane className="relative h-full">
      <EditorScrollContainer ref={scrollContainerRef} footer>
        <div
          className="mx-auto w-full"
          style={{
            maxWidth: "var(--writer-editor-outer-width)",
            boxSizing: "border-box",
            paddingTop: "var(--writer-editor-top-padding)",
            paddingLeft: "var(--writer-editor-side-padding)",
            paddingRight: "var(--writer-editor-side-padding)",
          }}
        >
          <PropertiesPanel filePath={path} />
        </div>
        <ProseMarkEditor
          filePath={path}
          getScrollContainer={getScrollContainer}
          autoFocus={isActive}
          onViewChange={setEditorView}
        />
      </EditorScrollContainer>
      <SectionRail filePath={path} view={editorView} scrollContainerRef={scrollContainerRef} />
      {isActive && <EditorSearchOverview scrollContainerRef={scrollContainerRef} />}
    </div>
  );
});
