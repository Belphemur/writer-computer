// A `writer <command> key=value` call in the agent's shell is the call of a Writer tool by the
// fallback route (ADR 2026-12-02 "Deliver Writer's tools as each backend's own plugin"), taken when
// Writer's MCP server is not connected. Rust reads the command text, once, with the shell scanner
// and the CLI's own grammar (`agent/shell_writer.rs`) and says so on the tool event
// (`writerCommand`); this file only renders it: the row says "Writer (via shell)" with the command
// and its short arguments, and the cards the command opens sit under it as under the tool's own row.

import type { WriterShellCall } from "./events";

/** The row's label: the command and the short arguments (`name=JIRA_TOKEN`), never a script or a
 *  long value. */
export function viaShellLabel(call: WriterShellCall, running: boolean): string {
  const shown = Object.entries(call.input)
    .filter(([k, v]) => !call.streamed.includes(k) && v.length <= 40 && !v.includes("\n"))
    .slice(0, 3)
    .map(([k, v]) => (v === "true" ? k : `${k}=${v}`));
  return `Writer (via shell): ${[call.command, ...shown].join(" ")}${running ? "…" : ""}`;
}
