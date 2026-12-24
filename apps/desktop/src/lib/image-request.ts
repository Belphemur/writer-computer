// What the window is asked and answers when a feature's file is drawn for the `writer` CLI (a drawing,
// a chart: the socket commands of `src-tauri/src/ipc/render.rs`). Rust writes the file (the socket
// carries no image, and only Rust knows where it may go), so the answer is data, never a path.

export type ImageFormat = "png" | "svg";

export interface ImageRequest {
  /** Absolute path of the file to draw. */
  path: string;
  format: ImageFormat;
  /** Pixels of a PNG per CSS pixel. */
  scale: number;
}

export interface ImageAnswer {
  format: ImageFormat;
  /** The markup of an SVG, base64 of a PNG. */
  data: string;
}

/** The request in `payload`, for a file called `noun`. */
export function readImageRequest(payload: unknown, noun: string): ImageRequest {
  const { path, format, scale } = (payload ?? {}) as Record<string, unknown>;
  if (typeof path !== "string" || path === "") throw new Error(`no ${noun} path`);
  if (format !== "png" && format !== "svg") throw new Error("format is png or svg");
  return { path, format, scale: typeof scale === "number" && scale > 0 ? scale : 1 };
}
