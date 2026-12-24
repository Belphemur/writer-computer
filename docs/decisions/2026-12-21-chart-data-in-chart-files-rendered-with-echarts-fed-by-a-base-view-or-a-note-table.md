---
status: accepted
date: 2026-12-21
decision-makers: Writer maintainers
---

# Chart data in `.chart` files, rendered with ECharts, fed by a base view or a note's table

## Context and Problem Statement

Writer can draw a chart only from numbers typed into a Mermaid block (`xychart`, `pie`, rendered by Pele). Nothing is bound to data, so nothing updates when the vault changes, and an agent has no way to produce a chart from the vault's data and look at the result.

The maintainer asked (2026-12-21) for a built-in feature that embeds **dynamic** charts in notes, fed by data the vault already holds, with a way to render the chart as an image "for the LLM to see", modelled on the Excalidraw feature ([`SPECs/excalidraw-spec.md`](../../SPECs/excalidraw-spec.md)): its own file type, embedded in notes, opened full screen from the embed, with agent commands.

Facts found in the code on 2026-12-21 that shape the decision:

- `relocate/` rewrites links only inside Markdown notes and `.base` files (`relocate/mod.rs`, the `is_note` / `is_base` dispatch). A plain `.excalidraw` file's element links are indexed as backlinks (`Extracted::links`) but are **not** rewritten when their target is renamed. There is no per-kind rewrite hook.
- The index records block ids (`^id`) only on task lines (`tasks.block_id`). `[[Note#^id]]` opens the note at its top (`src/lib/wiki-links.ts` `linkAnchor`). Nothing maps a block id to a table.
- There is no Markdown table reader in Rust. The only one is TypeScript, in the `tables` feature (`features/tables/web/markdown-table.ts`). Whether the table editor keeps a `^id` line under a table when it rewrites the table is untested.
- Running a base's view from Rust exists (`index::bases_source::run_base_view`, result `BaseQueryResult`), and Bases embeds re-query on the `index://changed` event with a 200 ms debounce.
- The window-render hand-off Excalidraw's `preview` uses is open to every feature (`Feature::ipc_commands`, the `ipcRequests` contribution point, `host.ask_window`). Only the temp-folder helper (`features/excalidraw/rust/previews.rs`) lives inside that feature.
- The app's content security policy already allows `unsafe-eval` (`tauri.conf.json`), and no chart library is in the catalog.

## Decision Drivers

- One source of truth (`.agents/skills/engineering-philosophy/SKILL.md`, DRY > SOLID > KISS): one table model for every data source, one reader of a note's table for the app and the CLI, one renderer for the tab, the embed, the full screen and the image.
- The same user experience as drawings: a file, an embed that is a picture, a click that opens it full screen, agent commands with a preview.
- Charts are live: a change to the notes behind a base, or to the table, redraws the chart.
- A person or an agent can write the file by hand, and a bad file says what is wrong.
- Obsidian keeps opening the vault: no Writer-only syntax inside notes or `.base` files.
- A feature never imports another feature; it reaches core's engines and declared points.

## Considered Options

Where a chart lives:

- F1. Its own file, `Name.chart`, embedded with `![[Name.chart]]`.
- F2. A `chart` code block inside the note.
- F3. Both, sharing one spec.
- F4. A chart view type inside `.base` files.

The spec:

- S1. A small Writer spec (type, source, fields, a few options) that Writer validates and translates for the library.
- S2. The library's own format written in the file (ECharts option JSON, or Vega-Lite).

The library (a new dependency):

- L1. Apache ECharts (Apache-2.0).
- L2. Vega-Lite with Vega (BSD-3).
- L3. Others (Observable Plot, Chart.js, uPlot, the React chart libraries).

Pointing at a table in a note:

- T1. By block id only: `[[Note#^id]]`, the id on its own line after the table, Obsidian's way to name a table.
- T2. By heading (`[[Note#Heading]]`, the first table under it), by "the table above", or by position.

## Decision Outcome

Chosen (by the maintainer, 2026-12-21): **F1**, **S1**, **L1**, **T1**. A base is pointed at by view. The embed behaves like a drawing's.

1. **The file.** A chart is `Name.chart`, YAML, one chart per file. It is a new file kind `chart` owned by a new built-in feature `charts` (`apps/desktop/features/charts/`, kill switch `features.charts.enabled`, on by default). It has its own tab (page kind `chart`, the feature's lazy view in the slot `page-view:chart`). Switched off, the tab says so (Turn on, Open as text), embeds stay plain links, and the commands say so, like drawings.
2. **The spec** (Writer's own, the exact keys in the spec document): a `type` (`bar`, `line`, `area`, `pie`, `scatter`), a `source`, an `x` field, one or more `y` series (each a field with an optional aggregation `count`, `sum`, `avg`, `min`, `max`), an optional `group` field that splits a series, `stack`, a time axis when `x` is a date, a title, axis labels, a legend, and per-column type overrides. No raw library options in the first version. Unknown keys are kept on rewrite and reported by `check`.
3. **Sources**, one registry, every source resolving to one table model (named columns with a type: number, date, text, boolean; rows of values):
   - **A base's view**: `[[Projects.base#Open by month]]` (the form Bases embeds use; no view name means the first view). Run by the core Bases engine (`run_base_view`): the rows after the view's filters, the view's columns as the table's columns. The chart's own `group` and aggregation apply on top.
   - **A table in a note**: `[[Budget#^sales-q3]]`, block id only. The header row names the columns. Types are inferred per column and can be overridden. Numbers accept thousands separators, a `%` sign and a currency sign; a cell that does not parse is a warning on the chart and in `chart:data`, never a silent drop.
   - CSV files, JSON files and inline values are not sources in the first version; the registry leaves room for them.
4. **Reading a source is Rust's job**, in one place, for the app and the CLI alike: the web asks Rust for the table. So a chart reads the **saved** note, not unsaved edits in an open editor. The Rust table reader and the TypeScript one of the `tables` feature are pinned to each other by shared vectors in `apps/desktop/shared/`.
5. **Block ids on tables become part of the index** (core): the index records a block id that stands on its own line after a table with the table's line range; `[[Note#^id]]` resolves to it; clicking such a link reveals the table; the table editor keeps the `^id` line when it rewrites a table. A pointer that does not resolve is an error state on the chart that names what it looked for, never an empty chart.
6. **Links in a chart file are real links.** The chart file kind reports its `source` link through `Extracted::links`, so a chart shows in the backlinks of its base or note. The chart kind declares how its links are rewritten through the file-kind registry's `links` entry (ADR [2026-12-21, let each file kind say how its links are rewritten on a rename](2026-12-21-let-each-file-kind-say-how-its-links-are-rewritten-on-a-rename.md), built in its own lane first), so renaming the note or the base updates the pointer.
7. **Rendering**: Apache ECharts, lazy-loaded (only importable inside `features/charts/web/`, a startup-graph test pins that the entry chunk never reaches it). One renderer component for the tab, the embed, the full screen and the image. Colours come from the app theme and follow a theme switch. Tooltips never render HTML from data. Multiple series, stacking, a time axis, zoom and pan, legend toggling and tooltips are in the first version. SVG or canvas renderer, the trimmed chunk size and how recolouring is done are settled by a spike at the start of the rendering phase and recorded here as a dated note.
8. **The embed, the same as a drawing's**: `![[Name.chart]]` alone on a line renders the chart as a picture in the note, redrawn when its data or its file changes. A plain click or Enter opens it full screen in core's one full-screen shell (`src/lib/fullscreen-overlay.ts`), where it is interactive (zoom, pan, tooltips, legend). Cmd/Ctrl+click and middle click open the chart's tab (`link-activation.ts`). Esc, the close button and a backdrop press close it. The note is never touched. In the picture itself there is no wheel zoom, so scrolling the note is never captured.
9. **Live**: a chart over a base re-queries on `index://changed` with the debounce Bases embeds use; a chart over a table re-reads when that note is saved; a chart redraws when its own file changes on disk.
10. **Agent commands** (Rust half, working with the app closed except `preview` and `export`): `chart:create`, `chart:update`, `chart:read`, `chart:data` (the resolved table as text or JSON, with warnings), `chart:preview` (asks the running app to render; prints the absolute path of a PNG in the previews folder under the OS temp dir, never in the vault) and `chart:export` (writes `<name>.svg` or `.png` beside the chart). `check` on `create` and `update` validates and writes nothing. Errors list every problem with the key it is about. A managed skill `writer-charts` teaches the loop: create, look at the data, preview, update. The previews folder helper moves from the Excalidraw feature to core and both features use it.

### Consequences

- Good, because charts are live over the vault's own data with one table model, and a drawing-like experience people already know.
- Good, because block ids on tables and the per-kind link rewrite are core gains: tables become addressable, and drawings' links survive a rename.
- Good, because Writer owns the spec: it stays short, is validated with messages an agent can act on, and the library can be replaced.
- Bad, because the first phase is core work (block ids, a Rust table reader, the rewrite hook) before any chart is drawn.
- Bad, because a chart reads the saved note: a table being edited is charted after the save.
- Bad, because Writer's spec covers less than ECharts can do; a need beyond it means extending the spec.
- Bad, because `.chart` files are Writer's own: Obsidian shows the embed as a link to a file it cannot open.
- Neutral: an image of a chart needs the running app in the first version.

## Implementation Plan

Four phases, one at a time, each validated and reviewed before the next.

1. **Core groundwork.** `index/` (block ids on tables: schema, build, `resolve.rs`; an index schema version bump), a Rust table reader (Tauri-free, next to `markdown_mask.rs`) with shared vectors in `shared/` pinned to `features/tables/web/markdown-table.ts`, `src/lib/wiki-links.ts` (reveal a `#^id` table), the tables feature keeping the `^id` line, The per-kind link rewrite is its own lane and decision, landed before this phase.
2. **The format and the data.** `features/charts/rust/` (`chart_file.rs` the YAML model and its validation, `source.rs` the source registry and the table model, `cli.rs` with `chart:create|update|read|data` and `check`, `extract.rs` the file kind and its links, `mod.rs` the `Feature`), `feature.json`, the capability file, a `chart_table` command the web calls, `SPECs/charts-spec.md` kept current.
3. **The view and the embed.** The ECharts spike first. `features/charts/web/` (`index.ts` light, the renderer, the tab view, `embed-decorations.ts` over `src/lib/react-block-widget.ts`, the full screen over `src/lib/fullscreen-overlay.ts`, theme mapping), core page kind `src/components/editor-area/page-kinds/chart.ts` with `claimsWhenOff`, `src/lib/paths.ts` `isChartPath`, the catalog entry for `echarts` (the maintainer approved the dependency on 2026-12-21).
4. **Images and the skill.** `features/charts/rust/ipc.rs` (`chart:preview`, `chart:export` over `host.ask_window`), `web/render.ts`, the previews helper moved to core, the `writer-charts` skill (`BUNDLE_VERSION` bump), "New chart" in the palette and the sidebar's New section.

- **Patterns**: `.agents/skills/writer-feature/SKILL.md`; registry over per-case branches (`docs/consolidation.md`); every command async through `commands::blocking`; no `tauri` types outside `mod.rs` and `ipc.rs` of the feature; the feature reaches Bases only through the core engine and the index; `docs/design.md` for the frame, scroll and overlay rules; `SPECs/link-activation-spec.md` for clicks.
- **Not to do**: no inline `chart` code block; no heading, "above" or positional table pointer; no chart view type inside `.base` files; no raw ECharts option in the file; no second table reader on the web side beyond the pinned twin; no import of the `bases`, `tables` or `excalidraw` feature from `charts`; no network request by the renderer.
- **Tests**: Rust: block ids on tables in the index and their resolution; the table reader vectors; the chart kind's link rewrite (a renamed note or base updates the `.chart` file); the chart file model, validation and round trip with unknown keys; each source to the table model, type inference and overrides, unparsable cells as warnings; aggregation and grouping; the CLI end to end with `check`; the file kind's links; the feature contract. TypeScript: the feature registration and manifest, the startup-chunk test, the page kind on and off, embeds (picture, click to full screen, Cmd+click to tab), redraw on an index change and on a note save, the error states, theme mapping, tooltips never rendering HTML.

### Verification

- [ ] A `.chart` file over `[[x.base#View]]` draws, and changing a note the view matches redraws it without a reload.
- [ ] A `.chart` file over `[[Note#^id]]` draws the table; saving an edit to the table redraws it; removing the id shows an error naming the id.
- [ ] Renaming the note or the base updates the pointer inside the `.chart` file, and the chart is in that file's backlinks.
- [ ] `![[Name.chart]]` shows a picture; a click opens it full screen with zoom, pan, tooltips and legend toggling; Cmd/Ctrl+click opens the tab; wheel over the picture scrolls the note.
- [ ] Bar, line, area, pie and scatter draw; several series, stacking and a time axis work.
- [ ] `writer chart:data` prints the resolved table with the app closed; `chart:preview` returns a PNG path outside the vault with the app open and exits 4 without it.
- [ ] `check` lists every problem of a bad file and writes nothing.
- [ ] With `features.charts.enabled` off: the tab says so, embeds are links, the commands say so, and nothing of ECharts is loaded.
- [ ] The startup graph and the entry chunk never reach `echarts`.
- [ ] The table editor keeps a `^id` line under a table through every edit it makes.

## Pros and Cons of the Options

### F1. Its own file (chosen)

- Good, because charts are separate objects like drawings, reusable in several notes, with their own tab and commands.
- Bad, because a chart under its table takes a second file.

### F2 / F3. A code block in the note, alone or with the file

- Good, because the quick case is one block.
- Bad, because it is Writer-only syntax inside notes, and two places for one thing.

### F4. A chart view inside `.base` files

- Good, because the data binding is already there.
- Bad, because Obsidian has no chart view, so the `.base` file would hold a view Obsidian cannot read, and a note's table could not be charted.

### S1. Writer's own small spec (chosen)

- Good, because it is short, validated, the same for people and agents, and independent of the library.
- Bad, because it has to be extended for needs beyond it.

### S2. The library's format in the file

- Good, because everything the library can do is available.
- Bad, because it ties files to the library, has no field binding to a view, and is hard to validate.

### L1. Apache ECharts (chosen)

- Good, because it covers multiple series, stacking, time axes, zoom and interaction out of the box, in a smaller chunk than Vega, with SVG and canvas renderers.
- Bad, because its option format is its own; Writer translates its spec into it.

### L2. Vega-Lite

- Good, because its spec has a published schema and a field and aggregate model.
- Bad, because it is larger, needs its interpreter mode under a strict policy, and Writer owning the spec removes most of that advantage.

### L3. Others

- Bad, because they have no portable spec, need a DOM for images, or cover time series only.

### T1. Block id only (chosen)

- Good, because it is Obsidian's own way to name a table, survives edits around it, and is an ordinary link.
- Bad, because the index has to learn block ids on tables first.

### T2. Heading, "above" or position

- Good, because nothing has to be added to the table.
- Bad, because it breaks when a table is added or moved, with no error.

## More Information

- Spec: [`SPECs/charts-spec.md`](../../SPECs/charts-spec.md). Model: [`SPECs/excalidraw-spec.md`](../../SPECs/excalidraw-spec.md) and its [ADR](2026-11-18-draw-natively-with-a-built-in-excalidraw-feature-compatible-with-obsidian-drawings.md). Related: [built-in features](../../SPECs/builtin-plugins-spec.md), [file kinds in search](2026-11-18-let-features-contribute-file-kinds-and-text-extractors-to-search.md), [file-name links and rename](../../SPECs/filename-links-and-rename-spec.md).
- Research of 2026-12-21 (prior art and libraries; several sizes are estimates and some pages did not load): Obsidian has no official chart view in Bases, community plugins add chart views mostly on ECharts; Mermaid's charts take inline numbers only; the common spec across tools is type, source, x, y, group, aggregation.
- Revisit when: a real need for a chart with the app closed (a pure-Rust renderer or a sidecar), for CSV or JSON sources, or for options beyond the spec.
- 2026-12-21: accepted by the maintainer ("everything is approved").

## Amended 2026-12-21 (phase 1 as built; decided in auto mode, review)

- A table's block id follows Obsidian's rule: `^id` alone on a line with a blank line before and after. An id written
  directly under the last row (no blank line) is also read as naming the table, so an existing id is never turned into a
  row by the table editor; Writer itself only ever writes the spaced form.
- Ids match without regard to case, and a repeated id names the first table. Only a top-level table can be named; a
  table inside a quote, callout or list item is not, and an id after it belongs to that quote or list.
- The index holds the ids in a `blocks` table (schema 11); the web reveal reads the editor's own syntax tree and the Rust
  reader the one Markdown scanner (`markdown_mask`), pinned together by shared vectors.

## Amended 2026-12-23 (phase 3a as built; decided in auto mode, review)

- The Tauri types of the feature are also in `commands.rs` (the `chart_table` command: window, index, confinement) and
  `bindings.rs` (the `tauri-specta` export of its types), besides `mod.rs` and, from phase 4, `ipc.rs`. It is the layout of
  the other features with commands, and it keeps `mod.rs` to the registration. Every other file stays Tauri-free; the test
  `only_the_glue_of_the_feature_names_tauri` holds the list.

## Amended 2026-12-23 (phase 3b, the ECharts spike and what it settled; decided in auto mode, review)

Measured in headless Chrome on the maintainer's machine, at a pixel ratio of 2; the app's webview was not measured.

- **Canvas.** SVG is as fast for lines (10,000 rows of 50 series: 240 ms against 196 ms) but keeps every mark as a DOM node
  (5,000 points are 5,062 nodes, 50,000 bars 50,052), and the bounds allow 500,000. The renderer is chosen per chart, and
  registering SVG too adds about 20 kB, so phase 4 can register it for `chart:export format=svg` (its server mode needs no
  DOM). Text in a chart cannot be selected with either as ECharts draws it. A canvas has one pixel ratio for life: a change
  of display makes a new chart, and the zoom starts over.
- **Import shape.** `echarts/core` with bar, line, pie, scatter, grid, legend, title, tooltip and the inside zoom is 581 kB
  (194 kB gzip), against 1,122 kB (369 kB) for the full build. In the app's build it is one lazy chunk of 578 kB (195 kB).
- **Recolouring** is the same call as a redraw: the whole option again, with the new colours, merged into the live chart.
  The zoom and the hidden series stay, since the option never names them. ECharts' own `setTheme` is not needed.
- **At the bounds** (10,000 rows of 50 series) ECharts' defaults are not usable: a scatter had not finished drawing when
  the 60 s measurement gave up, and bars take 1.8 s. With its large mode from 2,000 rows, no progressive drawing and lines
  reduced to the extremes of each pixel, two runs over the five forms gave a first draw of 140 to 285 ms, a zoom step of
  40 to 205 ms and a redraw of 140 to 315 ms, in headless Chrome and not in the app's own webview. `MAX_ROWS` stays
  10,000. The answer is 4.3 MB of JSON, parsed in 4 ms; its way through Tauri and the memory it takes were not measured.
- **Tooltips** are elements built with text nodes and handed to ECharts, never a string it would read as HTML.

## Amended 2026-12-23 (phase 4 as built; decided in auto mode, review)

- More than the previews helper moved to core: the whole image command did (`src-tauri/src/ipc/render.rs`, over
  `src-tauri/src/previews.rs`), since the drawings' `export` and `preview` and the charts' differ only in the files, the
  window's topic, the default format and where the image goes. Each feature's `rust/ipc.rs` declares those.
- The socket commands are `charts:preview` and `charts:export`: a socket command carries its feature's id. The CLI's are
  `chart:preview` and `chart:export`.
- An SVG is written by ECharts' own SVG renderer, without a DOM; the view and the PNG use the canvas.
- `chart:export` replaces an image that is there only with `overwrite`, and a tool call with it asks. An image is 960 x 540, in the app's current theme.
