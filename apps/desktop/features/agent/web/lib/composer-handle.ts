/**
 * The one way code outside the composer puts text into its editor: a mounted composer registers a
 * handle for its chat, and a drop or "Add selection to chat" inserts inline quotes through it
 * (`lib/inline-quote.ts`) at a screen point, at the caret, or at the end. With no composer
 * mounted (the pane closed) there is no handle and the caller appends to the draft text, which
 * the composer shows when it mounts.
 */
import type { ChatId, SelectionRef } from "./events";

/** A screen point in CSS pixels (a drop's `clientX`/`clientY`). */
export type ScreenPoint = { x: number; y: number };

export type ComposerHandle = {
  /** Inserts one quote block per selection: at `point` when given, else at the caret when the
   *  composer is focused, else at the end; leaves the caret on the empty comment line under the
   *  last block, with the composer focused. False when the editor is not there to take it. */
  insertQuotes(sels: readonly SelectionRef[], point?: ScreenPoint): boolean;
};

const handles = new Map<ChatId, ComposerHandle>();

/** Registers the composer of `chatId`; returns the unregister function. */
export function registerComposerHandle(chatId: ChatId, handle: ComposerHandle): () => void {
  handles.set(chatId, handle);
  return () => {
    if (handles.get(chatId) === handle) handles.delete(chatId);
  };
}

export const composerHandleOf = (chatId: ChatId): ComposerHandle | undefined => handles.get(chatId);
