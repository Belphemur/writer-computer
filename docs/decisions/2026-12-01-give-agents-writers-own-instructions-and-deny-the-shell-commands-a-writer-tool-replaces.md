---
status: accepted
date: 2026-12-01
decision-makers: Writer maintainers, the user
---

# Give agents Writer's own instructions and deny the shell commands a Writer tool replaces

## Context and Problem Statement

The maintainer (2026-12-01), about the Python sandbox ([ADR 2026-11-30](2026-11-30-run-agent-python-in-a-sandbox-through-writers-mcp-server.md)): "is there a way we can tell the agent clearly to use our run_python instead of shell? Did we set the system prompt properly to clearly say to use it? Claude might not use the MCP."

The tool's own summary and the managed skill `writer-python` say "prefer it to shell commands", but nothing in the system block (`agent/writer_prompt.rs`) or in the MCP `initialize` answer names it, and Claude Code may defer an MCP tool's schema, so a model reaches for `python3` in the shell first. The shell path is the unsandboxed one the tool exists to replace. How do we make every backend prefer the Writer tool, once, without the agent core knowing the Python feature?

## Decision Drivers

- One source for the text and one for the command list; written once for Claude, OpenCode and later backends.
- Shared agent code names no feature and no backend tool ([boundary tests](../../SPECs/native-agent-spec.md)); features reach it through a declared contribution, never a branch.
- A promise Writer cannot keep is worse than none: no instruction and no deny unless the tool can really run.
- Care for the user's work ([soul](../soul.md)): the person who wants shell Python (a code project) can have it.

## Considered Options

Where the instruction lives:

- I1. Only the tool summary and the skill (today). Rejected: the model may never read them.
- I2. A line hand-written in `writer_prompt.rs`. Rejected: it would name the Python feature in shared code, and the next tool would edit the same file.
- I3. A contribution of the feature (`Feature::agent_guidance`), joined once and delivered with the Writer system block, which every backend already receives, and in the MCP `initialize` `instructions` for any other client (chosen).

How it is enforced:

- E1. Only tell. Rejected by the maintainer: a model that ignores a sentence still runs `python3`.
- E2. Deny the commands in each backend's permission rules, pointing the instruction at the tool (chosen, "Tell + enforce"). It steers a model that would otherwise ask the user to approve an unsandboxed run; it is not a sandbox (a wrapper such as `env python` or `bash -c` is not matched).
- E3. Remove the shell tool. Rejected: far too wide.

Command list: per backend, or one neutral list each backend wraps in its own rule syntax (chosen).

## Decision Outcome

1. **A feature contributes guidance.** The `Feature` trait gains `agent_guidance(data_dir) -> Option<Guidance>`: a short instruction and the shell commands its tool replaces. `features::agent_guidance` joins the contributions of the features that are on (the one gate the MCP server uses, `cli_enabled`), in feature order. The python feature answers only while `run_python` can run (a sandbox and a runtime found); its text and its command list are written once, in `features/python/rust/`.
2. **Three deliveries, one text.** The agent core asks a port (`GuidancePort`, implemented by the agent feature over `features::agent_guidance`) and never names who answers: the text becomes one line of the Writer system block, which Claude receives as `--append-system-prompt` and OpenCode as the session's instructions; the same text is the `instructions` of the MCP `initialize` result.
3. **The deny.** The commands are neutral prefixes (`python`, `pip`, `uvx`, ...). The deny applies to every agent whose list allows or asks for the shell action (not only the primary agent), so a future role cannot get around it. Each backend wraps them in its own rule format where it already owns that format: Claude `--disallowedTools` entries `Bash(python)` and `Bash(python *)`; OpenCode permission rules `{action: "shell", resource: "python *", effect: "deny"}` after the allows in the `writer` agent's list (the last match wins). Which tool is the shell comes from each backend's tool table.
4. **The setting.** `agent.python.shell`, "Shell Python": `blocked` (default) or `allowed`. Allowed drops the deny and keeps the instruction. Read when a chat's session starts. Scope per backend: Claude, per chat (an open chat keeps the rules it started with); OpenCode, per vault server, the latest chat start wins.
5. **Online.** `curl` and `wget` are denied, and named in the instruction, only while `run_python_online` is served (setting on, not Linux).

## Consequences

- A new Writer tool that replaces a shell command adds a contribution in its own feature and touches no shared file.
- A user who wants `python` in the shell in a code project turns on one setting; the instruction still points the agent at the sandbox first.
- The deny is best effort: a model can still run Python through a wrapper. The sandbox is the guarantee for what runs through `run_python`, not a promise about the shell.
- The text reaches Claude twice (the system block and Claude Code's own display of MCP instructions): a few lines, accepted for one rule for every client.
- A change of the setting, the feature switch or the toolchain applies to chats started after it. For Claude the deny is per chat (its argv). For OpenCode it is per vault server: the permission rules live in the one config file of the window's vault server, which every chat start rewrites and reloads, so the latest chat start decides for the chats of that vault (the instruction line stays per chat). Per-chat OpenCode agents were not added.
- Version suffixes (`python3.12`) and absolute paths (`/usr/bin/python3`) are not matched.

Spec: [native-agent-spec](../../SPECs/native-agent-spec.md) "Agent guidance", [agent-python-sandbox-spec](../../SPECs/agent-python-sandbox-spec.md), [opencode-backend-spec](../../SPECs/opencode-backend-spec.md).
