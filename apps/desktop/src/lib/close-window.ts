// The close flow's bound (issue #10): save what the window owes the disk, then destroy it. The
// destroy never waits on a save for ever and never skips because one failed; the Rust side
// destroys the window anyway when this does not answer (`src-tauri/src/close.rs`).
import { logger } from "@/lib/logger";

/** The event Rust emits to ask a window to save and destroy itself (`close.rs`
 *  `CLOSE_REQUESTED_EVENT`; a test pins the two). */
export const CLOSE_REQUESTED_EVENT = "window:close-requested";

/** Longest the close waits for the flush (`close.rs` `WEB_FLUSH_LIMIT`; Rust's deadline is longer). */
export const CLOSE_FLUSH_LIMIT_MS = 5000;

/** Runs `flush` bounded by `limitMs`: a rejection or a timeout is logged, never thrown. */
export async function flushBounded(
  flush: () => Promise<unknown>,
  limitMs: number = CLOSE_FLUSH_LIMIT_MS,
): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const limit = new Promise<"timeout">((resolve) => {
    timer = setTimeout(() => resolve("timeout"), limitMs);
  });
  try {
    const outcome = await Promise.race([
      Promise.resolve()
        .then(flush)
        .then(() => "done" as const),
      limit,
    ]);
    if (outcome === "timeout") logger.warn("window", "close: saving timed out, going on");
  } catch (e) {
    // the error's name only: its message may carry a path
    const kind = e instanceof Error ? e.name : "error";
    logger.warn("window", `close: saving failed (${kind}), going on`);
  } finally {
    clearTimeout(timer);
  }
}

/** [`flushBounded`], then `destroy`. Resolves when `destroy` does. */
export async function flushThenDestroy(
  flush: () => Promise<unknown>,
  destroy: () => Promise<void>,
  limitMs: number = CLOSE_FLUSH_LIMIT_MS,
): Promise<void> {
  await flushBounded(flush, limitMs);
  logger.log("info", "window", "close: saved, destroying the window");
  // what the flushers just logged must reach the log before the window is gone
  logger.flush();
  await destroy();
}
