/**
 * How something outside the transcript (a link in the Changes card to a sub-agent run) reaches a
 * turn that may be in an older, not yet mounted page: the transcript of a chat registers itself,
 * and `mountTurn` mounts every turn from an index on and returns that transcript's scroller (the
 * one place to look in, never the whole document).
 */
export type TranscriptWindow = {
  /** Mounts the turns from `index` on; resolves once they are drawn. */
  mount: (index: number) => Promise<void>;
  scroller: () => HTMLElement | null;
};

const windows = new Map<string, TranscriptWindow>();

export function registerTranscriptWindow(chatId: string, win: TranscriptWindow): () => void {
  windows.set(chatId, win);
  return () => {
    if (windows.get(chatId) === win) windows.delete(chatId);
  };
}

/** Mounts the turn at `index` of `chatId`'s transcript (a no-op when it is already there) and
 *  returns the transcript's scroller; null when that chat has no transcript on screen. */
export async function mountTurn(chatId: string, index: number): Promise<HTMLElement | null> {
  const win = windows.get(chatId);
  if (!win) return null;
  await win.mount(index);
  return win.scroller();
}
