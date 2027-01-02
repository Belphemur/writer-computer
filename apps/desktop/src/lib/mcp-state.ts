/** What a person reads for each state of an MCP server: the one table of the agent pane, which has the
 *  states an agent program says (Rust `McpState`), and of a server's setup, which adds the two a Writer
 *  server knows by itself (`McpServerState`: `off` and `unavailable`). On the wire a state is any text, as
 *  the other side can be newer. */
export const MCP_STATE_WORDS: ReadonlyMap<string, string> = new Map([
  ["connected", "connected"],
  ["pending", "pending"],
  ["failed", "failed"],
  ["needs-auth", "needs sign-in"],
  ["disconnected", "disconnected"],
  ["disabled", "off"],
  ["off", "off"],
  ["unavailable", "not available"],
  ["unknown", "unknown"],
]);

/** One this side does not know is unknown, as in Rust. */
export const mcpStateWord = (state: string): string => MCP_STATE_WORDS.get(state) ?? "unknown";
