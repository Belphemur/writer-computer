// The classes the secrets rows of Settings share (Settings > Secrets, the "Secrets" group of a
// feature in Settings > Features, the Python page). There is no value field in any of them: a
// secret's value is typed in the secret-entry window (`src/secret-entry/`), never in the main
// window.
export const ROW = "flex items-center justify-between gap-4 px-4 py-3";
export const BUTTON =
  "shrink-0 rounded-lg border border-[var(--line-subtle)] px-3 py-1.5 text-[13px] text-[var(--text-primary)] transition-colors hover:bg-[var(--surface-subtle-strong)] disabled:opacity-50";
export const INPUT =
  "h-9 rounded-lg border border-transparent bg-[var(--surface-input)] px-3 text-[13px] text-[var(--text-secondary)] font-[inherit] outline-none focus:border-[var(--focus-border)]";
