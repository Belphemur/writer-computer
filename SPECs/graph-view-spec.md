# Graph view (UX)

Status: **web half implemented 2026-11-17 (phases 3 to 6), Rust half and `.writer/graph.json` commands pending**. UX of the `graph` built-in feature. The data layer (edges table, snapshot, `graph_slice`, `writer graph:*`) is [`note-graph-spec.md`](./note-graph-spec.md) and its ADR `2026-11-17-represent-the-note-graph-as-one-typed-edge-table-in-the-vault-index` (proposed); section 8.5 there is the data contract this view consumes. Links follow [`link-activation-spec.md`](./link-activation-spec.md). Library ADR: [`docs/decisions/2026-11-17-render-the-graph-view-with-react-sigma-sigma-graphology-and-a-forceatlas2-worker.md`](../docs/decisions/2026-11-17-render-the-graph-view-with-react-sigma-sigma-graphology-and-a-forceatlas2-worker.md).

## 1. Decisions (user, 2026-11-17)

1. **One entry point**: the graph as an editor tab, on the current note's local graph or the whole vault. (The sidebar panel that followed the active note was removed 2026-11-18, section 14.)
2. **Default content**: notes and links only. Tags, attachments, `.base` files and unresolved (missing) notes are off, each with a toggle.
3. **Grouping by any property**, not only tags: a "Group by" control picks a property (tags, folder or any frontmatter key); notes sharing a value cluster together and get that group's color. Off by default.
4. **Edges styled by kind**, label on hover: body link solid and thin, embed dashed, property link colored per property name; arrows when zoomed in. Relationship-property edges are off by default (section 13).
5. **Color groups you define**: an ordered list of rules mapped to colors, first match wins; node size follows link count.

## 2. Surfaces

### 2.1 Global graph tab

- Opened by the palette command "Open graph", the one sidebar header action (graph icon) and `writer://graph` style tab restore. One tab kind `graph` (the page kind declares the tab icon, the same icon as the action); the tab survives restart with its filters and camera.
- One compact icon toolbar above the canvas: search (highlights matches, `Enter` centers the best match), Whole vault or local, node list, Fit (`F`), panel. One side panel to the right of the canvas (Display, Clusters, Filters, section 13). Nothing floats over the canvas but the info card of a selected node.
- The tab opens on the current note's local graph at the remembered depth (2 by default); with no note open it shows the whole vault. "Whole vault" drops the depth, the toggle returns to it.

### 2.2 Local graph (in the tab)

- The tab centered on a note with a depth (slider 1 to 5, default 2, remembered in `display.depth`): the neighbourhood of that note, drawn larger with a ring. "Focus here" recenters it. There is no sidebar panel (section 14).

## 3. What is drawn

### 3.1 Nodes

- A note is a circle; its label is the file name without `.md`, shown by the label mode (section 13: on hover by default), always for the center, selected notes and search matches.
- Size: `base + k * sqrt(degreeIn + degreeOut)`, capped.
- Optional nodes, each a toggle in Filters: **Tags** (a tag node per tag, edges from notes; nested tags link child to parent), **Attachments** (images and other files, square), **Bases** (`.base`, diamond), **Missing notes** (unresolved targets, hollow and dimmed; clicking one offers "Create note").
- **Orphans** (no edges) toggle, on by default in the global graph.

### 3.2 Edges

| Kind     | Style                           | Hover                     |
| -------- | ------------------------------- | ------------------------- |
| link     | thin solid, neutral color       | "links to"                |
| embed    | thin dashed                     | "embeds"                  |
| property | solid, color per property label | the label, e.g. `manager` |

**One edge per pair of notes** (2026-11-18). Every link between the same two notes, of any kind and in both directions, is one drawn edge (`mergePairs` in `model.ts`, the one place; the reducers, the overview aggregation and the layout all read it). It keeps its parts (`kind`, label, direction, count) and the total count (width grows slightly with it, and it is the layout weight, so heavily linked pairs pull harder). The edge is neutral grey unless every part is the same property (then that property's colour, and dashed only when every part is an embed); the arrowhead (from Detail) is drawn only when every part runs the same way. No edge carries a permanent label: hovering the edge, or either of its notes, shows one terse line of what makes the link, each kind once, e.g. `links to · embeds · owner` (the tooltip on the edge, the edge label per label mode on its notes).

**Clutter.** Zoomed out (`lod.ts`, `EDGE_LOOK`) edges are faint and thin (Overview 0.12, Structure 0.18) and grow to 0.55 at Detail and 0.85 in Close-up. With a note hovered, focused or selected, only its edges keep full strength and the rest drop to 0.05 (`EDGE_DIM`). The edge tooltip is cleared when the camera moves or the level changes, so it never floats without a hover.

### 3.3 Filters panel

- Search query (same syntax as Search in notes: `path:`, `tag:`, words), applied as "show only matches and their links".
- Toggles: Tags, Attachments, Bases, Missing notes, Orphans.
- Include (folders) and one Exclude list of folders and name patterns (section 16.5).
- Edge kinds: Links, Embeds, Properties, with one checkbox per property label under Properties (from `writer graph:relationships`).
- Folders: include and exclude lists.

### 3.4 Groups panel

Two independent tools that combine:

1. **Color rules**: ordered list; each rule is a query (`path:`, `tag:`, `[property:value]`, words) and a color; first match wins; unmatched nodes use the accent color. Drag to reorder.
2. **Group by**: none (default) or a property: `tags`, `folder`, or any frontmatter key from the property list (Writer property types included, enums too). Each distinct value is a group: a soft force pulls its notes together, a faint hull is drawn behind the cluster with the value as label, and the group gets a color from a fixed palette unless a color rule matches first. A note with several values (a list property, several tags) joins its first value's group and draws a thin link to the others' hulls. A nested tag groups at its top segment by default, with a "nested level" control (1 to 3).

## 4. Interaction

- **Click a node**: open the note, following the link-activation rule (left click current tab; middle click and `Cmd`/`Ctrl`+click a background tab; `Cmd`/`Ctrl`+`Shift`+click a new active tab).
- **Drag a node**: moves it and pins it there until double-click or "Unpin all"; pins are per graph tab and keyed by path.
- **Right click a node**: Open, Open in new tab, Reveal in sidebar, Focus here (global graph: set as center with depth), Copy link, Attach to agent chat (when the agent feature is on).
- **Canvas**: scroll to zoom, drag to pan, `F` fit, `Esc` clears search and focus, arrow keys move between neighbours of the focused node, `Enter` opens it. Every node is reachable by keyboard and screen readers get a list fallback ("Nodes" list of the visible slice).
- **Camera** (`camera-fit.ts`, wired in `graph-canvas.tsx`): one fit function (the bounding box of the notes, group anchors excluded, with 12% padding, animated unless reduced motion). While the layout runs the camera follows the growing box (instantly); the first wheel, press or drag (including dragging a note) hands the camera to the user, and it stays theirs until a new layout (a new slice, depth, Whole vault, cluster-by or grouping change) begins. When the layout settles, the camera fits for good if it still follows, or if a restored saved view shows no note at all. The Fit button and `F` call the same function and make the camera follow again. A restored saved camera is the user's until the next new layout. The canvas also observes its container (sigma only listens to window resize), so a pane, tab or side panel size change resizes it and, while following, re-fits.
- **Live updates**: an edit that adds or removes a link updates the graph without resetting the camera; new nodes fade in near their neighbours.

## 5. Scale

- The global graph requests at most 10,000 nodes (highest degree first, per the data contract); a banner says "Showing 10,000 of N notes, refine with filters" when truncated.
- Hubs above 300 links are drawn but not auto-expanded in the local graph.
- Layout runs in a Web Worker; the canvas renders with WebGL so 10,000 nodes stay interactive. Libraries (ADR above, user's go 2026-11-17): `@react-sigma/core` over `sigma` 4 (WebGL), `graphology`, and `graphology-layout-forceatlas2`, whose synchronous iteration runs in our own module worker (`layout.worker.ts`), never a blob worker.

## 6. Settings and persistence

- The feature `graph` (kill switch `features.graph.enabled`) contributes a settings page: default depth of the local graph, label zoom threshold, forces (center, repel, link distance, group pull), animation on or off (also off when the OS asks for reduced motion).
- Filters, color rules and group-by are saved per vault in `.writer/graph.json` (Writer's own folder; never `.obsidian/graph.json`). The file keeps the one `global` section; a `local` section left by an older version is ignored.
- Camera and pins are per tab state (session restore), not in the vault file.

## 7. Agent integration

- With the agent feature on, the selection in the graph (one or more nodes, shift-click to add) can be attached to a chat with "Attach to agent chat", which sends paths, as `@` does.
- The graph context block for the prompt is the data spec's section 8.2; the view adds nothing to it.

## 8. Phasing

1. Data layer phases 1 to 3 of `note-graph-spec.md` (edges, readers, `writer graph:*`, `petgraph` snapshot): no UI.
2. `graph_slice` and `graph_stats` commands (8.5), library ADR.
3. Global graph tab: nodes, edges by kind, click and hover, filters, search.
4. Local graph (a depth in the tab; the sidebar panel of this phase was dropped, section 14).
5. Groups: color rules, then group by property with hulls.
6. Agent attach, keyboard navigation polish, list fallback.

## 9. Non-goals

- 3D graph, timeline playback, editing links by drawing edges.
- Storing positions in the index or the vault file (pins live in tab state only).
- Reading or writing `.obsidian/graph.json`.

## 10. Open questions

None. Decided 2026-11-17 (proposed defaults taken); superseded 2026-11-18 (section 13): a click selects and shows an info card, the gestures of the link table open, the local graph defaults to depth 2. ForceAtlas2 stays on 0.10.1; 0.11.0-rc1 (`backgroundIterations`) only if layout settling is measured too slow.

## 11. Implementation notes (web half, 2026-11-17)

- Code: `apps/desktop/features/graph/` (`feature.json`, `settings.schema.json`, `web/`, `tests/`). The page kind `graph` is core's (`page-kinds/graph.ts`, `Location` is a closed union, like `base`); its body is the lazy slot `page-view:graph`; the tab keeps camera and pins in its location (session), the vault keeps filters, color rules and Group by.
- One model (`model.ts`: slice to `GraphSpec` with the filters applied, then `applySpec` in place keyed by path), pure reducers (`reducers.ts`), the ForceAtlas2 worker supervisor (`layout.ts`, factory injected), groups and hull geometry (`groups.ts`, `hulls.ts`), one surface hook (`use-graph-surface.ts`).
- Group pull is a hidden anchor node per group with weighted edges from its members (ForceAtlas2 has no custom force). Tag nodes are built client-side from `GraphNode.tags` (the slice contract has no tag nodes). Property-based color rules and Group by read frontmatter through the core `index_get_metadata`, only when a rule or the property needs it.
- "Attach to agent chat" goes through the service `agent.context` (`features/agent/web/api.ts`), absent while the agent is off.
- At 10,000 nodes labels are hidden below the zoom threshold, and sigma's label grid (largest, so highest degree, first) limits the rest; hover, focus, search and center always label; edge hover hit-testing turns off when zoomed out past a camera ratio of 3.
- The layout worker is our own module over ForceAtlas2's synchronous API (`layout.worker.ts`, `layout-worker-core.ts`, `layout-worker-client.ts`), bundled as its own file; the CSP is `worker-src 'self'` with no `blob:` anywhere (the library's own `/worker` entry builds a blob worker, so it is not used).
- Pending: `.writer/graph.json` needs two Rust commands (`graph_config_read`, `graph_config_write`, see `web/ipc.ts`); until they exist the view uses defaults and does not save. Not verified in a real window: WebGL rendering, edge dashes and arrows, the center ring, hulls, drag-to-pin, frame rate at 10,000 nodes.

## 12. Level of detail (semantic zoom)

The graph shows more the further you zoom in and less the further you zoom out. One function (`features/graph/web/lod.ts`) turns the camera into one of four levels; it lives in the stage.

**Measure.** The on-screen spacing between neighbouring nodes in pixels: `min(width, height) / (sqrt(nodes) * cameraRatio)`. A 40-note graph at "fit" is already in Detail; a 10,000-node graph at "fit" is in Overview. The setting "Label zoom" scales the spacing, moving every boundary at once.

**Table (the one place the numbers live, `LOD_TABLE`).** A level starts at its minimum spacing; moving to a finer level needs 15% more zoom than the boundary and moving back 15% less (hysteresis), so the view never flickers at a boundary.

| Level     | From spacing | Nodes                                                                              | Edges                                                                            | Labels                                                 | Other                                    |
| --------- | ------------ | ---------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- | ------------------------------------------------------ | ---------------------------------------- |
| Overview  | 0 px         | Grouped: one bubble per group, sized by note count. Flat: top hubs plus faint dots | Grouped: one line per pair of groups, width by link count. Flat: hub to hub only | Bubble: "value (count)". Flat: hubs only               | A click on a bubble zooms into the group |
| Structure | 8 px         | Every node a dot sized by degree                                                   | Thin and faint, kinds by color only (no dashes, no arrows)                       | Hubs, plus hovered, searched, center and focused nodes | Edge hover off                           |
| Detail    | 28 px        | As today                                                                           | Style by kind (dashed embeds), arrowheads                                        | Every node in view, within sigma's label grid density  | Edge hover with its label; hulls visible |
| Close-up  | 110 px       | Cards                                                                              | As Detail, and property labels drawn on the edges                                | Titles are on the cards                                | Missing notes show "Create note"         |

**Overview grouping.** One bubble per cluster (section 13: Group by, else folders or communities) when there are at least two; else the flat hubs mode (1.5% of the nodes by degree, at least 5). Notes with no value join "Other". The aggregation (counts, group-to-group link counts) is computed once per slice or grouping change (`aggregate.ts`); a frame only places each bubble at the centroid of its members (`overview.ts`, a canvas layer over the stage) while the reducers hide the sigma nodes and edges.

**Close-up cards.** An HTML overlay (`cards-layer.tsx`) for at most 150 nodes in view (center, hovered and focused first, then by degree): title, up to 3 tags, the note's type or status value. Chosen over a sigma node program because the cost is bounded by the cap however big the graph is, the browser lays out and keeps the text crisp, and a node program would need a text atlas and GLSL for tags and statuses. The overlay takes no pointer events; clicks and hover still reach sigma's picking.

**Card value (needs the Rust half).** The card's type or status comes from the slice, never from reading a note on the web side: `GraphNode.cardValue?: string | null` (the first set value of the properties the request names) and `GraphSliceArgs.cardProperties?: string[]`, filled from the setting `graph.card-properties` (default `type, status`; the user may name an enum property). Until `graph_slice` returns it the card shows no value line.

**Transitions.** At a level change the scene fades in (opacity from 0.3 to 1 over about 220 ms, nodes, edges and bubbles alike); instant when "Animate" is off or the system asks for reduced motion.

**Performance.** The overview draws at most a few hundred bubbles and 400 lines, or about 150 hubs with faint dots (sigma only), so 10,000 notes stay smooth zoomed out; real frame rate is a manual check.

## 13. Clusters, label modes and the side panel (2026-11-18)

ADR: [`2026-11-18-cluster-the-graph-by-detected-communities-and-open-it-on-the-current-notes-local-graph`](../docs/decisions/2026-11-18-cluster-the-graph-by-detected-communities-and-open-it-on-the-current-notes-local-graph.md). All options live in the surface's `display` object of `.writer/graph.json` (`labels`, `clusterBy`, `depth`); `graph_config_write` refuses an unknown value.

**Clusters.** Cluster by `communities` (default) or `folder` (top-level folder); an explicit Group by wins. Communities are Louvain (`graphology-communities-louvain`, fixed seed, run in the layout worker module on a fresh worker when a slice loads, `communities.ts`, `use-clusters.ts`). The name is the cluster's most-linked note, the tooltip subtitle its most common tag; clusters under 3 notes join "Other" (`clusters.ts`). The result is an ordinary group set, so hulls (name and count, from the structure level up), the overview bubbles (name and count; a click zooms in) and the Clusters list need no special case. ForceAtlas2 is tuned to separate clusters (repulsion `repel / 2.5`, gravity `center / 40`, the cluster anchors pull members together).

**Label modes** (`display.labels`, decided only in `lod.ts`): `hover` (default) labels the hovered node and its neighbours, the selected, focused and centered notes and search matches; `zoom` is the level-driven behaviour of section 12; `always` lets sigma's label grid place every node (hubs first). Edge labels (property names): in `hover` only on edges touching the hovered, focused or selected node, from the detail level; otherwise close-up only. Close-up cards: in `hover` only for the hovered, focused and selected notes; in `zoom` and `always` the 150-card cap. Hover is a view-state patch and a sigma refresh: no layout, no refetch.

**Edge kinds.** Links and embeds are on; Properties is off until enabled in Display (with one checkbox per label), and the `graph_slice` request carries only the enabled kinds. The slice depth goes to 5 (`MAX_SLICE_DEPTH`).

**Side panel** (`side-panel.tsx`): Display (Labels, Cluster by, Depth when local, edge kinds), Clusters (colour, name and count, largest first; Group by and colour rules under "Group by and colors"), Filters (search, node kinds, folders). No explanatory text.

**Interaction.** Hover dims all but the node and its neighbours; a click selects and shows the info card (title, folder, tags, Open, New tab, Focus, Unpin while pinned); middle and Cmd/Ctrl clicks open through the link gesture table; a double click opens; dragging pins; Escape or a click on the background clears the selection.

Not verified in a real window: hulls and bubble look, label density, the card position, drag-to-pin, 10,000-node frame rate. The detection measured about 100 ms for 10,000 notes and 30,000 links in the unit benchmark (off the main thread in the app).

## 14. Tab only, loading progress and tab icon (2026-11-18)

**Tab only.** The "Local graph" sidebar panel is removed (contribution, component, the `local` config section). The one entry besides the palette command is the sidebar header action "Open graph" (a graph icon at the top right of the sidebar); it opens the tab on the active note's local graph, or the whole vault without one. The panel switcher shows only when another feature adds a panel.

**Progress** (`progress.ts`, `graph-progress.tsx`; the phase comes from `useGraphSurface`, which sequences the fetch, the clusters and the layout). Until a first frame is drawn, a centred spinner with one status line, by phase: "Loading notes..." (the `graph_slice` fetch), "Finding clusters..." (the Louvain worker), "Laying out..." (until the canvas reports a drawn frame of the current spec), plus "1,284 notes - 3,902 links" once known. After the first frame, a change of depth, Whole vault, filters or Cluster by shows the same status line as a small pill at the top and keeps the drawn graph. The quiet refetch after an index change shows nothing. An error shows inline with Retry. Without WebGL (list fallback) the layout phase is not shown.

**Tab icon.** A page kind declares `icon` once (`PageKindInput.icon`); the tab strip draws it before the title for any kind. The graph kind's icon is the one the sidebar action uses (`GRAPH_ICON`).

## 15. Layout bounds and cluster separation (2026-11-18)

**Bounded.** ForceAtlas2 with gravity pulls every node to the origin in proportion to its mass, `adjustSizes` stays off, and a 250-note graph settles inside about +-450 units (measured; sigma then rescales any extent into view, so a large extent cannot blank the canvas). A step with a non-finite position is never applied: the run stops, the last good positions stay, and a warning with counts only is logged (`layout-worker-client.ts`).

**Separation.** Clusters are known before the layout runs for a grouping, so `seedGroups` (`groups.ts`) places each group's centre on a ring around the origin (radius 14 per square root of the note count), scatters its members around the centre (8 per square root of the group size, a stable hash) and puts its anchor there; links across groups weigh a quarter of links inside (`INTER_GROUP_WEIGHT`). `linLogMode` was measured and rejected (clusters 6x wider). The metric (`graph-separation.test.ts`): the mean over clusters of the distance to the nearest other centroid divided by the cluster's mean radius. Measured with the shipped settings: about 10 with 90% of links inside the clusters, 4.5 with 60%; the same fixture started unseeded with equal weights gave 2.1 (the overlapping ball of the bug report). Tests require above 5 and above 3.

**Diagnosis of "the graph appears and disappears".** Not reproducible without WebGL: the layout is finite and bounded (above), sigma's `autoRescale` keeps any extent in view, and no phase unmounts the canvas. What the code did wrong was the camera: it was set once, before the layout moved anything, to a zoomed-in view of the current note (or a saved view of an older layout) and never again, so once the layout and the clusters re-placed the notes the view could rest on empty canvas, and a container that changed size after mount was never resized. Fixed by the camera rules above (section 4) and a debug-level log at each settle (counts, camera ratio, level, whether the view is empty; never names or paths).

## 16. Heavily linked vaults (2026-11-18)

Display and filter settings live in `.writer/graph.json` (`display.hubThreshold`, `display.linksPerNote`, `filters.exclude`; `normalizeConfig` in `config.ts` keeps them in range, `config_file.rs` refuses a write outside it). Decision record: the 2026-11-18 addendum of the cluster ADR.

**16.1 Collapsed clusters and drill-down** (`drill.ts`, `use-graph-surface.ts`). In Whole vault, with two or more clusters and no search typed, the canvas draws one `cluster` node per cluster (sized by its note count, labelled "Name (n)", in the cluster colour) and one line per pair of clusters (width by merged link count, `aggregate.ts` does the counting). They are ordinary graph nodes, so layout, hover, fit and labels are the graph's own. A click opens that cluster alone: its notes and links plus one stub per other cluster it links to ("-> Name (n)", n the links), each stub joined to the notes that link there; a click on a stub opens that cluster. The toolbar shows "< All clusters" and the open cluster's name; the button returns. Every step is a new layout, so the camera fits (section 4). The local graph and a typed search never collapse. Cluster nodes are not selectable and have no context menu.

**16.2 Hubs on demand** (`hubSet` in `lod.ts`, `reducers.ts`). Notes with more links than "Hub links above" (default 50; empty is off) keep their dot and label; their edges are hidden until the hub is hovered, focused or selected. Decided per frame in the edge reducer from a set computed per spec, no refetch.

**16.3 Links per note** (`strength.ts`). "Links per note" (All, or 1 to 10) keeps each note's strongest merged links: strength is the link count, plus one when the pair links both ways, plus one when both ends are in the same cluster; an edge stays when it is in the top k of either end (so a quiet note keeps its link to a hub). Computed once per spec, on the notes drawn (the collapsed view counts every link).

**16.4 Search and hulls.** Matches draw their label in the theme text colour on a theme plate and everything else fades; the cause of the black labels was that no node or edge style set a label colour, so sigma's default black showed on the dark canvas. Every label now takes its colour from the theme (`GraphTheme.label`, `text`, `labelBackground`). `Enter` in the search box walks the matches best first (wrapping), `Shift+Enter` back, centring on each. Cluster hulls (fill and name) draw only for the cluster of the hovered, focused or selected note; the colour stays on the dots and the side panel lists the clusters.

**16.5 Exclude and the depth hint** (`exclude.ts`, `filters-panel.tsx`). The one Exclude list holds folders (`Archive`) and name patterns (`agent__*`, `####-##-##*`; `*` any text, `#` a digit, matched against the file name). Presets, detected from the notes of the slice, toggle an entry in one click: a `prefix__*` name shared by at least 5 notes, date-like daily (`####-##-##*`) and weekly (`####-W##*`) names and recaps (`*recap*`) with at least 5 notes, and folders named daily, weekly, recap(s), journal, archive or template(s) with at least 3. An older file's `excludeFolders` is read as `exclude`. Beside the depth slider a line "Depth N covers most of the vault" shows when the notes the depth reaches are more than 60% of the vault's notes (`graph_stats`); the default depth stays 2.

**16.6 Hovering a cluster** (`hulls.ts`, `graph-canvas.tsx`). A hull also shows, with its name and count, while the pointer is over the cluster's area (from the structure level up): `hoveredCluster` in the one view state, and `activeGroupKeys` is the only visibility rule (cluster of the hovered, focused or selected note, plus the hovered cluster). `computeHulls` is the one geometry (viewport pixels, computed once per render and only when drawing or hit testing needs it); `pickHull` tests the point against the polygon grown by the draw padding (inside, or within `PAD` of an edge, so round corners match the fill) and takes the smallest padded area when several contain it. The pointer is read from sigma's `moveBody` (viewport coordinates), throttled to one hit test per animation frame, and a change only schedules a style refresh (`skipIndexation`), no layout, no fetch. A note under the pointer wins (its hover clears the area hover and dims by neighbours); leaving the area or the stage clears it. The other clusters' notes fade like on a note hover (edges keep their style). The cursor is a pointer over a hull; a click on a hull, not a note, fits the camera to that cluster's notes (`fitTarget` over `groupPoints`) and hands the camera to the user. A wheel zoom under a still pointer does not re-test until the pointer moves.

Not verified in a real window: the look of collapsed clusters and stubs, hover-only hulls, area hover and its fade, the hull click zoom, label plates on the dark theme, and the preset buttons in the panel.

## 17. Linux and failures (issue #8)

The webview on Linux is WebKitGTK. The Graph tab never renders there while it works on macOS, so the graph never stays blank and says what it saw: every failure is logged (local log, `app` source, never a note, path or vault detail; error text that can carry a path is not logged) and shown as one terse line over the node list, with the detail in the log only.

**What the log tells apart** (info lines, once per mount or run):

- `graph mount: webgl probe passed|failed, <webgl2|webgl1 only>, renderer ..., vendor ...` (`canvas-diagnostics.ts`).
- `graph layout worker started`, then `graph layout worker first message after N ms`. No message within 3 s is a warning (`graph worker failed (no message within 3000 ms)`) and the layout moves to the main thread: a silent worker is detected and recovered.
- `graph first frame drawn: N nodes after M ms, canvas pixels drawn: yes|no`: the first frame of a graph with notes (an empty graph's frame is skipped), then one bounded readback inside that `afterRender` (tiles of at most 64 x 64, stopping at the first drawn pixel). `no` with a note in view also warns `graph first frame produced no pixels (WebGL drew nothing)`. `yes` with a blank screen points to compositing (WebKitGTK DMABUF on some KDE/NVIDIA setups, which no check in the page can fix): try starting Writer with `WEBKIT_DISABLE_DMABUF_RENDERER=1`.
- A canvas with a size, notes and an active tab that has not drawn after 5 s: warn `graph canvas never drew`, "The graph could not draw." with Reload graph. This cannot catch the blank-compositing case above (`afterRender` does fire there).
- Sigma's `render` (called from `requestAnimationFrame`, outside React) is wrapped once per canvas, so each tab owns its errors: `graph render error: <Class> at <top frame>` and the same message. Errors are logged by class and top frame only, never their message (graphology puts note keys in them). There is no global `error` listener.

**Failures and what shows**

- No `webgl2` context: error `graph needs WebGL 2...`, "WebGL 2 is unavailable. Showing a list." No fallback renderer: sigma 4 is WebGL only and a Canvas 2D drawer would be a second renderer. The list opens notes like the graph.
- Sigma throws while it mounts: caught by a boundary (source `react`, with the component stack), "The graph could not draw." and Reload graph. Context lost: error `graph WebGL context lost`, Reload graph.
- The slice fails to load: error `graph slice failed (<ErrorClass>)` and "Could not load the graph: ..." with Retry. (The IPC wrapper's raw text may still reach the log elsewhere; tracked in TODOS.)
- The canvas area has no size for a second while the tab is active: warn `graph canvas area has no size` and "The graph area has no size." Sigma runs with `allowInvalidContainer`, so this watcher is the only path for it; the line clears when the tab goes inactive, remounts or gets a size.

**Worker.** The layout worker is a module worker built as an ES module (`worker.format: "es"` in `vite.config.ts`; a tidy-up, the IIFE wrapper differs only by the wrapper). If it throws on creation or fires an `error` event, one module-level fact (`workerBroken`) is set, logged once, and every later layout and cluster job runs on the main thread. A worker that is only silent for 3 s (rechecked on a following tick, so a reply on the same tick wins) moves that run alone to the main thread and is not remembered. The inline layout runs ForceAtlas2 in time-capped ticks: about 8 ms of work and at most 20 iterations per timer tick (a batch took 225 ms at 10,000 notes, which froze the window), and stops by itself after 3 s (a worker's settle budget is up to 20 s), so a big graph settles less than with a worker but never blocks input.
