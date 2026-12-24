---
name: writer-charts
description: Draw charts of the vault's own data with the `chart:` commands of the `writer` CLI. Use when the user asks for a chart, graph or plot of numbers (bars, lines, areas, a pie, a scatter), wants to see a trend or a comparison from a note's table or a base, or wants a chart changed, looked at, exported or put in a note. A chart is a `.chart` file that names its data and stays current when the data changes. Not for diagrams of how things connect.
---

# Charts from the vault's data

A chart is a small YAML file, `Name.chart`. It holds no numbers: it names a table in a note or a view of a base, and Writer draws it again when that data changes. `chart:create` writes one, `chart:update` changes it, `chart:read` prints it, `chart:data` prints the table it draws, `chart:preview` renders it to an image you can look at, `chart:export` writes the image beside it. All but `preview` and `export` work with Writer closed. In a chat, call these as Writer's tools (`chart_create`, `chart_data`, ...): each `key=value` is an argument and a JSON `spec` is passed as written, with no shell quoting.

Make a chart when the user asks for one, or when a trend, a comparison or a share in their data is easier to see than to read. For two or three numbers, a sentence is better.

## The loop

1. **Find the data.** A base's view, or a table in a note. No table yet: write one in a note, and name it (below).
2. **`create` with the `check` flag.** It reads the source, lists every problem and writes nothing. A wrong column name is answered with the columns the source has.
3. **`create`, then `chart:data`.** It prints the columns with their types, the rows the chart draws and the warnings (the values left out of the chart, and why). Read `chart:data` with the `raw` flag, the source's rows, before you choose an aggregate: without one, each row is a point of its own.
4. **`preview`** and open the printed path with your image reader. Check that the labels are readable, that the form fits the data and that nothing is missing.
5. **`update`** what is wrong, and `preview` again. Only then tell the user it is done.

`preview` and `export` need Writer running (exit 4, `Writer is not running`, otherwise) with this vault open in it (exit 1, `that vault is not open in Writer`, otherwise). Without them, check `chart:data` and say that you have not seen the chart.

## Commands

```
writer chart:create path=Charts/Sales.chart spec='<json>' [check]
writer chart:update path=Charts/Sales.chart spec='<json>' [check]
writer chart:read path=Charts/Sales.chart [format=json]
writer chart:data path=Charts/Sales.chart [raw] [limit=20] [format=json]
writer chart:preview path=Charts/Sales.chart [scale=2] [format=svg]
writer chart:export path=Charts/Sales.chart [format=png] [overwrite]
```

- `path=` is exact from the vault root; `.chart` is added when it is missing. `create` never replaces a file: `update` changes one.
- `spec=` is the JSON itself, `spec=@Specs/sales.json` (a file in the vault) or `spec=-` (standard input).
- `update` takes the keys to change; `null` removes one. `y` is replaced whole.
- `preview` prints the absolute path of a PNG in the OS temp folder, never in the vault. `scale` (0.5 to 4, PNG only) makes small text easier to read; `scale=2` is a good start.
- `export` writes `Sales.svg` (default) or `Sales.png` beside the chart. Use it when the user wants the image, not to look yourself. An image that is there is kept unless you add the `overwrite` flag: add it only for an image you exported yourself in this task. Any other may be the user's own, or a drawing's of the same name: ask, and never delete it to make room.
- Images are drawn in the colours of Writer's current theme, light or dark.

## The data

**A table in a note** is named by a block id: a blank line under the table, then `^id` alone on its line, then a blank line. Letters, digits and dashes.

```markdown
| month      | region | revenue | cost |
| ---------- | ------ | ------- | ---- |
| 2026-01-31 | North  | 1,200   | $400 |
| 2026-01-31 | South  | 900     | $350 |
| 2026-02-28 | North  | 1,500   | $480 |
| 2026-02-28 | South  | 1,100   | $390 |

^sales-2026
```

In the note `Budget`, its source is `[[Budget#^sales-2026]]`. The header names the columns, exactly (case counts). Dates are `YYYY-MM-DD`, with an optional time. Numbers may have thousands separators, a currency sign or a `%`. One cell that is no number (`n/a`) makes its column text, which no series can draw: leave the cell empty, or set `columns` to `number`, and that value is left out with a warning. The chart reads the saved note.

**A view of a base** is `[[Projects.base#Open]]`; without `#View` it is the first view. Its columns are the view's, by property id: `hours`, `file.name`, `formula.total`. The view's filters, sort and limit apply; its grouping does not, the chart groups by itself.

## The file

The spec's keys are the file's keys:

```yaml
type: line
source: "[[Budget#^sales-2026]]"
x: month
y:
  - field: revenue
    aggregate: sum
  - field: cost
    aggregate: sum
    label: Costs
title: Revenue and cost
```

The same chart with one bar per region, as the `spec` of `create`:

```json
{
  "type": "bar",
  "source": "[[Budget#^sales-2026]]",
  "x": "month",
  "y": [{ "field": "revenue", "aggregate": "sum" }],
  "group": "region",
  "stack": true,
  "yLabel": "Revenue"
}
```

- `type`: `bar`, `line`, `area`, `pie`, `scatter`.
- `source`: one link, as above.
- `x`: a column. A date column makes a time axis.
- `y`: a list of series. Each has `field` and optionally `aggregate` (`count`, `sum`, `avg`, `min`, `max`), `label` (its name), `type` (a line over bars) and `axis` (`right`, a second axis for another unit). Every series has an aggregate or none has.
- `group`: a column; each of its values becomes a series. `stack`: `true` piles bars and areas.
- `title`, `xLabel`, `yLabel`; `legend`: `false` hides it.
- `sort`: `x`, `-x`, a series' field or `-field`; with a `group`, `x` or `-x` only. `limit`: at most this many points, after the sort.
- `columns`: the type of a column that was read wrong, `{"revenue": "number"}` (`number`, `date`, `text`, `boolean`).
- A pie takes `x` as its slices and draws the first series only, with no `group`.

A chart draws at most 50 series and 10,000 rows. More is an error, never a cut: combine rows with an `aggregate`, or set a `limit` with a `sort`.

## Choosing the form

- Change over time: `line`. Comparing things: `bar`. A total made of parts over time: `area` or `bar` with `stack`. One whole in a few parts: `pie`. Two measures against each other: `scatter`.
- Few series: past about six, narrow the base's view or make two charts (`limit` cuts points, never series).
- Two units need `axis: right` on one series, and labels that say the units.
- Give a `title` that says what is measured.

## In a note

Embed it alone on its line, `![[Sales.chart]]`: the note shows the chart, and a click opens it full screen. Put it beside the text it supports. Renaming the note, the base or the chart in Writer keeps the links.

Leave the numbers in the table or the base. To change what a chart shows, edit the data there, not the chart. Never copy values into the `.chart` file.
