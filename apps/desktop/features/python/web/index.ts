// The Python sandbox feature (ADR 2026-11-30, spec `SPECs/agent-python-sandbox-spec.md`): the
// `run_python` tool is Rust only (the `writer run_python` command served by `writer mcp` to every
// agent backend, with the managed skill). This half has nothing to draw: Settings > Agent lists
// its two settings from the fragment, and the tool's transcript label is the shared class
// `shared/agent-tools/writer-mcp.json`. It exists so the feature has a web activation (the kill
// switch, the loader) like every other feature.
import { defineFeature } from "@/lib/features/registry";
import manifest from "../feature.json";

export default defineFeature({ id: manifest.id });
