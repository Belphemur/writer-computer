# Document Date Display Spec

## Summary

Show the document's creation and last-updated timestamps near the top of the editor so the user has quick context without opening a metadata panel.

## Goals

- Display "Last updated" at minimum, optionally creation date.
- Use relative time for recent values ("2 minutes ago"), absolute for older ones.
- Source the data from filesystem timestamps (or frontmatter when present).
- Keep the display unobtrusive and aligned with the document title area.

## Non-Goals

- A full metadata or properties panel.
- Editable timestamps.
- Timezone configuration in v1 (use the system locale).

## Data Source Rules

Order of precedence:

1. Frontmatter `created` / `updated` keys, if present.
2. Filesystem birth time (`ctime` on macOS, equivalent on Windows/Linux).
3. Filesystem `mtime` for last-updated.

## UX Decisions

- Render under the document title in a small, muted text style.
- Format: `Updated 2 minutes ago • Created Apr 3` (creation only on hover or when explicitly enabled).
- Switch from relative to absolute after ~7 days.
- Update the relative timestamp on a low-frequency interval (e.g., once a minute).

## Implementation Notes

- Add a Rust command `read_file_metadata(path) -> { created, modified }` if the existing fs commands don't already return it.
- Add a `useDocumentMetadata(path)` hook that returns merged frontmatter + filesystem metadata.
- Re-read on save and on watcher updates.

## Files Expected To Change

- `apps/desktop/src-tauri/src/commands/fs.rs`
- `apps/desktop/src/components/document-title/`
- `apps/desktop/src/hooks/use-document-metadata.ts` (new)
- `apps/desktop/src/lib/relative-time.ts` (new or existing)
- frontend tests

## Acceptance Criteria

- The document title area shows a "Last updated" line.
- Recent timestamps render as relative time and update over time without rerender thrash.
- Frontmatter `updated` overrides filesystem `mtime` when present.
- No new heavy dependency for date formatting (use `Intl.RelativeTimeFormat`).

## Amendment 2026-12-18

Writer now owns `created_at` and `updated_at` on every note ([note-timestamps-spec](note-timestamps-spec.md), [ADR 2026-12-18](../docs/decisions/2026-12-18-have-writer-own-created-at-and-updated-at-on-every-note-stored-in-utc-and-read-in-the-devices-time-zone.md)). They replace the `created` / `updated` keys at the top of "Data Source Rules": the order is `updated_at` / `created_at` (UTC instants, a legacy date-only value is the start of that local day), then the file's birth time and mtime. Absolute dates are shown in the device's time zone through the one formatter, `formatStoredDate` in `src/lib/stored-date.ts`. This line is still not built; the index already holds the normalised instants (`files.created_at`, `files.updated_at`).

## Amendment 2026-12-19

The header document date goes through the one display formatter and the date format setting ([ADR 2026-12-19](../docs/decisions/2026-12-19-show-dates-in-one-format-from-a-setting-defaulting-to-the-system-locale.md)). `frontmatter.ts`'s own `Intl.DateTimeFormat` (`displayDateFormatter`) is deleted: `getFrontmatterDisplayDate(frontmatter, options)` reads the `date` / `updated` value and formats it with `formatStoredDate` from `src/lib/stored-date.ts` using `appearance.date-format` (`system` by default — the webview's system locale; `iso`; or a `custom` pattern) with the fixed year rule (the year only when the date is not in the current year, for `system` and `iso`). The stored text is unchanged.

## Amendment 2026-12-21

The same module owns the long form (`formatStoredDateFull`, seconds and the year always) that the properties panel's tooltip for `created_at` / `updated_at` shows; the panel's ordinary date rows show their text through `formatStoredDate` too ([properties-panel-spec](./properties-panel-spec.md)).

## Amendment 2026-12-21 (second pass)

- **One implementation of the long form.** `formatStoredDateFull` is `formatStoredDate` with its long option (the year always, the month in full, the seconds), not a second formatter: one parse, one set of cached `Intl` formatters, one ISO padding.
- **Custom pattern, date alone.** A value with no time (`2020-09-15`) never prints a time it does not have. The pattern is split by its date tokens into runs of literal text and time tokens; the time tokens are `H HH h hh k kk m mm s ss S SS SSS A a Z ZZ X x` (a clock, a zone or an instant: a date has none), every other token is a date token, and literal text is `[...]`, a `\`-escaped character or any character that is no token. A run that holds a time token is the pattern's time part: at the start or the end of the pattern it is removed whole, its literal text with it (`DD/MM/YYYY HH:mm` gives `15/09/2020`, `[Created] DD/MM/YYYY [at] HH:mm` gives `Created 15/09/2020`, `HH:mm - DD/MM` gives `15/09`); between two date tokens only its literal text before its first time token stays, once, as the separator (`DD HH:mm YYYY` gives `15 2020`). Runs with no time token stay as written (`[on] YYYY`, `DD [HH] MM`, `YYYY年`). A pattern with no date token left shows the date as `YYYY-MM-DD`. A value that has a time is rendered by the whole pattern, as before. Pinned by `shared/date-format-vectors.json` (read by `tests/stored-date.test.ts` and by Rust's `the_shared_date_format_vectors`); the Rust twin is `bases::datetime::format_date_shown` (test-only for now: no Rust surface shows the setting's pattern; the first one that does calls it), which Bases' formula `date.format(...)` does not use: an explicit formula format prints what it asks for (a date alone is its midnight there).
