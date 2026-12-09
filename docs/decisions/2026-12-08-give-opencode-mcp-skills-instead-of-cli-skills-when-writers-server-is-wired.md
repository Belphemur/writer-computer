---
status: accepted
date: 2026-12-08
decision-makers: Writer maintainers
---

# Give OpenCode MCP skills, not CLI skills, while Writer's MCP server is wired

This ADR supersedes in part [Give Writer's skills to every agent session through its backend adapter…](2026-12-01-give-writers-skills-to-every-agent-session-through-its-backend-adapter-and-migrate-the-vault-copies-out.md): the rule that every backend is handed the same full bundle. It also narrows, for OpenCode only, point 2 of [Deliver Writer's tools as each backend's own plugin, with MCP as one route](2026-12-02-deliver-writers-tools-as-each-backends-own-plugin-with-mcp-as-one-route.md): the bundled skills no longer carry both forms for a connected OpenCode chat, because it has no shell route for Writer's tools. Specs: [`SPECs/managed-vault-skills-spec.md`](../../SPECs/managed-vault-skills-spec.md) "The session bundle", [`SPECs/opencode-backend-spec.md`](../../SPECs/opencode-backend-spec.md).

## Context and Problem Statement

The maintainer: "for opencode if we are able to register our mcp, we don't need to have opencode call our CLI so it shouldn't get injected the skills about our CLI and use the MCP directly like we do for claude code". In a real OpenCode chat Writer's `writer` MCP server was connected, but the session still received `writer-cli` and `writer-search`, which teach `writer …` shell commands. That is the fallback route, used only when MCP is unavailable. A second issue surfaced while implementing: omitting a bundled skill by name does not hide a vault copy of the same skill, and retained feature skills referred to `writer-cli` for grammar.

## Decision Drivers

- One bundle on disk, one source of truth for skill text and versions (ADR 2026-12-01).
- The connected route uses MCP tools directly; the CLI is a fallback, not a second standing instruction.
- A filtered delivery must not be undone by the vault install or by dangling references in retained skills.
- Claude keeps both forms: its shell fallback needs them when an organization blocks MCP.

## Decision

1. Each `BundledSkill`'s owner declares `cli_route: bool`, true only for the two core skills `writer-cli` and `writer-search`. No skill text is duplicated to name the route; no bundle version changes for the bit itself.
2. When Writer's MCP server is wired for a chat whose backend has its own tool route (`SkillsAdapter::leaves_out_cli_skills_with_mcp`, OpenCode), the chat is handed `managed_skills::mcp_skills_view`: one immutable folder of links to the one bundle's skill folders, without the `cli_route` skills. An empty filtered selection is a successful empty view, not a reason to hand over the full bundle. The folder is written under the app data with the same writer as the chat's user skills and stays last in OpenCode's `skills` paths. Without the wiring, the full bundle is handed over and the CLI skills remain the fallback.
3. The omitted names are also added to the backend's skill refusals for that chat, so a managed `.claude/skills` copy cannot reintroduce them. Other native skills stay as they are; without MCP the full-bundle route is unchanged.
4. Retained skills no longer point at the omitted `writer-cli` for grammar: they name Writer's tools and their arguments, with the shell command as the fallback form only.
5. The project block's query-skill sentence follows the skills actually handed over; the route-driven CLI lines of the prompt and the roles do not change. Chat-bound plugin tools (secrets, skills, `run_python`) stay as ADR 2026-12-02 decides.

## Considered Options

- A second bundle folder without the CLI skills: rejected — it duplicates versioning and content-addressed folders, and two folders can drift.
- A name deny alone: rejected — it suppresses through a permission rule rather than not handing the skills over, and cannot be scoped to a backend without touching other chats.
- Keep the skills with "MCP first" wording: rejected — it still injects the CLI route the maintainer asked to remove.

## Non-goals

No new dependency; no change to Claude's bundle, the plugin tools, the user/vault skills, or the feature skills' delivery; no MCP status polling after spawn (the wiring decision is made once, like the bundle).

## Implementation Plan

- **Affected paths:** `managed_skills/bundle.rs` (the `cli_route` field and its two owners), every `BundledSkill` literal, `managed_skills/mod.rs` (the view helper), `agent/session.rs` (choose the view after MCP wiring, extend refusals), `agent/skills_wiring.rs` and the two adapters (the neutral flag), the three retained skills that named `writer-cli` (plus `BUNDLE_VERSION`/fingerprint), config tests and goldens.
- **Pattern:** one declarative bit in the skill registry, one neutral link-folder helper, no per-backend text. Keep the view last in `config.rs`'s `skills` array and in `server.rs`'s override paths.
- **Avoid:** a second SKILL.md, a hand-written tool list, a name deny for a bundled skill on the full-bundle route, or moving the bundle write into the chat spawn.

## Verification

- [ ] A config built for a wired OpenCode chat lists the view and not the full bundle; without wiring it lists the full bundle.
- [ ] The view holds every bundled skill except the two `cli_route` ones, links to the one bundle, and an empty selection gets an empty folder.
- [ ] The omitted names are refused even when the managed vault install provides copies; other native skills and the no-MCP route are unchanged.
- [ ] Retained skills no longer reference `writer-cli`; `BUNDLE_VERSION` and the fingerprint are bumped.
- [ ] `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check`, `vp check`, `vp test run`, `node scripts/check-adr.cjs --dir docs/decisions` pass.
- [ ] Real chat: wired OpenCode answers vault queries through Writer's tools with no CLI skills present; a chat without the launcher keeps them.
