// The theme's colours for a canvas (docs/design.md section 5). A canvas library parses plain colour
// strings, not CSS variables or `color-mix()`, and the app's tokens are translucent (macOS
// vibrancy shows through them), so each variable is resolved by the browser and composited over an
// opaque base into `rgb()`. Used by the graph (`features/graph/web/theme.ts`) and the charts
// (`features/charts/web/lib/theme.ts`).

/** The base when the caller names no variable for it. */
const DARK_BASE = "rgb(30, 30, 34)";
const LIGHT_BASE = "rgb(255, 255, 255)";

/** `css` (any colour the engine understands: `rgb()`, `color(srgb ...)`, `oklch()`, a resolved
 *  `color-mix()`) composited over the opaque `base` and read back as `rgb()`; null when the canvas
 *  is unavailable (a test DOM). One 1x1 canvas, reused. */
let scratch: CanvasRenderingContext2D | null | undefined;
function opaque(css: string, base: string): string | null {
  if (scratch === undefined) {
    try {
      const c = document.createElement("canvas");
      c.width = c.height = 1;
      scratch = c.getContext("2d", { willReadFrequently: true });
    } catch {
      scratch = null;
    }
  }
  if (!scratch) return null;
  scratch.globalCompositeOperation = "source-over";
  scratch.fillStyle = base;
  scratch.fillRect(0, 0, 1, 1);
  scratch.fillStyle = css;
  scratch.fillRect(0, 0, 1, 1);
  const [r, g, b] = scratch.getImageData(0, 0, 1, 1).data;
  return `rgb(${r}, ${g}, ${b})`;
}

/** The channels of an `rgb(r, g, b)` or `#rrggbb` string, or null. */
export function rgbChannels(color: string): [number, number, number] | null {
  const hex = /^#([\da-f]{2})([\da-f]{2})([\da-f]{2})$/i.exec(color);
  if (hex) return [parseInt(hex[1]!, 16), parseInt(hex[2]!, 16), parseInt(hex[3]!, 16)];
  const m = /rgba?\(\s*(\d+)[,\s]+(\d+)[,\s]+(\d+)/i.exec(color);
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : null;
}

/** Relative luminance (0..1), or null. */
function luminance(rgb: string): number | null {
  const c = rgbChannels(rgb);
  return c && (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]) / 255;
}

export interface CanvasColors<K extends string> {
  /** The CSS variable of each colour. */
  vars: Record<K, string>;
  /** What a colour is when it cannot be resolved. */
  light: Record<K, string>;
  dark: Record<K, string>;
  /** The variable of the opaque surface under the canvas; default a plain light or dark base. */
  baseVar?: string;
}

/** The theme's variables, resolved on `el` to concrete opaque colours. A light `--text-primary`
 *  means a dark theme, which picks the base and the fallbacks. */
export function readCanvasColors<K extends string>(
  el: HTMLElement,
  { vars, light, dark, baseVar }: CanvasColors<K>,
): Record<K, string> {
  const probe = document.createElement("span");
  probe.style.display = "none";
  el.appendChild(probe);
  try {
    const computed = (name: string) => {
      probe.style.color = `var(${name})`;
      return getComputedStyle(probe).color;
    };
    const text = computed("--text-primary");
    const isDark = (luminance(opaque(text, LIGHT_BASE) ?? text) ?? 0) > 0.5;
    const plain = isDark ? DARK_BASE : LIGHT_BASE;
    const base = (baseVar && opaque(computed(baseVar), plain)) || plain;
    const out = { ...(isDark ? dark : light) };
    for (const key of Object.keys(vars) as K[]) {
      // an undefined variable would read as the inherited text colour
      if (!getComputedStyle(probe).getPropertyValue(vars[key]).trim()) continue;
      const raw = computed(vars[key]);
      const color = opaque(raw, base) ?? (/^(rgb|#)/i.test(raw) ? raw : null);
      if (color) out[key] = color;
    }
    return out;
  } finally {
    probe.remove();
  }
}

/** Runs `apply` when the theme changes: the light/dark attribute, or an accent, contrast or colour
 *  setting (`lib/theme.ts` writes those inline on the root). Returns the stop function. */
export function onThemeChange(apply: () => void): () => void {
  const observer = new MutationObserver(apply);
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["class", "data-theme", "style"],
  });
  return () => observer.disconnect();
}
