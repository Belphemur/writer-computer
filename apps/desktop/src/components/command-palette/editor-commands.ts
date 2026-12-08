// Palette entries that run an editor command (`editorCommands` in `markdown-formatting.ts`, the one
// place such a command is defined) on the note in the active tab. A palette entry gives the command
// a place in Settings > Hotkeys (`commands.ts` adds a keyless binding for every entry).
import {
  editorCommands,
  runEditorCommand,
  type EditorCommandId,
} from "@/components/editor-area/markdown-formatting";
import { findEditorView } from "@/lib/editor-views";
import { isMarkdownPath } from "@/stores/note-title-dialog-store";
import type { CommandContext } from "./commands";

interface EditorPaletteCommand {
  id: string;
  label: string;
  description: string;
  when: (ctx: CommandContext) => boolean;
  run: (ctx: CommandContext) => void;
}

const COMMAND = "Command";

const hasOpenNote = (c: CommandContext) =>
  c.hasWorkspace &&
  c.activeFilePath !== null &&
  isMarkdownPath(c.activeFilePath) &&
  findEditorView(c.activeFilePath) !== null;

// "Insert" plus the command's own label (the Insert menu shows it as "Footnote"): the name is
// written once, in `editorCommands`.
const insertCommand = (id: string, command: EditorCommandId): EditorPaletteCommand => ({
  id,
  label: `Insert ${editorCommands[command].label.toLowerCase()}`,
  description: COMMAND,
  when: hasOpenNote,
  run: (c) => {
    const view = findEditorView(c.activeFilePath);
    if (!view) return;
    view.focus();
    runEditorCommand(view, command);
  },
});

export const EDITOR_PALETTE_COMMANDS: readonly EditorPaletteCommand[] = [
  insertCommand("insert-footnote", "insert.footnote"),
];
