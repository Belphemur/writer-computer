---
status: accepted
date: 2026-12-02
decision-makers: Writer maintainers
---

# Nest a feature under its parent feature with a `parent` field in its manifest

Refines [Build first-party features as built-in plugins](2026-11-17-build-first-party-features-as-built-in-plugins-with-one-manifest-one-rust-trait-and-one-registry-line.md) (the manifest and the Settings list only). Spec: [`SPECs/builtin-plugins-spec.md`](../../SPECs/builtin-plugins-spec.md); first user: [`SPECs/agent-python-sandbox-spec.md`](../../SPECs/agent-python-sandbox-spec.md).

## Context and Problem Statement

Settings lists every built-in feature at the top level under FEATURES. The Python sandbox (`features/python`, "Python sandbox") sits there between Graph and Tasks, as if it were a feature of its own. It only exists for agents: it serves `run_python` and `run_python_online` to Claude and OpenCode, and it has no use without the agent.

The maintainer, 2026-12-02, with a screenshot of the list:

> "We need to find a way that the python sandbox is clearly part of agent feature set not it's own feature for UX perspective, like a sub feature."

The agent will gain more add-ons like this (other backends, tools), and each one would otherwise add a top-level row.

## Decision Drivers

- DRY > SOLID > KISS (`.agents/skills/engineering-philosophy/SKILL.md`). The relationship is declared once, in the manifest. It is not a per-feature branch in the Settings code.
- A child must not run while its parent is off. Today the Python tools would still be served with the agent switched off.
- A child keeps its own switch, settings fragment, kill switch and failure containment.
- Terse settings (`docs/design.md`).

## Considered Options

- **A (chosen):** a manifest field `"parent": "<feature id>"`. Settings shows the child as a sub-page under its parent, and the child counts as live only while its parent is live.
- **B:** merge Python into the agent feature. Rejected: it loses Python's own switch, failure containment and kill switch, and turns the agent feature into a grab bag.
- **C:** a Settings-only grouping table. Rejected: a second source for the same relationship, and it does not gate the child when the parent is off.

## Decision Outcome

Chosen: **A**.

1. **The manifest.** `feature.json` gains an optional `"parent": "<id>"`.
   - The parent must exist.
   - The depth is one: a parent has no parent.
   - There are no cycles.
   - `features/python/feature.json` gets `"parent": "agent"`.
2. **Liveness.** A child is live only when its own switch is on, its parent is live, and neither has failed. This is the one rule in `features::is_live` (and `held_skills_live`, the bundle, the MCP tool list). It is not checked per call site. Turning the parent off stops the child the same way a child's own switch does. Turning the parent back on starts a child whose own switch is on.
3. **Settings.**
   - The child leaves the top-level FEATURES list.
   - It appears as a sub-page under its parent: Agent ▸ Python sandbox, indented, with its own switch row.
   - While the parent is off, its children are hidden.
   - The child keeps its `settingsNamespace` (`agent.python.*`), so no setting key moves.
4. **The CLI and the kill switches.** `features.python.enabled` keeps its meaning. A child whose parent is off reports "turned off with Agent" where a feature that is off reports itself.

### Consequences

- Good: Python reads as part of the agent, and the next agent add-on nests the same way by adding one line.
- Good: an agent switched off no longer leaves the Python tools served.
- Neutral: no setting key or file moves, so nothing needs migrating.
- Bad: one more manifest rule to check. The contract test checks it.

## Implementation Plan

- **Affected paths:**
  - `apps/desktop/features/python/feature.json` (`"parent": "agent"`);
  - the manifest schema and `build.rs` validation;
  - `src-tauri/src/features/mod.rs` (`is_live`, start and stop on a parent switch, `held_skills_live`);
  - `src-tauri/src/features/contract_tests.rs` (parent exists, depth one, no cycle);
  - the web feature registry in `src/lib/features/` and the Settings sidebar in `src/components/settings-panel/settings-sections.ts` (nesting, hiding under an off parent);
  - `SPECs/builtin-plugins-spec.md`;
  - the AGENTS.md `features/` line.
- **Patterns to follow:**
  - the existing `features.<id>.enabled` switches and `reconcile`;
  - the lifecycle lock for start and stop;
  - one liveness rule read everywhere.
- **Patterns to avoid:**
  - `if id == "python"` anywhere;
  - a second grouping table;
  - moving setting keys.

## Verification

- [ ] A manifest with an unknown parent, a two-level chain or a cycle fails the contract test.
- [ ] With Agent off, Python is not live: no `run_python` tools are served, no `writer-python` skill is in the bundle, and the CLI says "turned off with Agent".
- [ ] Turning Agent on again starts Python when its own switch is on.
- [ ] Settings shows Python sandbox only under Agent, with its own switch, and hides it while Agent is off.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check` and `node scripts/check-adr.cjs --dir docs/decisions` pass.
