// Claude's own model list as the CLI's `initialize` answer gave it (claude 2.1.353), as the command
// returns it: read from the golden the Rust parser writes (`shared/agent-golden/claude-models.json`,
// `WRITER_UPDATE_GOLDEN=1 cargo test golden`), never a second copy of the rows. Served through the
// mocked `invoke` so the neutral loader runs for real.
import { vi } from "vite-plus/test";
import { invoke } from "@tauri-apps/api/core";
import { resetBackendModelsForTests } from "@/lib/features/agent-backends";
import type { AgentModel } from "@features/agent/web/lib/events";
import golden from "@shared/agent-golden/claude-models.json";

export const CLAUDE_ROWS = golden as AgentModel[];

export const LIST_MODELS = "plugin:agent|agent_list_models";
export const KNOWN_MODELS = "plugin:agent|agent_known_models";

/** Serves the two list commands as Rust does, and everything else as the test's own `invoke` did.
 *  `kept`: the list Writer has on disk (`agent_known_models`; null: it never had one);
 *  `listed`: what asking the CLI (`agent_list_models`) answers, or a rejection. A successful ask
 *  is kept, as Rust keeps it. Starts from an empty web cache. Returns the calls to each. */
export function serveClaudeModels({
  kept = CLAUDE_ROWS,
  listed = CLAUDE_ROWS,
}: { kept?: AgentModel[] | null; listed?: AgentModel[] | Error } = {}) {
  resetBackendModelsForTests();
  const mocked = vi.mocked(invoke);
  const previous = mocked.getMockImplementation();
  const known = vi.fn();
  const asked = vi.fn();
  let onDisk = kept;
  mocked.mockImplementation(async (cmd, args, opts) => {
    if (cmd === KNOWN_MODELS) {
      known();
      return onDisk;
    }
    if (cmd === LIST_MODELS) {
      asked();
      if (listed instanceof Error) throw listed;
      onDisk = listed;
      return listed;
    }
    return previous?.(cmd, args, opts);
  });
  return { known, asked };
}
