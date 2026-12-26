---
status: accepted
date: 2026-12-25
decision-makers: Writer maintainers
---

# Let a project name its default agent in `project.md`, model config staying in settings

> **Status: accepted — as built (phase 9, 2026-12-27).** `writer-project-agent` is parsed, validated and written in `agent/project.rs`; the desktop project detail has the Default agent dropdown and resolves new chats through `resolveNewChatBackend`; the gateway `/new` resolves explicit argument → project key → `gateway.default-agent` → Claude and names the resolved agent. The model configuration stays in the settings. Earlier notes called this phase 4; the spec and campaign now number it phase 9.

Specs: [`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md) ("Projects"), [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §6.5, §9.2 (phase 9). Related ADRs: [projects are vault folders with project.md and AGENTS.md](2026-11-17-projects-are-vault-folders-with-project-md-and-agents-md-compatible-with-copilots-format.md), [run Writer headless as a self-hosted server with a Matrix gateway and a desktop control channel](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md).

## Context and Problem Statement

Today the agent backend default is one global setting (`agent.default-backend`); the model is configured in the settings (`agent.model`, plus `agent.effort`, `agent.claude.*`), and on the host the gateway has its own `gateway.default-agent`, `gateway.default-model` and `gateway.default-model-backend` (the G15 rule: a model is stored with its backend and applies only when the chat's backend matches). A project is a vault folder with `project.md` frontmatter (Copilot's `copilot-project-*` keys plus Writer-only keys `writer-agent-mode`, `writer-project-icon`, `writer-project-color`) — it already carries per-project instructions, context sources and a permission mode, but **nothing about which agent its chats should start on**.

That gap shows up in both surfaces the maintainer named (owner request 2026-12-25: "need to be able to select in settings of agent project the default agent to use and model, this is for the UI of desktop and the ux of gateway … properly binded by project"), narrowed by the owner's follow-up in the same session: **"Actually let's keep it as just default agent the rest of the model config stay the one set in the settings"**:

- **Desktop:** a new chat started from a project (project welcome page / project view) starts on the global default backend; the user re-picks it in the composer every time although the project's work always wants the same one.
- **Gateway:** `/new [project] [agent]` resolves the agent as: argument → `gateway.default-agent` (only when live) → core default → Claude. With several projects on one host (a code repo wanting one backend, a writing vault another), a single host-wide default cannot express that; the user must type the agent on every `/new`.

How should a project declare the agent its chats start on, so the desktop and the gateway resolve it from one source of truth, without forking the model configuration?

## Decision Drivers

- One source of truth per piece of knowledge (`.agents/skills/engineering-philosophy/SKILL.md`, DRY > SOLID > KISS; `docs/consolidation.md`): the declaration lives in the project's own file (`project.md`), beside `writer-agent-mode`; no new registry, no hidden app-data, no second gateway-only setting.
- **Scope discipline:** the model configuration is already one global settings block (`agent.model`, `agent.effort`, `agent.claude.*`); duplicating it per project would fork the settings UI and the G15 bound model/backend pair across three places. The project picks **which agent** runs; the **model** stays the one set in the settings (per-chat overrides already exist in the composer and `/model`).
- Plain files only: the project note is discoverable, synced by Git and editable by hand, and travels to the host with the vault.
- The same rule everywhere: the desktop pane and the gateway resolve project → global default → core default through one precedence; a stale or unknown backend id must not stop a chat from starting — it is ignored and reported (project warnings on desktop, one reply line on the gateway).
- Gateway autonomy unchanged (spec §1): this is setup/config, not a new approval.
- Clean-room: a Writer-only key, Copilot ignores unknown frontmatter.

## Considered Options

1. **One Writer-only `project.md` key, `writer-project-agent`, resolved by the desktop and the gateway (chosen).** Model config untouched.
2. Two keys (`writer-project-agent` + `writer-project-model`), a per-project model bound to the backend — rejected by the owner: the model config stays in settings.
3. New gateway settings per project (`gateway.projects.<folder>.agent`) in host config.
4. A new project settings store in hidden app data.

## Decision Outcome

Chosen option 1: the project note names its default agent; everything about the model stays the settings.

- **Key** in `project.md` frontmatter, Writer-only (Copilot ignores it), written through the existing `ProjectUpdate` / `index::patch` byte-minimal patcher and read into `ProjectDetail` beside `agent_mode`:
  - `writer-project-agent`: a registered backend id (`claude`, `opencode`, …). Unknown or stale ids are ignored (and surface in the project's existing malformed-value `warnings`), never a hard failure.
  - An empty value (`""`) removes the key, exactly like `writer-agent-mode`.
- **Precedence, one rule for both surfaces:** explicit chat argument or composer pick → the project's `writer-project-agent` when the backend is registered and live → the global default (`agent.default-backend`; on the host `gateway.default-agent`) → the core default (Claude). A project key never overrides a composer or `/agent` choice.
- **Model:** no change. The chat's model resolves exactly as today: the composer pick / `/model` per chat, else `agent.model` (desktop) or the gateway's bound default model (`gateway.default-model` + `gateway.default-model-backend`, G15). A project key never touches the model.
- **Desktop UI:** the project's settings section (where `writer-agent-mode`, icon and color are edited) gains one select — agent backend, listing the usable backends with a "Default" blank option — saved with the project's existing partial update. Starting a chat from the project pre-fills the composer's backend from the project's key; the chat note records the backend like any other composer pick.
- **Gateway UX:** `/new [project]` (or `/new` using the configured default project) resolves the project's `writer-project-agent` before `gateway.default-agent`; the explicit `/new ... [agent]` argument still wins. `/agent` works in the control room only: it lists backends or sets `gateway.default-agent` for `/new`, never rewrites `project.md`, and there is no per-chat `/agent` command. The gateway reads the key from the same `project.md` parse (no new host setting); `/project <name>` in `/new` and the host's default project keep their meaning.
- **Non-goals:** per-project model, effort, thinking level or disabled-model lists; per-project permission mode (already `writer-agent-mode`); host-side project settings; any change to the handoff/ownership flow.

### Consequences

- Good, because one declaration serves the desktop pane, the gateway and any later surface; no new setting, file or registry.
- Good, because the declaration lives in the vault: it syncs with Git to the host and is visible in the note's frontmatter.
- Good, because the model configuration stays in one place and the bound model/backend rule (G15) is unchanged.
- Bad, because `project.md` frontmatter grows a fourth Writer-only key that Copilot's schema does not know (unknown keys are preserved).
- Bad, because a project's agent default can be silently overridden by a chat argument or a stale key; the resolved agent must be visible where the user looks (composer pre-fill, `/new` reply).
- Neutral, because the gateway keeps its host-wide defaults for rooms with no project.

## Implementation Plan

- **Affected paths**:
  - `apps/desktop/src-tauri/src/agent/project.rs` — `KEY_PROJECT_AGENT`, `ProjectDetail` + `ProjectUpdate` field (destructured in `is_bookkeeping`), validation of the backend id shape, a warning for an unknown id, tests with a synthetic `project.md` round-trip.
  - `apps/desktop/src-tauri/src/commands/agent.rs` (or the project command module) + `src/lib/agent/project-*.ts` bindings — pass the field through the existing update/read commands.
  - `apps/desktop/features/agent/web/` — the project settings select (usable backends, "Default" blank) and the new-chat-from-project pre-fill using `resolveDefaultBackend`-style resolution.
  - `apps/desktop/features/gateway/rust/core/engine.rs` — `/new` and the room-binding project lookup resolve project → `gateway.default-agent` → core default; reuse `default_backend()`; tests for each precedence step and for an unknown backend.
  - `SPECs/native-agent-spec.md` (§4 project.md key table + project settings), `SPECs/server-mode-spec.md` §6.5 `/new` wording and §9.2 phase 9 bullet, `CHANGELOG.md` one line.
- **Patterns to follow**: `writer-agent-mode`'s key handling and `ProjectUpdate` patcher; the gateway's `default_backend()` match-and-fallback; `resolveDefaultBackend` on the web side.
- **Patterns to avoid**: a project model key; a second settings store for projects; a gateway-only per-project config; writing project keys from the gateway.

### Verification

- [x] A `project.md` with `writer-project-agent: opencode` round-trips through read/update byte-identically elsewhere (unknown keys kept); an unknown id is ignored with a warning; removing the key falls back to the global default. (`agent/project.rs` tests: `project_agent_round_trips_keeps_unknown_keys_and_removes_on_empty`, `an_unknown_project_agent_is_ignored_with_a_warning`.)
- [x] Desktop: a new chat started from such a project is created on that backend and the model set in settings; changing the global default backend does not change it; an unknown backend falls back to the global default. (`features/agent/tests/project-default-agent.test.tsx`; the model config is never read or written by the project key.)
- [x] Gateway: `/new <project>` (and `/new` with that project configured as the default project) uses the project's agent; with no project it still uses `gateway.default-agent`; `/agent` in the control room sets `gateway.default-agent` for `/new` without touching `project.md` (no per-chat `/agent` command); the explicit `/new ... <agent>` argument still wins. (`features/gateway/rust/core/tests.rs`: `new_uses_the_projects_default_agent_and_names_it`, `explicit_agent_argument_overrides_the_project_key`, `new_uses_the_default_projects_agent_and_gateway_default_agent_without_a_project`, `an_unknown_project_agent_falls_back_to_the_default_agent_with_a_reply_note`, `agent_command_changes_the_default_without_writing_project_md`.)
- [x] `node scripts/check-adr.cjs --dir docs/decisions` passes.

## Pros and Cons of the Options

### One key `writer-project-agent` (chosen)

- Good: one source of truth in the project's own file, syncs with Git, no new store or setting; the desktop and the gateway share the resolution rule; the model config stays one settings block.
- Bad: one more non-Copilot key in the frontmatter; the precedence must be implemented on two sides with shared tests.

### Agent + model keys per project

- Good: a project's whole agent+model pair travels with it.
- Bad: forks the model configuration (global setting vs per project vs gateway bound pair), doubles the settings UI and the bound-backend rule; owner rejected it — the model stays in settings.

### Gateway settings per project

- Good: no change to `project.md`.
- Bad: a second source of truth that duplicates the project and does not reach the desktop; host config grows per project; breaks "everything is a file".

### Hidden app-data project settings

- Good: does not touch user files.
- Bad: invisible to Git/sync, lost on another device and absent on the host; contradicts the projects-as-folders ADR.

## More Information

- Owner request 2026-12-25, narrowed by the owner the same day ("let's keep it as just default agent the rest of the model config stay the one set in the settings"). Campaign ledger row 12 (`wc-server-mode-p9`).
- The project.md key table lives in `SPECs/native-agent-spec.md` §4; the gateway command table in `SPECs/server-mode-spec.md` §6.5.
