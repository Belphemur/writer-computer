/** What to show of anything that was thrown or rejected: its message, without the error class (a
 *  Tauri command rejects with a string). The log's form is `describeError` (`lib/logger.ts`). */
export function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  if (error && typeof error === "object") {
    const m = (error as { message?: unknown }).message;
    if (typeof m === "string") return m;
    try {
      return JSON.stringify(error);
    } catch {
      // fall through
    }
  }
  return String(error);
}
