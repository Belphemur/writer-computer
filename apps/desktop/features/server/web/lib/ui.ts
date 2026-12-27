// What the server feature's page and dialogs share: the class names of their fields and buttons, and
// the one way an error becomes text.
import { describeError } from "@/lib/logger";

export const INPUT =
  "w-full rounded-lg border border-[var(--border-color)] bg-[var(--surface-card)] px-2 py-1 text-[13px] text-[var(--text-primary)] outline-none";
export const BUTTON =
  "rounded-lg border border-[var(--border-color)] px-3 py-1 text-[13px] text-[var(--text-primary)] disabled:opacity-50";
export const LINK =
  "text-[13px] text-[var(--text-muted)] underline hover:text-[var(--text-primary)]";
export const MUTED = "text-[13px] text-[var(--text-muted)]";
export const DANGER = "text-[13px] text-[var(--danger)]";

export const message = (e: unknown) => describeError(e).message.replace(/^Error:\s*/, "");
