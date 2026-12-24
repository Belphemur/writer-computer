// The window's answer to `writer excalidraw:export` and `excalidraw:preview` (the socket commands
// in `rust/ipc.rs`, topic `excalidraw:render`): draw the drawing as it is on disk (an open tab
// saves first) as an SVG or a PNG and answer with the image (`lib/image-request.ts`). Lazy: this and
// the exporter load on the first request.
import { readImageRequest, type ImageAnswer } from "@/lib/image-request";
import * as tauri from "@/lib/tauri";
import { renderPng, renderSvg } from "./lib/export-svg";
import { flushLiveView } from "./lib/live-views";

/** A blob as base64, without the data-URL prefix. */
async function base64Of(blob: Blob): Promise<string> {
  const url = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(new Error("could not read the image"));
    reader.readAsDataURL(blob);
  });
  return url.slice(url.indexOf(",") + 1);
}

export async function handleRender(payload: unknown): Promise<ImageAnswer> {
  const { path, format, scale } = readImageRequest(payload, "drawing");
  await flushLiveView(path);
  const text = (await tauri.readFile(path)).content;
  if (format === "svg") return { format, data: await renderSvg(path, text) };
  return { format, data: await base64Of(await renderPng(path, text, scale)) };
}
