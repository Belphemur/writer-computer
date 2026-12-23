import type { EditorView } from "@codemirror/view";
import { useEffect, useState } from "react";
import { embeddedFileText, useEmbeddedFile } from "@/hooks/use-embedded-file";
import { drawingsHandledNatively } from "@/lib/drawing-files";
import { activateLink, embedLinkProps, type LinkTarget } from "@/lib/link-activation";
import { logger } from "@/lib/logger";
import { readFile } from "@/lib/tauri";
import { useDiskStore } from "../disk-sync";
import { renderSvg } from "../lib/export-svg";
import { openDrawingFullscreen } from "./drawing-fullscreen";

/** The picture of `path`, or why there is none. */
type Drawn = { path: string; src?: string; error?: string };

/**
 * A drawing shown in a note (ADR 2026-11-18, point 6): the live SVG of the file, redrawn when
 * the file changes (`disk-sync`, or a save of Writer's own) and cached by content hash
 * (`renderSvg`), as an `<img>` of a data URL: a picture can run no script and the CSP already
 * allows `data:` images. A click or Enter opens the drawing full screen, read-only with an Edit
 * button (`drawing-fullscreen.tsx`, the shared shell of `@/lib/fullscreen-overlay`); the note keeps
 * showing the picture. Middle click and Cmd/Ctrl+click open a new tab like any link. With the
 * drawings handed to the Obsidian plugin there is no canvas of ours: a click opens the drawing's
 * tab, as before.
 */
export function DrawingEmbed({
  target,
  notePath,
  view,
}: {
  target: string;
  notePath: string;
  /** The editor that shows it: the full screen closes with it. */
  view: EditorView;
}) {
  const file = useEmbeddedFile(target, notePath);
  const path = file.status === "ready" ? file.path : null;
  const [drawn, setDrawn] = useState<Drawn | null>(null);
  const version = useDiskStore((s) =>
    path ? (s.views[path]?.version ?? 0) + (s.views[path]?.saves ?? 0) : 0,
  );
  const dark = document.documentElement.getAttribute("data-theme") === "dark";

  useEffect(() => {
    if (!path) return;
    useDiskStore.getState().track(path);
    return () => useDiskStore.getState().forget(path);
  }, [path]);

  useEffect(() => {
    if (!path) return;
    let live = true;
    readFile(path)
      .then((file) => renderSvg(path, file.content, dark))
      .then(
        (markup) => {
          const src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(markup)}`;
          if (live) setDrawn({ path, src });
        },
        (e: unknown) => {
          logger.warn("excalidraw", `an embedded drawing did not render: ${String(e)}`);
          if (live) setDrawn({ path, error: "The drawing could not be shown" });
        },
      );
    return () => {
      live = false;
    };
  }, [path, version, dark]);

  const picture = drawn?.path === path ? drawn : null; // never the last target's
  if (path !== null && picture?.src) {
    const link: LinkTarget = { kind: "file", path };
    // a plain click opens the full screen; every other gesture is the shared link's
    const open = () =>
      drawingsHandledNatively() ? openDrawingFullscreen(path, view) : activateLink(link, "current");
    return (
      <div
        data-drawing-embed
        aria-label={`Drawing ${target}`}
        className="cursor-pointer"
        {...embedLinkProps(link, open)}
      >
        <img src={picture.src} alt={target} className="block h-auto max-w-full" draggable={false} />
      </div>
    );
  }
  return (
    <div
      data-drawing-embed
      role="status"
      className="rounded-md border border-[var(--line-subtler)] px-3 py-2 text-[12px] text-[var(--text-muted)]"
    >
      {file.status !== "ready"
        ? embeddedFileText(file, "Drawing", target)
        : (picture?.error ?? `Loading ${target}`)}
    </div>
  );
}
