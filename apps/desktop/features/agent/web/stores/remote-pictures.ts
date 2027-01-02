// The pictures of a followed chat as its owner has them: asked for a few at a time and kept, so that a
// connection that comes and goes, or the pane drawn again, fetches nothing twice.
import { keyedQueue } from "@/lib/keyed-queue";
import { logger } from "@/lib/logger";
import { LruCache } from "@/lib/lru";
import { followedTarget } from "./remote-chat";

/** `url`: a `data:` URL; null: this vault has the same picture. */
export type OwnersPicture = { url: string | null };

/** How many are fetched at the same time, over the connection that the chat's messages use too. */
const AT_ONCE = 2;
/** What is kept of them together, in characters. */
const MAX_KEPT = 64 * 1024 * 1024;

const kept = new LruCache<OwnersPicture>(MAX_KEPT, (p) => p.url?.length ?? 1);
const asked = new Map<string, Promise<OwnersPicture | null>>();
const lanes = keyedQueue<number>();
let turn = 0;

const keyOf = (chatId: string, path: string) => `${chatId}\n${path}`;

/** What its owner answered before. */
export const keptPicture = (chatId: string, path: string): OwnersPicture | undefined =>
  kept.get(keyOf(chatId, path));

/** The picture from the owner of a followed chat. Null: none came; the next one who asks tries again. */
export function ownersPicture(chatId: string, path: string): Promise<OwnersPicture | null> {
  const key = keyOf(chatId, path);
  const known = kept.get(key);
  if (known) return Promise.resolve(known);
  const running = asked.get(key);
  if (running) return running;
  const fetched = lanes.run(turn++ % AT_ONCE, async () => {
    try {
      const target = followedTarget(chatId);
      if (!target) return null;
      const picture = { url: await target.picture(chatId, path) };
      kept.set(key, picture);
      return picture;
    } catch {
      // (the reason can name the file)
      logger.warn("agent", "a picture of a server's chat did not come");
      return null;
    } finally {
      asked.delete(key);
    }
  });
  asked.set(key, fetched);
  return fetched;
}

/** Test seam. */
export function resetRemotePicturesForTests(): void {
  kept.clear();
  asked.clear();
  lanes.clear();
}
