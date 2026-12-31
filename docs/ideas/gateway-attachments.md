# Gateway attachments: generated charts and drawings sent to the user

**The user sending pictures and PDFs to the bot is phase 17** (2026-12-31, [ADR](../decisions/2026-12-31-take-images-in-a-servers-chats-from-the-matrix-room-and-from-the-desktop.md)). What follows is parked for the other direction only.

Status: **parked future work** (2026-12-25). Not planned, no phase, no ADR. The gateway today sends
text only; this idea covers the bot sending a **generated artifact** into the chat room — a chart as
SVG, an Excalidraw drawing as PNG (or SVG) — and, separately, the user sending files the other way.

## Why this is parked rather than a phase

The spec already lists Matrix attachments as "later extensions" (§9.2, phase 3) and voice stays out.
The owner asked (2026-12-25) for the bot to be able to send generated pictures to the user ("generating
a excalidraw or chart and sending it to the user", "gateway should send generated version of the chart
(svg) or png for excalidraw"), recorded the requirement as future work, and ruled it **too big to be
a new campaign phase**: making it real is a renderer problem on a headless host, not a Matrix send
call.

## What exists today (at `feat/server-mode`, 2026-12-26)

- **Sending** is text only: `matrix_transport.rs` `send_message(room_id, body)` →
  `room.send(RoomMessageEventContent::text_markdown(body))` (the Markdown body, via `matrix-sdk`'s
  `markdown` feature). The gateway renders from the same `AgentEvent` sink as the pane (§6.6 of the
  spec) and sends the turn's final assistant text; no media upload path exists in the adapter, the
  core transport trait or the fake transport.
- **Rendering needs the window.** `excalidraw:export` / `chart:export` are the CLI-to-app socket
  commands: they ask the running app window to draw with the real renderer
  (`apps/desktop/features/excalidraw/rust/ipc.rs` → `ipc::render`, `web/render.ts` topic
  `excalidraw:render`; `apps/desktop/features/charts/web/render.ts` topic `charts:render`). The chart
  path is ECharts with the SVG renderer (`echarts-lib.ts` `init(null, null, { renderer: "svg", ssr: true })`
  → `renderToSVGString()`), which is DOM-free in principle. The Excalidraw export is the browser
  webview's own export. A headless host has no window and no webview.
- **Inbound files** (user → bot) are not implemented either: an `m.image`/`m.audio`/`m.file` event is
  not downloaded through encrypted media into the vault's attachment store.
- The vault has one attachment store with existing size/type rules (`apps/desktop/shared/attachments.json`,
  `src-tauri/src/attachments.rs`, `agent/files.rs`).

## Shape if it moves forward

1. **A headless renderer for the two artifact kinds the owner named.** A chart SVG can come from
   ECharts' SSR SVG renderer run off-DOM (a Node sidecar in the image, or a small Rust SVG emitter for
   the chart model — `features/charts/rust` already parses the `.chart` file and its table). A drawing
   PNG/SVG needs Excalidraw's exporter off-window (its bundle in a Node sidecar, or a walk of the
   `.excalidraw` element tree to SVG in Rust, like `layout.rs` computes geometry today). One seam:
   `render_artifact(kind, path) -> Bytes` the gateway calls; on the desktop it may keep asking the
   window.
2. **How the bot decides to send one.** The agent's text usually references a path it just wrote
   (`Created Q4.chart`, `drawings/flow.excalidraw.md`). A turn hook scans the turn's touched files
   for `.chart` and `.excalidraw(.md)` and, when a render succeeds, the gateway uploads it in the
   room after the text — bounded size, one per file, a failure is one short line, never blocks the
   reply. No new agent tool.
3. **Matrix upload.** `matrix-sdk`'s encrypted media path (`m.image`/`m.file` with an encrypted
   attachment, the file in the SDK's media cache or `mxc://`), thumbnail for images; the adapter gets
   a real `send_media` beside `send_message`, the fake transport a test-only capture.
4. **Inbound attachments.** Download an encrypted `m.image`/`m.file` through media into the chat's
   attachment folder with the §`attachments.json` size rules, and append it to the user message like
   the desktop composer does (spec §6.6's "attachments are a later phase").
5. **Voice notes** stay out of scope (spec §1.1: Matrix E2EE voice transcription).

## What must be answered before this becomes a spec

1. **Where the renderer runs.** Node sidecar in the image (new runtime dependency, image size) vs.
   Rust-rendered SVG for both kinds (no new runtime; less faithful than Excalidraw's own exporter for
   text/fonts). The chart SVG is the easy one; the drawing is the decision.
2. **Which artifacts, on what trigger.** Only `.chart` and `.excalidraw` files touched by the turn,
   or any generated `.svg`/`.png` in the vault; does an explicit `/send <path>` command exist too.
3. **Size, limits and failure UX.** Max upload bytes on a Matrix homeserver (often 10–100 MB), one
   image per turn or per file, what the user sees when render or upload fails.
4. **Fidelity and secrets.** A chart can plot vault data: the image is as sensitive as the chat, sent
   only into the same encrypted room; font/theme come from the host settings (`readChartTheme`).
5. **Inbound files.** Type allowlist, size, where they land in the vault, and how the agent is told
   about them (the desktop's `agent/files.rs` path is the model).
6. **Phase placement.** If accepted, it appends a **new** phase after phase 8 (no renumbering: the
   spec's phase list is append-only) — tagged future work in `SPECs/server-mode-spec.md` §9.2 and
   the campaign board.
