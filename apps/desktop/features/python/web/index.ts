// The Python sandbox feature (ADR 2026-11-30, spec `SPECs/agent-python-sandbox-spec.md`): the
// `run_python` tool is Rust only (the `writer run_python` command served by `writer mcp` to every
// agent backend, with the managed skill). This half draws one page: the settings of its fragment
// and the list of "Always allow" approvals of online runs, each revocable (ADR 2026-12-02). The tool's transcript row is read from the command registry's table (`shared/agent-tools/writer-commands.json`).
import { defineFeature } from "@/lib/features/registry";
import manifest from "../feature.json";

export default defineFeature({
  id: manifest.id,
  contributes: {
    settingsSection: {
      id: "python",
      label: "Python sandbox",
      order: 41,
      load: () => import("./python-section"),
    },
  },
});
