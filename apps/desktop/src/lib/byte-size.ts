const KB = 1024;
const MB = 1024 * KB;

/** A file size as the UI shows it: bytes under 1 KB, KB with one decimal under 1 MB, else MB with
 *  one decimal under 10 MB and none above. The one formatter for a size shown next to a name (the
 *  agent's memory files, a skill run's data files, a spelling dictionary). */
export function formatBytes(bytes: number): string {
  if (bytes < KB) return `${bytes} B`;
  // what would round up to "1024.0 KB" is "1.0 MB"
  if (Math.round((bytes / KB) * 10) < 10 * 1024) return `${(bytes / KB).toFixed(1)} KB`;
  return `${(bytes / MB).toFixed(bytes < 10 * MB ? 1 : 0)} MB`;
}
