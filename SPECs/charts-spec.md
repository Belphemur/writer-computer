# Charts (built-in feature)

Decision: [ADR 2026-12-21, chart data in `.chart` files, rendered with ECharts, fed by a base view or a note's table](../docs/decisions/2026-12-21-chart-data-in-chart-files-rendered-with-echarts-fed-by-a-base-view-or-a-note-table.md). Feature folder `apps/desktop/features/charts/`, kill switch `features.charts.enabled` (on by default). Model: [`excalidraw-spec.md`](excalidraw-spec.md). Frame and scroll rules: `docs/design.md`. Clicks: [`link-activation-spec.md`](link-activation-spec.md).

Status: specified 2026-12-21; phase 1 built 2026-12-21; phase 2 built 2026-12-23 (Rust only: the file model, the sources, the table model, the commands, the file kind and its link rewrite; see "Phase 2 as built"); phase 3a, the view's data command, built 2026-12-23 (see "Phase 3a as built"); phase 3b, the tab, the embed and the full screen, built 2026-12-23 (see "Phase 3b as built"); phase 4, images, the skill and "New chart", built 2026-12-23 (see "Phase 4 as built"). Four phases, one at a time; each phase updates this file with what it built and its "Not verified" list.

## What it does

- A chart is a file, `Name.chart` (YAML), with its own tab.
- `![[Name.chart]]` alone on a line shows the chart as a picture in the note. A click opens it full screen, where it zooms, pans and shows tooltips. Cmd/Ctrl+click and middle click open its tab.
- Its data comes from a view of a base (`[[Projects.base#Open by month]]`) or from a table in a note named by a block id (`[[Budget#^sales-q3]]`). The chart redraws when that data changes.
- Agents: `writer chart:create|update|read|data|preview|export` and the managed skill `writer-charts`.

## The file

```yaml
type: line # bar | line | area | pie | scatter
source: "[[Budget#^sales-q3]]" # or "[[Projects.base#Open by month]]"
x: month # a column of the source
y: # one or more series
  - field: revenue
  - field: cost
    label: Costs
group: region # optional: splits each series by this column
stack: true # optional
title: Revenue and cost
```

- `type`: `bar`, `line`, `area`, `pie`, `scatter`.
- `source`: one wiki link, quoted. A base with no view name means its first view.
- `x`: a column. A date column makes a time axis.
- `y`: a list of series. Each has `field` and optionally `aggregate` (`count`, `sum`, `avg`, `min`, `max`; with an aggregate, rows that share an `x` value, and a `group` value, are combined), `label`, `type` (a series may be a line over bars), `axis: right`.
- `group`: a column whose values split each series into one series per value.
- `stack`: stacks the series of bars and areas.
- `columns`: per-column type overrides (`number`, `date`, `text`, `boolean`) when the inferred type is wrong.
- `title`, `xLabel`, `yLabel`, `legend` (`true` by default, `false`), `sort` (`x`, `-x`, a `y` field), `limit`.
- A pie takes `x` as the slices' names and the first `y` as their values.
- Unknown keys are kept when Writer rewrites the file and are reported by `check`. There is no way to pass raw ECharts options.

The exact keys and their validation live in one place, the Rust model (`features/charts/rust/chart_file.rs`, `KEYS` and `SERIES_KEYS`); the CLI help and this section and the skill are checked against it (tests hold `chart:create`'s `spec=` help and the skill to every key and word of the model, and this section to every key).

## Sources

Every source resolves to one table model: named columns, each with a type (`number`, `date`, `text`, `boolean`), and rows of values. The chart code never knows where the rows came from. Sources are one registry; a new source is one entry.

### A base's view

`[[Projects.base#Open by month]]`, the form Bases embeds use.

- Run by the core Bases engine (`index::bases_source::run_base_view`): the rows after the view's filters, sort and limit; the view's columns are the table's columns, named by their property id, typed from the engine's values.
- The view's own grouping and summaries are not used: the chart groups and aggregates itself, so one rule serves both sources.
- Works with the `bases` feature switched off (the engine is core). A view that fails to evaluate is the chart's error state with the engine's message.

### A table in a note

`[[Budget#^sales-q3]]`: the table followed by a line that holds only `^sales-q3` (a blank line between them, Obsidian's way to name a table). Block id only: no heading, position or "the table above".

- The header row names the columns; a repeated name gets a number (`col`, `col 2`) and an empty one is `column <n>`, reported as a warning.
- Types are inferred per column from all its cells: all numbers is `number`, all dates (`YYYY-MM-DD`, with an optional time) is `date`, `true`/`false` is `boolean`, otherwise `text`. An empty cell is no value and does not decide the type.
- Numbers accept thousands separators, a leading or trailing currency sign and a trailing `%` (kept as the number, `12%` is 12). Inline formatting (`**12**`, links) is read as its text; a mark that pairs with nothing is text, so `10~20`, `2*3` and `~8` are never numbers.
- A cell that does not fit its column's type is a warning naming the row and column; the value is left out of the chart, never guessed.
- The chart reads the **saved** note. Edits in an open editor reach the chart at the next save.
- An id that no table has is the error "No table `^sales-q3` in Budget"; an id on something that is not a table says so.

### Not in the first version

CSV files, JSON files, values written in the chart file, search results. The registry leaves room for them.

## Phase 2 as built

Built 2026-12-21 to 2026-12-23. The Rust half of the feature `charts` (`apps/desktop/features/charts/`, kill switch `features.charts.enabled`, on by default), all Tauri-free. Its Tauri command came with phase 3a (below).

| File                                      | What it is                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ----------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `rust/chart_file.rs`                      | The file model: `KEYS` / `SERIES_KEYS`, the strict reading `ChartFile::check` (every problem with its key; unknown keys are warnings), the lenient `source_link` (a `source` written without quotes is read as the link and written back quoted), and the rewrite (`update`: a value replaces, `null` removes; a new key takes its place in `KEYS`, an unknown one goes last). Read and written with the index's YAML front end (`index::yaml::parse`, `emit`, the one emitter, `.base` files' too): key order and unknown keys are kept, comments are not (as for `.base` files). |
| `rust/source.rs`                          | The source registry `SOURCES` (`base`: a base's view, `table`: a note's table): how each claims a link and reads the rows of the file it names.                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `rust/table.rs`                           | The one table model and `type_table`, the one pass that names, types and converts the cells of every source (inference, `columns:` overrides, the number grammar, the warnings).                                                                                                                                                                                                                                                                                                                                                                                                   |
| `rust/series.rs`                          | The spec against the source's columns (`check_columns`) and what a chart draws (`draw`: rows without an `x` left out, grouping, aggregation, sort, limit, at most `MAX_ROWS` points).                                                                                                                                                                                                                                                                                                                                                                                              |
| `rust/extract.rs`, `rust/link_rewrite.rs` | The file kind `chart` (`.chart`, found by its title, its `source` reported as its link) and its rename rewrite.                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `rust/cli.rs`                             | `chart:create`, `chart:update`, `chart:read`, `chart:data`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |

### Rules decided while building

- **Column names.** A base's column is named by the property's canonical id (`Column.key`: `month` for `note.month`, `file.name`, `formula.x`). A note table's column is named by its header cell's plain text (`md_table::plain_text`, "Reading the table"), and every cell is read the same way: `unit_price` and `unit\_price` are `unit_price`, `**Revenue**` and `_Revenue_` are `Revenue`, `[[note|Sales]]` is `Sales`. Columns match exactly (case counts). The names `chart:data` prints, the ones the errors list and the ones `x` / `y[].field` take are the same strings.
- Rows come from the source as they are; a source with no rows, or a column with no value in any row, is a chart without data, not an error: such a column has decided no type, so it is not refused as a series or as a scatter's `x` (decided in auto mode, review). A series over a text column is refused, and the message offers `aggregate: count` or `columns: {<column>: number}`.
- An empty header is `column <n>` (its position); a repeated one gets a number (`cost`, `cost 2`); neither takes a name another header wrote (with a written `column 1`, an empty first header is `column 1 2`); each is a warning.
- A column's type: its `columns:` override, else every value agrees (an empty cell decides nothing), else `text`. A base's values keep the engine's type (a text property `"12"` stays text). A value that does not fit is a warning (`row 2, cost: "n/a" is not a number; left out`, at most five per column, then `cost: 4 more values left out`) and no value. A base's formula that fails on a row is the same warning with the engine's message, under the same cap.
- Numbers: digits with an optional fraction, commas between groups of three, a leading sign, a leading or trailing currency sign, a trailing `%`. No exponent, no `1.234,5`.
- Dates: the Bases grammar (`YYYY-MM-DD`, optional time, optional offset placed on the local clock of the OS zone).
- `y`: every series has an aggregate, or none does (a problem otherwise). Without one each row is a point (with a `group`, see below); with one, rows that share an `x` and a `group` value combine, in the order they first appear. `count` counts the values present in its field (any type); `sum`, `avg`, `min`, `max` take numbers and give no value without any. A series needs a number column unless its aggregate is `count`.
- **A `group` without an aggregate** (decided in auto mode, review): a row's values go into the first drawn row with the same `x` that holds no row of its group yet; otherwise a new row starts. So Jan and Feb by north and south are two rows and stack, and two rows with the same `x` and the same group stay two. The values of one source row stay together: a blank cell holds its place and is not filled by a later row.
- **At most 50 series** (`series::MAX_SERIES`): a `group` with more values (times the number of `y` entries) is a problem on `group`, counted before anything is drawn, since the drawn table is rows times series. Writer's palette repeats after eight colours and a longer legend is not read. More than 50 `y` entries without a `group` is the same problem on `y`.
- **One moment is one value.** Rows share an `x` or a group when their dates are the same moment, however written (`2026-01-01`, `2026-01-01 00:00`, a time with an offset); the first spelling is the one shown. The two instants of an hour that a clock change repeats stay two values when they are written with an offset. Dates sort by the local clock, then the earlier instant first.
- Text sorts and numbers print by the Bases engine's own functions (`bases::value::cmp_str`, `format_number`).
- Series names: the label, else the field, with its aggregate when several series draw the field (`cost (sum)`, `cost (count)`); names that are still the same get a number with a warning, by the rule of the columns; with `group`, the group value (one series) or `label: value` (several); a row with no group value is `(none)`.
- `sort`: `x`, `-x`, the field of a drawn series or `-field` (no value last, both ways); a pie draws its first series only, so the field of another one is a problem (decided in auto mode, review); with `group`, `x` only; a field that several series draw names no one order and is a problem. `limit` applies after the sort.
- A pie draws its first series (a warning when there are more, which are not held to the source's columns or to the aggregate rule); `group` with a pie is a problem; `stack` with a pie or a scatter is a warning. A scatter's `x` is a number or a date column. A series cannot be a pie.
- **Source resolution.** The link resolves from the chart's path with the index (`resolve_link`), a note and a base alike: the index holds a row for every visible file whatever its kind, so a base is found by name or by path with the `bases` feature off, also when it was off from the first scan. A base runs with `this` the base. A note table is read from the saved note; a missing id is "No table `^id` in Note", an id that ends some other line of the note's text (`markdown_mask::trailing_block_id`; code and comments hold none) is "`^id` in Note is not on a table".
- **The rename.** The `source` value is found on its top-level line, rewritten by the note rewriter and written back in its own quotes (a bare `[[x]]` becomes double-quoted); nothing else of the file changes. A `source` written as a block scalar or inside a flow mapping is counted as skipped and left. The referrers are the backlinks (the index holds a chart's link); with the feature off, the name scan.
- **The writes.** `chart:create` refuses an existing path (no overwrite flag), and the check is part of the write (`vault_ops::create_bytes`): a file that appears while the command validates is never replaced. `chart:update` writes only while the file is the one it read, by size, modified time and, on Unix, inode (`vault_ops::write_bytes_if_unchanged`, `Seen`), else "changed on disk while the command ran; run it again". The drawing commands write through the same two functions. `update` and its `check` warn when the file has comments or a second YAML document, which a rewrite does not keep. A byte order mark is no part of the first key; a rename keeps it.
- A chart, a base and a note are read with the 20 MiB guard of every opened file (`code_files::read_text_guarded`).
- `create` and `update` validate the file and read the source and refuse with every problem; a refused `update` writes nothing. An `update` with no key (`{}`) is a usage error (decided in auto mode, review). `check` writes nothing and prints `OK: would …` and the warnings. Warnings print on stdout as `warning: …` lines; about the source, only those of the columns the chart names (`x`, `y`, `group`, `columns`) and of the source as a whole. `chart:data raw` and `format=json` give every one.
- `chart:read` prints the file as JSON (unknown keys included, problems allowed); `format=json` is `{path, spec, source: {link, kind, path}}` (`kind` `base` or `table`, `path` null when it does not resolve).
- `chart:data` prints the summary, the source, the typed columns, the drawn table (`raw`: the source's rows) and the warnings; `format=json` is `{path, type, source, columns, raw, header, rows, total, warnings}` plus `x` and `series` when not `raw`; `limit=` caps the rows printed (`total` stays). `raw` also prints the source of a chart with too many points ("Bounds"), since its rows are how an aggregate or a limit is chosen: the summary then has no counts and the problem is a warning. A wrong column is refused with `raw` too.

## Phase 3a as built

Built 2026-12-23: what the view will ask for, without a renderer. `plugin:charts|chart_table`, called from the web through `chartTable(path)` (`web/ipc.ts`, over the generated `web/bindings.ts`). What draws it is phase 3b (below).

- **One road.** `rust/pipeline.rs` (`load`, then `validate`: `read` checks the file and its source, `series::draw` draws) goes from the file to what it draws, for `chart:create`, `update`, `data` and for `rust/commands.rs`, so the view draws the table `chart:data` prints. `chart_table` takes the chart's vault-relative path, confined (`vault_ops::confine`), and reads the saved file.
- **The answer** (`rust/wire.rs`, `ChartTable`), told apart by `state`:
  - `ready`: `look` (`type`, `stack`, `title`, `xLabel`, `yLabel`, `legend`: the web never reads the file), `source` (`link`, `kind` `base` or `table`, `path`), `columns` (the source's, `{name, type}`), `x` (`{name, type}`), `series` (`{name, field, group, aggregate, type, axis}`), `rows` (`{x, values}`, one value or `null` per series, in their order) and `warnings`. A date is its ISO text on the local clock (`2026-01-31`, `2026-01-31T10:00:00`); `x.type` tells it from text. `source`, `columns`, `x` and `series` are the ones of `chart:data format=json`, from the same types.
  - `problems`: `[{key, message}]`, every one. A file that does not read (not YAML, empty, binary, over 20 MiB) is one problem with the key `file` (decided in auto mode, review).
- The call itself fails only when it is about no chart: no vault, an index still being built, a path outside the vault or that is no `.chart`, no such file.
- **Warnings** are those that bear on the chart, as `chart:create` prints them: about the columns it names and the source as a whole (decided in auto mode, review). `chart:data format=json` gives every one.
- **Bounds.** At most 50 series (`series::MAX_SERIES`) and **10,000 rows** (`series::MAX_ROWS`, the points of the x axis, counted after grouping, aggregation and `limit`), so at most 500,000 values cross. More rows is a problem on `limit` that offers a `limit` or an aggregate, in the commands too (all but `chart:data raw`), never a silent cut: a chart of the first rows only would read as the whole (decided in auto mode, review). It is told before the points are drawn: counted first when each row is a point (`the chart has 600000 points`), else at the first point past the bound (`more than 10000 points`).
- **Off or failed**, the command answers "Feature unavailable", as every feature command does.

## Phase 3b as built

Built 2026-12-23: the tab, the embed and the full screen. The spike's numbers and the choices they settled (canvas, the trimmed import, recolouring, the bounds) are in the ADR, "Amended 2026-12-23 (phase 3b...)".

| File (`features/charts/web/`)    | What it is                                                                                                                                                                                    |
| -------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `index.ts`                       | The registration, light: the slot `page-view:chart` and the editor extension.                                                                                                                 |
| `lib/echarts-lib.ts`             | The only importer of `echarts`; `lib/echarts-loader.ts` is its only door, a lazy chunk that loads with the first chart that has something to draw.                                            |
| `lib/chart-option.ts`            | `ChartTable` to an ECharts option, pure; `structureKey` says when new data is merged into the live chart and when it is drawn from scratch.                                                   |
| `lib/theme.ts`, `lib/tooltip.ts` | The theme's colours, opaque; the tooltip, elements with text nodes.                                                                                                                           |
| `lib/use-chart.ts`               | The data, kept current ("Live").                                                                                                                                                              |
| `components/chart-canvas.tsx`    | The one renderer.                                                                                                                                                                             |
| `components/chart.tsx`           | The chart with its states, source link, warnings and Reset zoom: the one component of the tab (`chart-view.tsx`), the embed (`chart-embed.tsx`) and the full screen (`chart-fullscreen.tsx`). |

Core: the page kind `chart` (`claimsWhenOff`), `isChartPath`, the chart glyph on a sidebar row. Shared pieces in core: `lib/block-embed.ts` (where an embed may stand and its decoration shape), `hooks/use-embedded-file.ts` (from Bases: the file an embed names, its states and their text) and `hooks/use-pane-shown.ts`, all for every embed (Bases, drawings, PDFs, charts; the last for Bases and charts); `embedLinkProps` in `lib/link-activation.ts` (a picture that is a link: the drawing's gestures, first copied here, now one piece for both); `hooks/use-index-changed.ts`, `lib/canvas-colors.ts` (from the graph), `lib/error-message.ts` and `lib/json-equal.ts` (from Bases).

Rules decided while building (all decided in auto mode, review):

- **The x axis.** A scatter's number is a value axis. A date is a time axis, its rows drawn in time order (so `sort: -x` chooses the rows of a `limit`, not the direction). Everything else is one category per row, by place, a repeated name included. Dates that repeat are categories too for bars, lines and areas (on a time axis they would cover each other); points stay on the time axis. A number that is not a scatter's `x` is a name (`2026`).
- Dates are drawn on the wall clock as Rust wrote them (the chart runs on UTC, so no day has 23 hours). Categories and tooltips show them in the format of `appearance.date-format`.
- **The marks of a time axis** are the rows' own dates, in that same format, up to 60 rows (a label that would overlap its neighbour is left out). Zoomed in where none of those dates is in view, ECharts chooses the marks, each written as a whole date, so the axis always names one (decided in auto mode, review). ECharts marks the first of each month or year, so a bar of `2026-01-31` stood beside `Feb` and one of `2023-12-31` beside `2024`. Above 60 rows the marks are ECharts': there a month-end point still sits just before the mark of the next month, and only the tooltip names its date.
- `stack` piles bars with bars and areas with areas, on their own axis; a line is never stacked. `yLabel` names the left axis, or the right one when it is the only one.
- **A pie** draws no slice for a value below zero and says how many it left out, as a warning. With no value above zero it is "No data"; zeroes are never drawn as equal parts. Two slices with one name are two entries in the legend, each with its colour and its switch.
- **A tooltip** over an axis lists every series of the row, read from the table, except those the legend switched off. ECharts only says which row: it thins each dense line on its own and names just the series that kept that point.
- **Long names.** ECharts cuts a title, a legend entry or an axis name only when told a width, so they get one from the chart's box (`fitOption`), again on a resize without sending the data. A tooltip line is cut at 240 px.
- A point with no neighbour in a dense line (more than 60 rows) keeps its marker; the others have none.
- **Colours.** The accent first, then the app's named colours (`shared/project-colors.json`) without the one closest to the accent, in the order blue, green, purple, red, teal, yellow, pink, orange; they repeat past eight. Among the orders of these colours it is the best that starts with blue: neighbours differ by at least 10.6 (OKLab, ×100) under simulated protanopia and deuteranopia in both themes. The dark values are lighter than a palette made for charts would be, and the default orange accent is just under 3:1 on white (2.87).
- **Zoom** is of the axes: the wheel zooms and a drag pans the x axis (both axes of a scatter); a pie does not zoom. "Reset zoom" shows while zoomed. No shortcut, and none of the picture viewers' zoom pieces, which scale an image.
- **An embed** is 320 px high in every state, so nothing under it moves while it loads. It shows the count of warnings as text; the list is one click away, in the full screen. It lists at most four problems.
- **An index being built** shows "Indexing the vault" and is asked again when the index reports a change; it, a failed read and a renderer that did not load or draw have Retry in the tab and the full screen. An embed has none: a click opens the full screen. After a Retry there, an embed whose own renderer had failed still says so until its note is opened again. An embed whose file is not found yet says "Indexing the vault" too, and appears when the scan reaches it.

## Phase 4 as built

Built 2026-12-23: `chart:preview`, `chart:export`, the skill `writer-charts` and "New chart".

**The way of an image.** On a Writer server both are refused before anything is read (there is no window to draw in: `cmd_render::needs_window`) and are not served as tools. On the desktop `chart:preview` (or `export`) checks the chart and its source in the CLI and refuses with every problem, as `chart:data` does, then asks the running app over the socket (`charts:preview`, `charts:export`: a feature's socket commands carry its id). The app asks the vault's window (topic `charts:render`), which reads the table (`chart_table`), builds the view's option (`chart-option.ts`, a picture like the embed) and has ECharts draw it off-screen. The image goes back to Rust, which writes it; the CLI gets one path. With the app closed: `Writer is not running`, exit 4, the drawing commands' rule; with the app open on another vault: `that vault is not open in Writer`, exit 1.

| Piece                                                    | What it is                                                                                                                                                                                                     |
| -------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `src-tauri/src/ipc/render.rs` (core)                     | The one image command: arguments, bounds, confinement, asking the window, checking the answer, the write. Drawings and charts are each two entries over it (`rust/ipc.rs`). Moved from the Excalidraw feature. |
| `src-tauri/src/previews.rs` (core)                       | The previews folder, moved from the Excalidraw feature.                                                                                                                                                        |
| `src-tauri/src/cli/cmd_render.rs` (core)                 | The CLI half: `format=`, `scale=` and the call.                                                                                                                                                                |
| `src/lib/image-request.ts`, `src/lib/new-file.ts` (core) | What the window is asked and answers; the one flow of a "New ..." command (where the file goes, listing it, opening it, what is told when it fails). Both features use them.                                   |
| `web/render.ts`, `chartImage` in `lib/echarts-lib.ts`    | The window's answer. A PNG is ECharts' canvas; an SVG is its SVG renderer writing text, registered for this alone.                                                                                             |
| `rust/commands.rs` `chart_new`                           | "New chart", over core's `vault_edit::create_new_file`.                                                                                                                                                        |
| `skills/writer-charts/SKILL.md`                          | The skill, compiled in, in the session bundle only while the feature is live. Tests hold its commands, parameters, keys, words and limits to the code, and draw its examples.                                  |

Rules decided while building (all decided in auto mode, review):

- **Size.** Every image is 960 x 540 CSS pixels. `scale` (0.5 to 4, PNG, default 1) is its pixels per CSS pixel, so a PNG is at most 3840 x 2160. `chart:export` takes no `scale`, as its row above says; its PNG is 960 x 540.
- **Theme.** The colours and the font of the app as it is now, light or dark, on the theme's opaque background: a preview is what the view draws. (A drawing's image is always light.)
- **Export replaces a file only with `overwrite`** (review fix, 2026-12-23). An image that is there is refused, before the window draws and again by the write: `Rev.svg already exists; pass overwrite to replace it`. A drawing of the same name exports to the same `Rev.svg`, and the file may be the user's own, so the message never says to delete it and the skill keeps the flag for an image the agent exported itself in the same task. A call with the flag asks where `excalidraw:create overwrite` does (`asks_when`). `excalidraw:export` still replaces its last image, as before, and it and both previews refuse the flag.
- **The target is checked again right before the write** (review fix, 2026-12-23), since a drawing can take 20 s: a link at the image's name, wherever it leads (also to a file of the vault, which the image would replace), and a folder that moved or became a link meanwhile, are refused; a folder that is gone is not made again. A call whose caller was told "the command took too long" does not start its write (`ipc::registry::Wanted`); a write already under way at that instant ends.
- **The legend of an image wraps** (review fix, 2026-12-23): every name is there, in rows, with their height kept free under the plot. A tab, an embed and the full screen keep the legend with pages. It takes at most 60% of the height, which 50 series, the most there are, stay under; a pie has no bound of slices, so past that it ends with `and N more`.
- **Bounds.** An answer over 64 MB is refused. At the row bounds (10,000 rows of 50 series) an SVG has 1 MB (lines) to 27 MB (a scatter), drawn in 0.2 to 0.7 s in Node.
- **Nothing to draw** is an error ("the chart has no data to draw"), never an empty image. So is an index still being built.
- **SVG text.** Characters XML cannot hold are left out, and markup in the data or in the font's name is text.
- **`check`** stays on `create` and `update`: neither image command changes the chart.
- **"New chart"** (palette, and "New Chart" in the sidebar's New section) writes `Chart.chart`, or `Chart 2.chart`, `Chart 3.chart` while one is there, next to the open note or in the folder clicked, never over a file (`vault_ops::create_numbered`, "New drawing"'s too). A chart that was made but did not open is told as that, not as a failure to create it. The file holds `type: bar` only, so the tab opens on the list of what is to give (`source`, `x`, `y`), each with what it takes. It asks nothing and does not guess a source from the open note or base.
- **Open as text** under the list of a chart's problems, in the tab and the full screen: the tab has no editor, and without it a new chart could be written only outside Writer or by an agent. A chart that draws has no such button.

## Block ids on tables (core, phase 1)

Built 2026-12-21.

### The rule

From Obsidian's help, "Link to a block in a note" (help.obsidian.md/links, source `obsidianmd/obsidian-help`, `en/Linking notes and files/Internal links.md`): for structured blocks (lists, quotations, callouts, tables) "the block identifier should be on a separate line, with a blank line before and after"; "Block identifiers can only consist of the letters A-Z and a-z, the digits 0-9, and dashes." The same page warns that links to parts of quotations, callouts and tables are not supported (a link names the whole table).

What Writer reads (`md_table::named_tables` in the index; the editor reads its own syntax tree, `findBlockTarget` in `src/lib/block-ids.ts`; both pinned by `shared/block-id-vectors.json`):

- A line that holds only `^id` (blanks around it allowed; letters, digits, dashes) names the table above it when one or more blank lines separate them, and the id **stands alone**: the line after it is blank, opens a code fence, or there is none. Text glued under the id makes it part of a paragraph: no block id. One predicate per side: `standsAlone` (TS), the `alone` check over `markdown_mask::line_classes` (Rust).
- **The id directly under the last row (no blank line)** names the table too, when it stands alone. GFM would read that line as one more row; Writer does not: the editor's grammar ends the table there (`prosemark-core/markdown/blockIdAfterTable.ts`, only for a leaf Lezer took as a table, testing the line itself first so a non-id line costs nothing), the line stays as written, and the index reads it the same way. An id glued between two rows, or followed by text, stays a row. This form is Writer's rule, not Obsidian's documented one.
- **Writer reads the direct form but only ever writes the spaced form** (table, blank line, `^id`). Nothing in phase 1 writes an id; a later writer (phase 2's "name this table") must write the spaced form.
- A table starts only where the editor starts one: a header row and a delimiter row that each hold an unescaped `|`, with the same number of cells, the header not indented (indented is code) and not another block (a setext or ATX heading, `# H | x`, is no table). Its rows end at a blank line or at a line that starts another block (`markdown_mask::line_classes`: a heading, a quote, a fence, a thematic break, a list item that interrupts a paragraph; a lazy `2. x` stays a row); an id after such a block names nothing.
- Only a table of the note itself is named: a table inside a quote, a callout or a list item is not read, and an id after its container names the container (Writer leaves it alone).
- Front matter, fenced and indented code, math blocks, `%%` and `<!-- -->` comments and HTML blocks hold no table and no id (`markdown_mask`, the one Markdown scanner; an id inside a `%%` or `<!-- -->` comment names nothing).
- A paragraph, list item or task line ending with ` ^id` is revealed at that line by a link (the editor's tree; the index keeps only tables in phase 1).
- Ids match without regard to case (Obsidian's block cache is keyed lowercase); a repeated id in a note names its first table.

### Index

- Schema 11 adds `blocks(file_id, block_id, kind, start_line, end_line, id_line)`: one row per id, `kind` `table`, lines 1-based in the file, front matter included. A paragraph or list id would be one more `kind` in the same table. An older index is rebuilt on open (the version check).
- Filled in the parse of every note, so incremental indexing keeps it current; a note with no line that is only a block id skips the Markdown scan.
- `Index::block(path, id)`: the range, `None` when the note has no such id, an error when the note is not indexed. `[[Note#^id]]` resolves with `resolve_link` for the note, then `block`.

### Reading the table

`md_table` (Tauri-free) reads a table's lines into a header, alignments and rows of cells, each with its source text and a plain-text form (`plain_text`); `table_by_block_id(text, id)` and `read_table_by_block_id(root, path, id)` (the saved note, confined to the vault, refused unless it is a Markdown note, read with the 20 MiB cap of `code_files::read_text_guarded`) give "the table `^id` names" for phase 2, from the file, never from a stale index range. It is pinned to the `tables` feature's reader (`scanRow`, `parseTable`, `plainCellText`) by `shared/md-table-vectors.json`, which both sides pass. The plain text follows Markdown: only emphasis and strikethrough marks that pair go (CommonMark's flanking rules, punctuation being `[\p{P}\p{S}]` as in the editor's parser, so a combining mark or a joiner is part of its word; an underscore inside a word never pairs, strikethrough is two tildes), what code holds is as written, and an escaped punctuation character is itself; so `2*3*4` is `234`, as the editor draws it. Known shared defects, pinned not endorsed: a row longer than the header widens the table (GFM cuts it); a pipe inside inline code splits the cell unless written `\|` (the GFM rule, but surprising).

### Links

- `linkAnchor` keeps `^id` for `#^id`; following `[[Note#^id]]`, `[[#^id]]` or `note.md#^id` reveals the table at its header line (`anchorPosition`, `link-activation-spec.md` section 7). A missing id: the note opens at its top, and a Markdown link shows `Block "^id" not found`.
- A rename keeps `#^id` on wiki and Markdown links (`relocate/linkfix.rs`, test `rename_keeps_a_block_id_on_wiki_and_markdown_links`).

### The table editor

Every edit (the commands, Tab and Enter, paste, format on leave, the rendered table's cells) rewrites only the `Table` node, so an id after a blank line was always kept; an id directly under the last row was read as a row and the next rewrite made it `| ^id |  |`. Now that line ends the table, so no edit reaches it. Leaving the table (Escape, Mod-Enter, Enter on an empty last row) puts the caret below the id, never between the table and it. Deleting a top-level table deletes its id line with it; deleting a table inside a quote, a callout or a list keeps the container's id. With a code fence right after the id, delete and leave act as with a blank line. Tests: `features/tables/tests/table-block-id.test.ts`.

## Links

- The chart kind reports its `source` through `Extracted::links`, so a chart is in the backlinks of its note or base and in the graph.
- Renaming or moving the note or the base rewrites the `source` in the file ([`link-rewrite-by-file-kind-spec.md`](link-rewrite-by-file-kind-spec.md)).

## The view, the embed, the full screen

- One renderer component for the tab, the embed, the full screen and the image. ECharts is loaded lazily and is importable only inside `features/charts/web/`.
- **Tab**: the chart, interactive (zoom and pan on the axes, tooltips, legend toggling), with a header naming the source as a link.
- **Embed**: a picture of the chart, redrawn when its data or file changes. No wheel zoom, so the note scrolls. A plain click or Enter opens the full screen; Cmd/Ctrl+click and middle click open the tab. The note is never touched (no selection, document change or undo step).
- **Full screen**: core's one full-screen shell (`src/lib/fullscreen-overlay.ts`): the chart, interactive; header with the chart's name and Close; Esc, the close button and a backdrop press close it; focus returns to the note.
- **States**, each with terse text: loading; no data (the source resolved to no rows); an error naming the cause (a bad file with the key, an unresolved source, a failed view); warnings (unparsable cells, renamed columns) as a count that opens the list.
- **Theme**: colours from the app theme, following a light/dark, accent or contrast change.
- **Safety**: tooltips and labels render data as text, never HTML. The renderer makes no network request.
- **Screen reader**: the canvas is one image named by the chart's name, form and size (`Chart Sales, bar, 2 series, 12 rows`). Limits: the zoom and the legend's switches need a pointer, and colour alone tells lines apart.
- **Off**: with the feature off, the tab says so (Turn on, Open as text), embeds stay plain links, and nothing of ECharts loads.

## Live

- One source of truth: `index://changed`. It covers outside changes and Writer's own saves, and comes once the index holds them.
- Over a base: any batch, since its rows may come from any file. Over a table: a batch with that note. Either: a batch with the chart file (an agent, sync), and a full one.
- Debounced like Bases embeds (200 ms). One request at a time: a change during it asks once more after it, so an older answer never replaces a newer one. The chart on screen stays until the new data is there.
- A tab that is not shown only remembers that it is stale, and asks when it is shown. An embed follows the tab of its note (`hooks/use-pane-shown.ts`, the Bases embeds too).
- An answer equal to the one on screen draws nothing. The compare (`lib/json-equal.ts`) stops at the first difference and builds no text: at the bounds (10,000 rows of 50 series) 4 to 11 ms in Node, against a redraw of 140 to 315 ms.
- A batch that comes during a request always asks once more: the source on screen may be the one the chart is leaving.

## Commands

All take `path=`; all but `preview` and `export` work with Writer closed.

| Command                                                 | What it does                                                                                                                                                                                  |
| ------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `chart:create path=… spec=…`                            | Writes a new `.chart` from a spec (JSON, `@file` or `-`, like the drawing commands). Refuses to overwrite.                                                                                    |
| `chart:update path=… spec=…`                            | Changes the keys given; `null` removes a key.                                                                                                                                                 |
| `chart:read path=…`                                     | Prints the chart's spec (`format=json` for `{path, spec, source}`).                                                                                                                           |
| `chart:data path=…`                                     | Prints the resolved table: columns with types, the rows the chart will draw after grouping and aggregation, and the warnings. `format=json`, `raw` for the rows before aggregation, `limit=`. |
| `chart:preview path=… [format=png\|svg] [scale=0.5..4]` | Asks the running app to render; prints the absolute path of the image in the previews folder under the OS temp dir. Exit 4 when Writer is not running.                                        |
| `chart:export path=… [format=svg\|png] [overwrite]`     | Writes `<name>.svg` or `.png` beside the chart. Refuses one that is there without `overwrite`.                                                                                                |

- `check` on `create` and `update` validates and resolves the source on a copy and writes nothing; it prints `OK: would …` and the warnings.
- Every problem is listed, each with the key it is about and how to fix it (`y[1].field: no column "cots" in the source; columns: month, revenue, cost`).
- The skill `writer-charts` teaches the loop: read the source's columns with `chart:data`, create, preview, update.

## Design rules

Each rule has a test that fails when it is broken.

- **One table model** (DRY): every source goes through the source registry to the same model; the renderer and `chart:data` read only that model.
- **One reader of a note's table**: Rust reads it for the app and the CLI; the web never parses a note for a chart. The Rust and TypeScript table readers share vectors.
- **One renderer**: the tab, the embed, the full screen and the image are the same component and the same translation from the spec to ECharts.
- **One owner of the spec's keys**: the Rust model; the help, the skill and the web's types come from it.
- **Boundaries**: `charts` imports no other feature; ECharts is imported only in `features/charts/web/`; no `tauri` types outside the feature's `mod.rs`, `commands.rs`, `bindings.rs` and (phase 4) `ipc.rs` (decided in auto mode, review: the layout of the other features; as built `ipc.rs` needs none); the startup graph never reaches ECharts.
- **Off must degrade**: switched off, core still opens the file as text and embeds are links.

## Phases

1. Core groundwork: block ids on tables in the index and their resolution, the Rust table reader with shared vectors, revealing a `#^id` table, the table editor keeping the `^id` line.
2. The format and the data: the file model and validation, the source registry and table model, `chart:create|update|read|data` and `check`, the file kind with its links and link rewrite.
3. The view and the embed: an ECharts spike first (renderer choice, chunk size, recolouring on a theme switch, zoom), then the tab, the embed and the full screen. Split in two (decided in auto mode, review):
   - 3a, built: the data command `chart_table`, its wire shape and the typed web client.
   - 3b, built: the spike, the tab, the embed and the full screen. See "Phase 3b as built".
4. Images and the skill: `chart:preview`, `chart:export`, the previews helper moved to core, the `writer-charts` skill, "New chart". Built; see "Phase 4 as built".

## Not verified

Phase 1:

- That Obsidian itself takes the id directly under the last row (no blank line) as the table's name, and that it matches block ids without regard to case; Writer does both (above).
- What Obsidian does with a repeated id in one note; Writer takes the first.
- In a real window: following `[[Note#^id]]` from the editor, a table cell, the fullscreen table, the backlinks and an Obsidian plugin's `openLinkText` scrolls to the table (unit-tested through `anchorPosition`, `linkAnchor` and `openPathAtAnchor`, not in the GUI); a `^id` line under a rendered table shows as a plain line below the widget.
- The Obsidian host's metadata cache has no `blocks` (`vault.ts` builds headings only), so a plugin's `resolveSubpath(cache, "#^id")` still returns null.

Phase 2:

- Two zone-less times and one with an offset in the hour a clock change repeats: the zone-less ones are the earlier instant (`local_time`), where the Bases engine also calls them equal to the later one. `chart:data` prints both instants of that hour with the same local time.
- Two programs saving in the instant between `chart:update`'s last check and its rename: a rename cannot compare (`vault_ops`); `chart:create` has no such window except on a file system without hard links, where a file it creates can be seen half written.
- A chart's link in the graph view (the index edge is tested through `backlinks`, the graph is not driven).
- A base above 5,000 rows: `chart:data` over a synthetic one with 5,000 notes, each its own `x` value, took 0.7 s with a debug build and a warm index (2026-12-23), against 0.6 s for `writer files` on the same vault.

Phase 3a:

- `chart_table` in a running app: its answer is tested on a synthetic vault and the command through Tauri's mock runtime (permissions, no vault, off, failed), not over a real window's index.
- How long 10,000 rows of 50 series (4.3 MB of JSON) take to cross to the web; drawing them was measured in Chrome (ADR, phase 3b).

Phase 3b (the real components were driven in headless Chrome with a fake backend: both themes, tooltip, zoom, legend, live redraw, wheel over an embed, full screen; never in the app's own window):

- Everything in WKWebView and WebKitGTK: the draw times at the bounds, trackpad zoom and pan, a pinch, the crispness of the canvas.
- Opening a `.chart` from the sidebar, the search and Quick Open; a restored session with a chart tab; a rename of an open chart.
- A chart over a real base and a real note redrawing after an edit saved in Writer and one made outside; the source link landing on the base's view and on the table.
- An embed in a real note: arrow keys into and out of its line, no jump of the note while scrolling past, focus after the full screen closes, the wheel over it.
- A window moved between displays of different pixel ratios: Chrome's emulation sends no event for it, so only the redraw was seen, after a resize event.
- An accent, contrast or light/dark change from Settings with a chart on screen, and vibrancy behind a chart's tab.
- The memory of many charts in kept-alive tabs.
- Retry after the ECharts chunk failed to load: a webview may remember the failed import and refuse it again until the window reloads (tested with a fake loader only).
- An embed in a note behind another tab: nothing asked for while hidden, one redraw when shown. A note opened while the first scan of a large vault runs: its embeds appear by themselves.
- The off page and the embeds as links after switching the feature off with a chart open.

Phase 4 (the renderer was driven with the real ECharts in the test runner, SVG and PNG, and the socket commands against a fake window; never through a running app):

- `chart:preview` and `chart:export` end to end: the window drawing off-screen in WKWebView and WebKitGTK, the app's own font in the PNG, both themes, `scale=4`, and an image of several MB on its way from the window to Rust.
- `chart:preview` with the vault's window in the background or minimised, and right after the app starts.
- How an exported SVG looks in other programs: it names the app's fonts and does not hold them.
- "New chart" from the palette and from the sidebar's menu: the file listed, its tab opened, Open as text, and the chart drawn once the text is saved.
- An agent following the skill, and the skill gone from a session's bundle after switching the feature off.
