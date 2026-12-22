---
status: proposed
date: 2026-12-19
decision-makers: Writer maintainers
---

# Show date and timestamp properties in one format, chosen by a setting that defaults to the system locale

## Context and Problem Statement

Writer now shows every date and timestamp property through one web formatter, `src/lib/stored-date.ts`, whose text is hard-coded and English: `Dec 18 14:42` (`MONTHS = ["Jan", …]`, a leading-zero 24-hour clock, a comma before the year). It is used by the properties panel's read-only `created_at`/`updated_at` rows (`property-value.tsx` `StampField`), the pinned chips (`pinned-properties.ts` `chipText`), and Bases date cells (`cells.ts` `cellShownText`/`itemText`, through `formatWallDate`). The maintainer, in a vault read by people who do not use English month abbreviations, saw `Dec 18` and asked for the format to be configurable, defaulting to the system locale, with the year shown when it is not the current one.

Two facts about the current code shape the decision:

- The header's document date is a **second** formatter: `frontmatter.ts:62` `displayDateFormatter = new Intl.DateTimeFormat(undefined, { month: "long", day: "numeric", year: "numeric" })`. It follows the locale already but always shows the year and no time. `TODOS.md` already records it as "a second formatter". Its only caller is `editor-store.ts:330,362` `getFrontmatterDisplayDate`, whose result (`OpenFile.displayDate`) no component reads today.
- Everything that is _data_, not display, is already separate: the stored UTC text (`created_at: 2026-12-18T19:42:07Z`), Bases/CLI query output (`2026-12-18T14:42:07-05:00` in `format=json|csv|tsv|md`), and the native `date`/`datetime-local` input value (`storedToInputValue` → `YYYY-MM-DD…`).

The new note-timestamps decision (ADR 2026-12-18) chose UTC storage with local display and one date grammar (`shared/date-vectors.json`); its section 7 says the panel, pinned chips and Bases cells "show local time through one shared formatter" but leaves the display _text_ as a fixed English string. This decision replaces that text with a user choice and brings the second formatter into the one module.

## Decision Drivers

- One source of truth (`docs/consolidation.md`, AGENTS.md engineering guardrails): one display formatter, one place that knows how a date is written, no second per-surface pattern.
- The device's own conventions by default — the system locale (`Intl.DateTimeFormat(undefined, …)` in the webview, read from the OS) and the OS time zone (unchanged from ADR 2026-12-18).
- No new dependency: `Intl` is built into every supported webview (already used: `sidebar-sort.ts:31` `Intl.Collator`, `stored-date.ts:99` `Intl.DateTimeFormat`, `features/spellcheck/web/lib/languages.ts` `Intl.DisplayNames`), plus a small token formatter in TS for the custom pattern.
- The stored text, the tooltip, query output and native inputs must never change with the display setting; a setting changes what is _written on screen_ only.
- Terse UI, a setting with a default in Settings (`writer-decisions` skill), no setting for a rule that has one sensible answer.
- Keep the wire and Rust untouched: this is a web display decision; Bases dates are printed by Rust on the local wall clock (ADR 2026-12-18 section 7) and shown by the web as written.

## Considered Options

1. **Keep the hard-coded English text.** Rejected: what the maintainer asked to change; blind to locale.
2. **Only switch the hard-code to `Intl` (system locale), no setting.** Rejected: a user who wants ISO or a custom order has no way to say so; cheap to make configurable through the one formatter since it is one function.
3. **One display formatter selected by a setting (`system` default, `iso`, `custom` pattern), system locale only, the year rule fixed as today.** Chosen.
4. **Also a locale picker (a language override beside the format).** Not now (maintainer, 2026-12-19): the system locale is the source; revisit if a user needs a second language.

## Decision Outcome

Chosen option: **3**. One pure TypeScript display formatter, `src/lib/stored-date.ts`, takes a `DateFormat` value; every in-app place that shows a date or timestamp property with _no editor_ calls it. A setting picks the format and defaults to the system locale; the stored text, query output and native inputs are unchanged; the year is shown only when the date is not in the current year, for the two fixed formats (the custom pattern says for itself).

### 1. The setting

- **`appearance.date-format`**, an `enum`, `scope: "global"` (a per-device display preference in the app-data config, never in the vault — the same scope as `appearance.native-decorations` and `diagnostics.log-level`). `options: ["system", "iso", "custom"]`, `default: "system"`. Category `Appearance`. Label "Date Format". Options: `system` → "System locale", `iso` → "ISO 8601", `custom` → "Custom". One short description in the schema.
- **`appearance.date-format-custom`**, a `string` shown with the same `showWhen` as `editor.line-width-custom` (`{ "key": "appearance.date-format", "equals": "custom" }`, honoured by `lib/settings-schema.ts:97-108`), `default: "YYYY-MM-DD HH:mm"`. Label "Date Format Pattern". Empty is refused to the default when formatting (it falls back to the default pattern, never an empty string).
- No 12h/24h switch (the `system` and `custom` formats each say what they want; maintainer, 2026-12-19). No locale setting (maintainer, 2026-12-19). No year-rule setting.

### 2. One formatter

`src/lib/stored-date.ts` keeps the grammar (`parseStoredDate`, `shared/date-vectors.json`), `storedToInputValue`, and the zone conversion, and gains the one display entry:

- `formatStoredDate(value, options)` and `formatWallDate(value, options)` take the same options object `{ dateFormat, pattern, now, timeZone }` (`dateFormat` and `pattern` defaulting to `system` and the default pattern). A surface that shows a date with **no editor** calls one of the two; which one is decided by where the value came from: the panel's stored text through `formatStoredDate` (converts a `Z`/offset value to the local wall clock of `timeZone`, the device's when omitted), a Bases cell's already-printed wall clock through `formatWallDate` (as written, never converted again; ADR 2026-12-18 section 7).
- **`system` (the default)**: `Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", … })` in the webview's locale, with the year included when the date's year (`Intl.DateTimeFormat(undefined, { year: "numeric" }).format(now)` compared against the value's year in `timeZone`) is not the current one, and a short time (`hour: "numeric", minute: "2-digit"`) when the value has a time. Examples `Dec 18, 2:42 PM` (en-US), `18 déc. 14:42` (fr-FR), `18. Dez., 14:42` (de-DE) — exact strings come from `Intl`, the tests pin `en-US`/`fr-FR`/`de-DE` result strings.
- **`iso`**: `YYYY-MM-DD HH:mm` (`2026-12-18 14:42`), the year only when not the current one (`12-18 14:42`), no time for a date alone (`2026-12-18`). Leading zeros, 24-hour.
- **`custom`**: the pattern parsed by a small token renderer with the **same token table as Rust's `bases::datetime::format_date`** (`SPECs/obsidian-bases-spec.md` U10): `YYYY YY MMMM MMM MM Mo M DDDD DDD Do DD D dddd ddd dd d E Qo Q WW Wo W GGGG HH H hh h kk k mm m ss s SSS SS S A a ZZ Z X x`, `[literal]`, `\` escapes, other characters pass through. It is the one pattern grammar the app already has; Rust renders `date.format` in a Base with it, the web renders the setting with it, and a shared vector file (`shared/date-format-vectors.json`) pins both.
- **The time-zone conversion stays as it is** (`localFields`, `Intl.DateTimeFormat("en-US", { hourCycle: "h23", … })` for the number fields): that helper reads numbers, not text, and its `"en-US"` locale never reaches the screen. `short()` (the old hard-coded strings) is deleted.

### 3. Surfaces that change

Every date or timestamp **property** shown with no editor:

- the properties panel's `created_at`/`updated_at` read-only rows (`property-value.tsx` `StampField`, the stored text stays the `title` tooltip);
- the pinned chips' date text (`pinned-properties.ts` `chipText` for a stamp row and for any `date`/`datetime` row);
- Bases date cells (`features/bases/web/lib/cells.ts` `cellShownText` and `itemText` → `formatWallDate`) — the table, list and summary views; `cellCopyText` (clipboard) is not display and stays as the table shows it, which now follows the setting through `cellShownText`;
- the header document date `frontmatter.ts` `getFrontmatterDisplayDate` — the second formatter is deleted and the value goes through `formatStoredDate` with the same setting (no consumer renders `OpenFile.displayDate` today; the function stays as the one entry a surface uses, the store passes the options in or a hook provides a display function).

Not changed: the stored UTC text and its tooltip; Bases/CLI query output (`format=json|csv|tsv|md`, `toString()`, the wire — Rust, ADR 2026-12-18 section 7); the native `date`/`datetime-local` inputs (`DateField` `defaultValue`, `storedToInputValue`); the relative-time strings (`formatRelativeTime` in the device tabs list, agent turn cards, chat history) — those are "2 minutes ago", not a date format; the sidebar's numeric sort keys; the logs view time; git history and version detail (its own `toLocaleDateString` with no year setting — out of scope here, a follow-up if wanted).

### 4. The year rule

Fixed as today: for `system` and `iso` the year is shown only when the date is not in the current year (compared in `timeZone`). A `custom` pattern shows the year exactly when it contains a year token (`YYYY`, `YY`, `GGGG`). No setting.

### 5. Live update

Changing the setting re-renders the surfaces at once: components read it through `useSetting("appearance.date-format")` / `useSetting("appearance.date-format-custom")` (or one small `useDateFormat()` hook that returns the options object) and the settings store re-renders subscribers on change, which is how `appearance.theme` and `editor.line-width` already work. The pure functions in `stored-date.ts` and `pinned-properties.ts` take `now` and the options as arguments, defaulting to the current time and the default format, so tests are deterministic.

### Non-goals

- A locale picker (system locale only; maintainer, 2026-12-19).
- A 12h/24h toggle (the pattern or the locale says it).
- A year-rule setting (fixed: show when not the current year).
- A per-property or per-vault format (one global setting).
- A time-zone picker (the OS zone, as ADR 2026-12-18 section 7 and the maintainer's 2026-12-18 decision on the panel's webview zone).
- Changing the stored form, the grammar, query output, `toString()`, the wire or the native inputs.
- A Rust-side settings-driven formatter: Rust prints the wall clock for Bases, the web formats the text.
- Localising the relative-time strings or the logs view.

### Consequences

- Good: one formatter for every date property shown without an editor; the duplicate `frontmatter.ts` formatter is deleted (`TODOS.md` leftover closed).
- Good: by default dates read in the user's own language and order, and the year appears exactly when it would be ambiguous (not the current year).
- Good: no dependency; the custom pattern reuses the token table and vectors Rust already has for Bases `date.format`.
- Bad: `system` output now depends on the webview's locale (tests pin a locale explicitly; CI's webview locale may differ from the maintainer's, so "Dec 18" in one test file becomes a locale-qualified expectation).
- Bad: a custom pattern can produce a confusing string (`M` shows `12` for both December and the 12th) or a year-less year (`YY` → `26`); the pattern is the user's choice, the default is safe.
- Accepted residual: a second "date-looking" surface outside the list (for example a plugin's rendered HTML) keeps its own formatting; plugins are out of scope.
- Follow-up: the settings docs page (`apps/website/src/docs/customize-the-look.md` or the settings reference) names the new setting if it lists settings.

## Implementation Plan

One lane, one pull request, from `docs/decisions/` and `SPECs/` first. All paths are under `apps/desktop/` unless they start with `SPECs/`, `docs/` or `apps/website/`.

- **Docs first (same PR or the first commit)**: dated amendment to `SPECs/note-timestamps-spec.md` section 8 (the display text is now `formatStoredDate`/`formatWallDate` with the `appearance.date-format` setting, system locale by default, year only when not the current year, `iso` and `custom` with Moment tokens); dated amendment to `SPECs/properties-panel-spec.md` (date rows' display); dated amendment to `SPECs/document-date-display-spec.md` (its header formatter now goes through the one formatter and the setting); `TODOS.md` (move the date-format item to In Progress; note the `frontmatter.ts` second-formatter leftover closed); `CHANGELOG.md` (one user-facing line at the top of `## Unreleased`); `docs/decisions/README.md` index row for this ADR.
- **The setting**: `shared/settings.schema.json` (two entries, an `enum` with `scope: "global"` and a `string` with `showWhen`, following the schema contract: defaults, labels, description in the schema only — `docs/consolidation.md`), `src/lib/settings-schema.ts` types pick them up automatically; `src/components/settings-panel/select-control.tsx` labels map for the enum's options if a display label is wanted (the enum's options show as their value now, as `editor.line-width` does; if a label is added, add it in the one control, not per key); `src-tauri/src/config.rs` tests (`settings_schema` stays valid; `showWhen` operand judged against the named setting, `config.rs:1067`).
- **The formatter**: `src/lib/stored-date.ts` — the `DateFormat` type, the `system` / `iso` / `custom` renderers, the token table and the `shared/date-format-vectors.json` loader, `formatStoredDate(value, options)` and `formatWallDate(value, options)`; keep `parseStoredDate` and `storedToInputValue` signatures (callers unchanged); delete `short()`.
- **Surfaces**: `property-value.tsx` `StampField` (reads the setting through `useSetting` / a `useDateFormat` hook; `sm` no default-time drift); `pinned-properties.ts` `chipText` (takes the options, defaults to the default format); `pinned-chips.tsx` passes the setting through; `features/bases/web/lib/cells.ts` `cellShownText`/`itemText` take the format (thread from the one view via a `useDateFormat` hook or a `timeZone`/`dateFormat` argument the way `timeZone` is threaded now); `src/lib/frontmatter.ts` `getFrontmatterDisplayDate` uses `formatStoredDate` and drops `displayDateFormatter`; `src/stores/editor-store.ts` passes the options where it builds `displayDate` (or the value becomes a stored date and surfaces format it — simplest that keeps `OpenFile.displayDate` a string).
- **Shared vectors**: `shared/date-format-vectors.json` — the token table with a handful of inputs (`YYYY-MM-DD HH:mm` → `2026-12-18 14:42`, `DD/MM/YYYY`, `ddd MMM D`, `hh:mm A`, `[on] YYYY`, `\Y2026`, unknown letter passes through), read by `apps/desktop/tests/stored-date.test.ts` and by a Rust test in `src-tauri/src/bases/datetime.rs` (`format_date` against the same vectors) — one grammar, two readers.
- **Patterns to follow**: settings declared once in the schema (ADR 2026-04-30); `showWhen` for a dependent setting (`editor.line-width-custom`); `useSetting<K>` from `hooks/use-settings.ts`; pure functions with `now` and `timeZone` arguments for tests; no `"en-US"` in any text that reaches the screen.
- **Patterns to avoid**: another date formatter in a component; `toLocaleDateString`/`toLocaleTimeString` for a property date; formatting in Rust for the web; changing `parseStoredDate`, `storedToInputValue`, the wire or query output; a per-surface pattern.
- **Tests**:
  - `stored-date.test.ts`: `system` in `en-US`, `fr-FR` and `de-DE` (locale passed explicitly; year shown only when not the current year; a date with no time has no time; a value with a zone converts to `timeZone`, a zone-less value and a date stay local); `iso` (year rule, leading zeros, 24 h); `custom` against every vector and against Rust (`format_date` in `datetime.rs` reads the same `shared/date-format-vectors.json`); an empty pattern falls back; an invalid setting value falls back to `system`; a value that is not a date returns as written; `formatWallDate` never converts; a date-only value and a datetime value in each format; `storedToInputValue` unchanged.
  - Properties panel (`properties-panel.test.tsx` or a focused test): stamp rows and date/datetime rows show the setting's format; changing the setting re-renders; the `title` tooltip stays the stored text.
  - Pinned chips (`pinned-properties` tests or a new test): `chipText` follows the format for stamps and ordinary date rows.
  - Bases cells (`bases-lib.test.ts` / `cell-view` tests): `cellShownText` and `itemText` follow the format; the wall clock is shown as written; `cellCopyText` follows the setting.
  - `frontmatter.ts`: `getFrontmatterDisplayDate` uses the one formatter (the second formatter gone).
  - `settings-schema.test.ts` / settings panel: the two keys exist, the enum's options and the custom row's `showWhen` show and hide the pattern row, the setting writes globally.
  - `cargo test` (settings schema and `bases::datetime`), `vp check`, `vp test run`.
- **Website docs**: if the settings/customization doc lists settings, add the two keys.

## Verification

- [ ] With the default (`system`) the properties panel, pinned chips and Bases cells show a date in the device locale's short form (`Dec 18, 2:42 PM` in en-US, `18 déc. 14:42` in fr-FR), and the year only when the date is not in the current year.
- [ ] With `iso` the same surfaces show `2026-12-18 14:42` and `12-18 14:42` for the current year.
- [ ] With `custom` set to `DD/MM/YYYY HH:mm` the surfaces show `18/12/2026 14:42`; a pattern with no year token shows no year; empty or invalid input falls back to the default pattern.
- [ ] Changing the setting in Settings > Appearance updates an open note's panel, its pinned chips and a Bases view without reopening anything.
- [ ] The stored front matter text, its tooltip, the Bases/CLI query output and the native date inputs are byte-for-byte what they were before the setting changed.
- [ ] `src/lib/frontmatter.ts` holds no `Intl.DateTimeFormat` of its own; `src/lib/stored-date.ts` is the only place a property date is turned into text (`grep`).
- [ ] `shared/date-format-vectors.json` is read by both the TS and the Rust test; `cargo test` passes.
- [ ] `node scripts/check-adr.cjs --dir docs/decisions` passes; `vp check` and `vp test run` pass.

## More Information

- Decided with the maintainer on 2026-12-19: surfaces everywhere for any date or timestamp property, not only `created_at`/`updated_at`; the setting shape `system` (default) / `iso` / `custom` pattern; no 12h/24h switch (the format says it); the year rule fixed (shown only when not the current year); no locale override for now; phase 2 of the note-timestamps work has landed so the implementation is a lane on its own.
- Related: ADR 2026-12-18 (`created_at`/`updated_at` stored in UTC and read in the device's time zone — section 7 display, section 8 sync, its note on the panel's webview zone), ADR 2026-04-30 (one settings schema shared by Rust and TypeScript), ADR 2026-11-16 (the properties panel), `SPECs/note-timestamps-spec.md` section 8, `SPECs/properties-panel-spec.md` date rows, `SPECs/document-date-display-spec.md` (its amendment 2026-12-18), `SPECs/obsidian-bases-spec.md` U10 (`date.format` tokens), `TODOS.md` (the `frontmatter.ts` second formatter leftover).
- Revisit if: a user needs a second locale (a locale picker), a preview of the pattern in Settings is wanted, or a surface outside the web needs the same format (the CLI's `--format` is out of scope here).

## Amended 2026-12-19 (clipboard is data, not display)

`cellCopyText` keeps the cell's stored text (the query's `display`: ISO date or datetime with
seconds and written offset), not the configured display format; the table, list, group and
summary views still show `appearance.date-format` through `cellShownText`. Copying the displayed
text broke paste-back (`parseCellText` reads the stored grammar): the default `system` text is
unparseable, ISO omits the year in the current year, and custom patterns can drop seconds and the
offset. The clipboard is the stored text changing never with the setting, so a copied date pastes
back losslessly; a list copies its dates in stored text too.

## Amended 2026-12-21 (a date alone never shows a time; decided in auto mode, review)

A date alone never shows a time under a custom pattern (the pattern's time tokens and their
separator are dropped, rule in `SPECs/document-date-display-spec.md`), and every date a panel or
chip shows, list items and `Z` or offset text rows included, goes through the one formatter. An
explicit Bases formula (`date.format(...)`) is not display and is unchanged.
