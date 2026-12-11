import { EditorView } from "@codemirror/view";
import type { Extension } from "@codemirror/state";
import { writeText, readText } from "@tauri-apps/plugin-clipboard-manager";
import { contributedMenuItems } from "@/lib/features/menus";
import { logger } from "@/lib/logger";
import { copyMarkdownAsRichText } from "@/lib/rich-copy";
import {
  buildEditorBodyMenuItemsSpec,
  menuPointFromEvent,
  showNativeContextMenu,
} from "./editor-context-menu";
import { followLink, linkHrefAtPos } from "./link-navigation";
import { runEditorCommand } from "./markdown-formatting";

function reportLinkFailure() {
  logger.warn("app", "link could not be opened");
}

/** Right-click menu over the editor body: clipboard, the command submenus,
 *  and link actions when the click landed on a link. */
export function editorBodyContextMenuExtension(
  getFilePath: () => string,
  isDisposed: () => boolean,
): Extension {
  return EditorView.domEventHandlers({
    contextmenu(event, view) {
      event.preventDefault();

      const pos = view.posAtCoords({ x: event.clientX, y: event.clientY });
      const linkHref = pos === null ? null : linkHrefAtPos(view, pos);
      const hasLink = linkHref !== null;
      const filePath = getFilePath();

      // Features may move the caret (a table puts it in the clicked cell) and add items.
      void contributedMenuItems("editor-body", view, event).then((extra) =>
        showNativeContextMenu(
          buildEditorBodyMenuItemsSpec(
            {
              onCut: () => {
                const { from, to } = view.state.selection.main;
                if (from === to) return;
                void writeText(view.state.sliceDoc(from, to));
                view.dispatch({ changes: { from, to } });
              },
              onCopy: () => {
                const { from, to } = view.state.selection.main;
                if (from === to) return;
                void writeText(view.state.sliceDoc(from, to));
              },
              onCopyRich: () => {
                const { from, to } = view.state.selection.main;
                const markdown =
                  from === to ? view.state.doc.toString() : view.state.sliceDoc(from, to);
                if (!markdown.trim()) return;
                copyMarkdownAsRichText(markdown).catch((e: unknown) =>
                  logger.warn("app", `copy as rich text failed: ${String(e)}`),
                );
              },
              onPaste: () => {
                void readText().then((text) => {
                  if (!text || isDisposed()) return;
                  view.dispatch(view.state.replaceSelection(text));
                });
              },
              onSelectAll: () => {
                view.dispatch({
                  selection: { anchor: 0, head: view.state.doc.length },
                });
              },
              onOpenLink: hasLink
                ? () => {
                    followLink(linkHref, view, filePath).catch(reportLinkFailure);
                  }
                : undefined,
              onOpenLinkInNewTab: hasLink
                ? () => {
                    followLink(linkHref, view, filePath, "new-tab-active").catch(reportLinkFailure);
                  }
                : undefined,
              onCopyLink: hasLink
                ? () => {
                    void writeText(linkHref);
                  }
                : undefined,
              onRunCommand: (id) => {
                view.focus();
                runEditorCommand(view, id);
              },
            },
            hasLink,
            extra,
          ),
          menuPointFromEvent(event),
        ),
      );

      return true;
    },
  });
}
