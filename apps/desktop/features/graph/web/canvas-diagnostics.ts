// What the log needs to tell the Linux failure modes apart (issue #8): which WebGL the webview
// gives us, and whether the first frame left any pixel on the canvas. Counts and GPU names only,
// never a note, path or vault detail.

/** "webgl2, renderer X, vendor Y", or why there is no context. Never throws. */
export function describeWebgl(): string {
  try {
    const canvas = document.createElement("canvas");
    const gl2 = canvas.getContext("webgl2") as WebGL2RenderingContext | null;
    const gl = gl2 ?? (canvas.getContext("webgl") as WebGLRenderingContext | null);
    if (!gl) return "no webgl2 or webgl context";
    const dbg = gl.getExtension("WEBGL_debug_renderer_info");
    const renderer = String(gl.getParameter(dbg ? dbg.UNMASKED_RENDERER_WEBGL : gl.RENDERER));
    const vendor = String(gl.getParameter(dbg ? dbg.UNMASKED_VENDOR_WEBGL : gl.VENDOR));
    gl.getExtension("WEBGL_lose_context")?.loseContext();
    return `${gl2 ? "webgl2" : "webgl1 only"}, renderer ${renderer}, vendor ${vendor}${dbg ? "" : " (masked)"}`;
  } catch (e) {
    return `probe threw ${e instanceof Error ? e.name : typeof e}`;
  }
}

/** Largest block one `readPixels` takes (never the whole canvas at once). */
export const TILE = 64;
const MAX_READS = 400;

/** Did the last render leave any non-transparent pixel in the default framebuffer? Scans it in
 *  tiles of at most `TILE` x `TILE` and stops at the first drawn pixel, so a drawn frame costs a
 *  read or two and an empty one a bounded number. Must run inside `afterRender` (the buffer is not
 *  preserved). Null if it could not be read. */
export function hasDrawnPixel(gl: WebGL2RenderingContext): boolean | null {
  try {
    const w = gl.drawingBufferWidth;
    const h = gl.drawingBufferHeight;
    if (w === 0 || h === 0) return false;
    const previous = gl.getParameter(gl.FRAMEBUFFER_BINDING) as WebGLFramebuffer | null;
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    const buf = new Uint8Array(TILE * TILE * 4);
    let reads = 0;
    let found = false;
    // Centre tile first: a drawn graph is usually around the middle.
    const xs = Array.from({ length: Math.ceil(w / TILE) }, (_, i) => i * TILE);
    const ys = Array.from({ length: Math.ceil(h / TILE) }, (_, i) => i * TILE);
    const byCentre = (size: number) => (a: number, b: number) =>
      Math.abs(a + TILE / 2 - size / 2) - Math.abs(b + TILE / 2 - size / 2);
    xs.sort(byCentre(w));
    ys.sort(byCentre(h));
    scan: for (const y of ys) {
      for (const x of xs) {
        if (++reads > MAX_READS) break scan;
        const tw = Math.min(TILE, w - x);
        const th = Math.min(TILE, h - y);
        gl.readPixels(x, y, tw, th, gl.RGBA, gl.UNSIGNED_BYTE, buf);
        for (let i = 3; i < tw * th * 4; i += 4) {
          if (buf[i] !== 0) {
            found = true;
            break scan;
          }
        }
      }
    }
    gl.bindFramebuffer(gl.FRAMEBUFFER, previous);
    return found || (reads > MAX_READS ? null : false);
  } catch {
    return null;
  }
}
