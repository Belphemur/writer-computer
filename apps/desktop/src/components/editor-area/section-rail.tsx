import { useRef, useState, type CSSProperties, type RefObject } from "react";
import type { EditorView } from "@codemirror/view";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { useDocumentHeadings, type DocumentHeading } from "@/hooks/use-document-headings";
import { ScrollFade } from "@/components/scroll-fade";
import { SurfaceCard } from "@/components/surface-card";
import { useActiveHeadings } from "./use-active-headings";
import { useEscKey } from "./use-esc-key";
import { useMountTransition } from "./use-mount-transition";
import { menuPointFromEvent, showNativeContextMenu } from "./editor-context-menu";
import { EDITOR_SCROLLBAR_GUTTER } from "./editor-scroll-container";
import { scrollPosToSafeTop } from "./editor-scroll";
import "./section-rail.css";

// Every tick is the same width; the active one is told apart by opacity alone.
const TICK_WIDTH = 8;
const TICK_HEIGHT = 1;
const TICK_GAP = 6;
// Below this many headings the rail is noise: a short note needs no map.
const MIN_HEADINGS = 5;
const RAIL_EDGE_INSET = 0;
const RAIL_INNER_WIDTH = TICK_WIDTH + 2;
const RAIL_ZONE_WIDTH = RAIL_EDGE_INSET + RAIL_INNER_WIDTH;
const POPOVER_WIDTH = 260;
const POPOVER_EDGE_INSET = RAIL_EDGE_INSET;
const POPOVER_TRANSITION_MS = 180;

interface SectionRailProps {
  filePath: string;
  view: EditorView | null;
  scrollContainerRef: RefObject<HTMLDivElement | null>;
}

function buildHeadingLink(heading: DocumentHeading) {
  return `[${heading.text}](#${heading.slug})`;
}

function handleContextMenu(event: React.MouseEvent, heading: DocumentHeading) {
  event.preventDefault();
  event.stopPropagation();
  void showNativeContextMenu(
    [
      {
        kind: "item",
        id: "copy-heading-link",
        text: "Copy heading link",
        action: () => {
          void writeText(buildHeadingLink(heading));
        },
      },
    ],
    menuPointFromEvent(event),
  );
}

export function SectionRail({ filePath, view, scrollContainerRef }: SectionRailProps) {
  const headings = useDocumentHeadings(filePath);
  const { activeIndex } = useActiveHeadings(view, scrollContainerRef, headings);
  const [isOpen, setIsOpen] = useState(false);
  const { shouldRender, phase } = useMountTransition(isOpen, POPOVER_TRANSITION_MS);
  useEscKey(isOpen, () => setIsOpen(false));

  const railZoneRef = useRef<HTMLDivElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);

  // Move-between rail and popover keeps the popover open; leaving to
  // anywhere else closes. Crucial because the popover overlaps the rail
  // x-range — we still need an explicit relatedTarget check to bridge.
  const handleRailLeave = (event: React.MouseEvent<HTMLDivElement>) => {
    const next = event.relatedTarget;
    if (next instanceof Node && popoverRef.current?.contains(next)) return;
    setIsOpen(false);
  };

  const handlePopoverLeave = (event: React.MouseEvent<HTMLDivElement>) => {
    const next = event.relatedTarget;
    if (next instanceof Node && railZoneRef.current?.contains(next)) return;
    setIsOpen(false);
  };

  const handleTickClick = (heading: DocumentHeading) => {
    const scroller = scrollContainerRef.current;
    if (!view || !scroller) return;
    scrollPosToSafeTop(view, scroller, heading.pos, "auto");
  };

  if (headings.length < MIN_HEADINGS) return null;

  const tickStackHeight =
    headings.length * TICK_HEIGHT + Math.max(0, headings.length - 1) * TICK_GAP;

  return (
    <div
      className="pointer-events-none absolute inset-y-0 z-20"
      style={{
        right: EDITOR_SCROLLBAR_GUTTER,
        width: POPOVER_EDGE_INSET + POPOVER_WIDTH,
      }}
    >
      <div
        ref={railZoneRef}
        className="pointer-events-auto absolute right-0 top-1/2 -translate-y-1/2"
        style={{ width: RAIL_ZONE_WIDTH, height: tickStackHeight }}
        onMouseEnter={() => setIsOpen(true)}
        onMouseLeave={handleRailLeave}
      >
        <ScrollFade
          alwaysFade
          fadeSize="48px"
          className="pointer-events-none absolute left-0 right-0 top-1/2 h-[70vh] -translate-y-1/2 overflow-hidden"
        >
          <nav
            className="section-rail-ticks absolute top-1/2 flex flex-col"
            data-open={isOpen ? "true" : "false"}
            style={{
              right: RAIL_EDGE_INSET,
              width: RAIL_INNER_WIDTH,
              gap: TICK_GAP,
              color: "var(--text-primary, currentColor)",
              pointerEvents: "none",
            }}
            aria-label="Document sections"
          >
            {headings.map((heading, i) => {
              const isActive = i === activeIndex;
              const tickStyle: CSSProperties = {
                width: TICK_WIDTH,
                height: TICK_HEIGHT,
                background: "currentColor",
                opacity: isActive ? 1 : 0.35,
                transition: "opacity 300ms ease-in",
                pointerEvents: "auto",
              };
              return (
                <button
                  key={`${heading.line}-${i}`}
                  type="button"
                  className="section-rail-tick block cursor-default border-0 bg-transparent p-0"
                  style={tickStyle}
                  title={heading.text}
                  aria-label={heading.text}
                  onMouseDown={(event) => event.preventDefault()}
                  onClick={() => handleTickClick(heading)}
                  onContextMenu={(event) => handleContextMenu(event, heading)}
                />
              );
            })}
          </nav>
        </ScrollFade>
      </div>

      {shouldRender && (
        <SurfaceCard
          ref={popoverRef}
          className="section-rail-popover pointer-events-auto absolute overflow-hidden"
          data-state={phase}
          style={{
            top: "50%",
            right: POPOVER_EDGE_INSET,
            width: POPOVER_WIDTH,
          }}
          onMouseEnter={() => setIsOpen(true)}
          onMouseLeave={handlePopoverLeave}
        >
          <ScrollFade
            axis="vertical"
            fadeSize="20px"
            className="scrollbar-none max-h-[70vh] overflow-y-auto px-4 py-3"
          >
            <ul className="flex flex-col" style={{ gap: 4 }}>
              {headings.map((heading, i) => {
                const isActive = i === activeIndex;
                return (
                  <li key={`${heading.line}-${i}`}>
                    <button
                      type="button"
                      className={`section-rail-popover-row block w-full cursor-default truncate border-0 bg-transparent p-0 text-left${
                        isActive ? " is-active" : ""
                      }`}
                      style={{
                        fontSize: 13,
                        letterSpacing: "-0.01em",
                        lineHeight: 1.5,
                      }}
                      onMouseDown={(event) => event.preventDefault()}
                      onClick={() => handleTickClick(heading)}
                      onContextMenu={(event) => handleContextMenu(event, heading)}
                    >
                      {heading.text}
                    </button>
                  </li>
                );
              })}
            </ul>
          </ScrollFade>
        </SurfaceCard>
      )}
    </div>
  );
}
