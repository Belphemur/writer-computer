import { mcpStateWord } from "@/lib/mcp-state";
import type { McpState } from "@features/agent/web/ipc";

/** An MCP server's state as a word: the one wording of the Skills chip and the MCP servers menu. */
export const mcpStatusLabel = (status: McpState): string => mcpStateWord(status);

/** Whether a server is worth a warning mark: anything but connected, or switched off on purpose
 *  (`disabled`). Rust twin: `config_sync::is_settled`; both read `settled` of
 *  `shared/agent-mcp/vectors.json`. */
export const mcpNeedsAttention = (status: McpState): boolean =>
  status !== "connected" && status !== "disabled";
