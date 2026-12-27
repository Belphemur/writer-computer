/**
 * Debounced, serialised autosave of chat notes (spec section 9): one write at a time per chat,
 * a change during a write schedules exactly one more, streaming deltas never reach it (the
 * store schedules only after a send and a `turn-finished`).
 */
import type { ChatId, ChatSummary } from "./events";

export type SaveRequest = {
  markdown: string;
  titleHint: string;
  owner?: string | null;
  epoch?: number | null;
};

export type SaverOptions = {
  save: (chatId: ChatId, req: SaveRequest) => Promise<ChatSummary>;
  onSaved?: (chatId: ChatId, summary: ChatSummary) => void;
  onError?: (chatId: ChatId, error: unknown) => void;
  delayMs?: number;
};

type Slot = {
  timer: ReturnType<typeof setTimeout> | null;
  inFlight: Promise<void> | null;
  dirty: boolean;
  cancelled: boolean;
  build: () => SaveRequest | null;
  /** What the last save answered, since `finish` built what waits. */
  answer: ChatSummary | null;
};

export type ChatSaver = {
  /** Writes after the debounce with whatever `build` returns then (null skips). */
  schedule(chatId: ChatId, build: () => SaveRequest | null): void;
  /** Writes now (closing a tab, tests) and resolves when nothing is pending. */
  flush(chatId: ChatId): Promise<void>;
  cancel(chatId: ChatId): void;
  /** Clears a cancel's sticky refusal for `chatId`: the chat is open again on this device. */
  reopen(chatId: ChatId): void;
  /** Writes everything that waits, after the write it waits for, and starts clean (no sticky
   *  cancel): the feature is turned off. What waits is built now, for the chats are gone once this
   *  returns; `mayWrite` is asked again right before a write that had to wait, and the owner it is
   *  written under is the one the save before it answered with. */
  finish(mayWrite: () => boolean): Promise<unknown>;
  /** Is a write scheduled, running or queued? Then the pane's text is newer than the note's. */
  pending(chatId: ChatId): boolean;
};

export function createChatSaver(opts: SaverOptions): ChatSaver {
  const delay = opts.delayMs ?? 500;
  const slots = new Map<ChatId, Slot>();
  // cancel is sticky at the saver level: a cancelled chat takes no schedule/flush until reopened
  const cancelled = new Set<ChatId>();

  async function run(chatId: ChatId, slot: Slot): Promise<void> {
    // a timer scheduled while a write was in flight is superseded by this run: clear it so it
    // cannot fire later and start a duplicate save
    if (slot.timer) clearTimeout(slot.timer);
    slot.timer = null;
    if (slot.cancelled) return;
    if (slot.inFlight) {
      slot.dirty = true;
      return slot.inFlight;
    }
    const req = slot.build();
    if (!req || slot.cancelled) return;
    slot.inFlight = (async () => {
      try {
        const summary = await opts.save(chatId, req);
        slot.answer = summary;
        if (!slot.cancelled) opts.onSaved?.(chatId, summary);
      } catch (e) {
        if (!slot.cancelled) opts.onError?.(chatId, e);
      } finally {
        slot.inFlight = null;
      }
      if (!slot.cancelled && slot.dirty) {
        slot.dirty = false;
        await run(chatId, slot);
      }
    })();
    return slot.inFlight;
  }

  async function flushSlot(chatId: ChatId, slot: Slot): Promise<void> {
    if (slot.timer) {
      clearTimeout(slot.timer);
      await run(chatId, slot);
    }
    await slot.inFlight;
  }

  return {
    schedule(chatId, build) {
      if (cancelled.has(chatId)) return;
      const slot = slots.get(chatId) ?? {
        timer: null,
        inFlight: null,
        dirty: false,
        cancelled: false,
        build,
        answer: null,
      };
      slots.set(chatId, slot);
      slot.build = build;
      if (slot.timer) clearTimeout(slot.timer);
      slot.timer = setTimeout(() => void run(chatId, slot), delay);
    },
    flush(chatId) {
      const slot = cancelled.has(chatId) ? undefined : slots.get(chatId);
      return slot ? flushSlot(chatId, slot) : Promise.resolve();
    },
    cancel(chatId) {
      cancelled.add(chatId);
      const slot = slots.get(chatId);
      if (slot) {
        slot.cancelled = true;
        if (slot.timer) clearTimeout(slot.timer);
      }
      slots.delete(chatId);
    },
    reopen(chatId) {
      cancelled.delete(chatId);
    },
    finish(mayWrite) {
      const last = [...slots].map(([chatId, slot]) => {
        if (slot.timer || slot.dirty) {
          const req = slot.build();
          slot.answer = null;
          slot.build = () => {
            if (!req || !mayWrite()) return null;
            // the save it waited for may have claimed the note for this device. Only our own save's
            // answer says so, never the disk: a note handed to another device stays refused
            const { owner, ownerEpoch } = slot.answer ?? {};
            return owner == null || ownerEpoch == null ? req : { ...req, owner, epoch: ownerEpoch };
          };
        }
        return flushSlot(chatId, slot);
      });
      slots.clear();
      cancelled.clear();
      return Promise.all(last);
    },
    pending(chatId) {
      const slot = slots.get(chatId);
      return !!slot && (slot.timer !== null || slot.inFlight !== null || slot.dirty);
    },
  };
}
