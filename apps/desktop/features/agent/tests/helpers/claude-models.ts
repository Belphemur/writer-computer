// Claude's own model list as the CLI's `initialize` answer gave it (claude 2.1.353; the same six
// rows as `src-tauri/src/agent/fixtures/claude-initialize-models.json`, as the command returns
// them), served through the mocked `invoke` so the neutral loader runs for real.
import { vi } from "vite-plus/test";
import { invoke } from "@tauri-apps/api/core";
import { resetBackendModelsForTests } from "@/lib/features/agent-backends";
import type { AgentModel } from "@features/agent/web/lib/events";

const LEVELS = ["low", "medium", "high", "xhigh"];

export const CLAUDE_ROWS: AgentModel[] = [
  {
    id: "default",
    resolvesTo: "claude-fable-5-2",
    label: "Default (recommended)",
    description: "Fable 5.2 \u00b7 Org default",
    supportsEffort: true,
    effortLevels: LEVELS,
  },
  {
    id: "opus",
    resolvesTo: "claude-opus-5-5",
    label: "Opus 5.5",
    description: "For complex work and everyday tasks",
    supportsEffort: true,
    effortLevels: LEVELS,
  },
  {
    id: "sonnet",
    resolvesTo: "claude-sonnet-5-5",
    label: "Sonnet 5.5",
    description: "Most efficient for simpler tasks",
    supportsEffort: true,
    effortLevels: LEVELS,
  },
  {
    id: "fable",
    resolvesTo: "claude-fable-5-2",
    label: "Fable 5.2",
    description: "For your toughest challenges \u00b7 Org default",
    supportsEffort: true,
    effortLevels: LEVELS,
  },
  {
    id: "haiku",
    resolvesTo: "claude-haiku-5-5",
    label: "Haiku 5.5",
    description: "Fastest for quick answers",
    supportsEffort: true,
    effortLevels: LEVELS,
  },
  {
    // no `supportsEffort` in the answer: no effort
    id: "claude-haiku-4-5-20251001",
    resolvesTo: "claude-haiku-4-5-20251001",
    label: "Haiku 4.5",
    description: "Fastest for quick answers",
    supportsEffort: false,
    effortLevels: [],
  },
];

export const LIST_MODELS = "plugin:agent|agent_list_models";

/** Answers the list command (with `rows`, or a rejection when `rows` is an Error), and everything
 *  else as the test's own `invoke` did. Starts from an empty cache. Returns the calls to it. */
export function serveClaudeModels(rows: AgentModel[] | Error = CLAUDE_ROWS) {
  resetBackendModelsForTests();
  const mocked = vi.mocked(invoke);
  const previous = mocked.getMockImplementation();
  const asked = vi.fn();
  mocked.mockImplementation(async (cmd, args, opts) => {
    if (cmd !== LIST_MODELS) return previous?.(cmd, args, opts);
    asked();
    if (rows instanceof Error) throw rows;
    return rows;
  });
  return asked;
}
