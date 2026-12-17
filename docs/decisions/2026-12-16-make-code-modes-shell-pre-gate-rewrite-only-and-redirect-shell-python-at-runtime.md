---
status: accepted
date: 2026-12-16
decision-makers: Writer maintainers, the user
---

# Make Code Mode's shell pre-gate rewrite-only and redirect shell Python at runtime

## Context and Problem Statement

[ADR 2026-12-07](2026-12-07-let-auto-mode-approve-everything-but-real-risk-and-make-code-mode-a-proper-path.md) made Code Mode a proper OpenCode path again and added a whole-script shell gate in Writer's generated plugin: before an `execute` script runs, `execute.before` calls `writer codemode_gate`, which runs `ShellGate::codemode_decide` over the script's literal `tools.shell({command: "..."})` strings. It rewrote literal Python to `writer run_python`, refused the script when any literal command was denied (for example `pip install`), and refused the script when a dynamically built shell command was present and the script text named `curl` or (with Python guidance on) Python. Nested or overlapping edits were also refused as a whole script.

The whole-script refusal is a text heuristic over JavaScript source, not the command that will actually run. A reported call built a curl command with a template interpolation:

```js
await tools.shell({ command: `curl -s --resolve komga.dogehub.cloud:443:${ip} https://...` });
```

The scanner classified the site as dynamic, `names_curl(code)` matched the word `curl` in the script, and the gate refused the complete script before it ran. The same false positive hits any dynamically built Python command or any script that merely carries such a word, and it bypasses the real decision point: OpenCode fires `tool.execute.before` for every inner tool call of an `execute` script, with the inner tool name (`shell`), the input (`{command}`), and `codemode: true`; checked in OpenCode's source for 2.4.0 through 2.5.1 (`packages/core/src/tool.ts`, `packages/core/src/codemode/tool.ts`). The plugin already runs `writer shell_gate` for `shell` events and applies its rewrite or denial. The direct-shell order was probed with OpenCode 2.4.3 (`fixtures/plugin-shell-order-probe.json`): `execute.before` runs before the permission ask, which is about the rewritten command.

The user (2026-12-16) chose Option A: the whole-script pre-gate keeps only deterministic literal rewrites and never refuses the script; every shell call is judged at runtime. The user also required that every Python call, literal or dynamically built, is still redirected to the Python sandbox (`writer run_python`), never left for the shell to run raw Python.

## Decision

1. **`ShellGate::codemode_decide` is rewrite-only.**
   - It scans only literal `tools.shell({command: <string literal>})` sites.
   - For each literal site, if `ShellGate::decide` returns `Decision::Rewrite`, it substitutes the JSON-quoted rewritten command into the script. This keeps literal Python and skill-script rewrites before execution.
   - A literal decision of Allow, Ask or Deny is left untouched; the inner shell call reaches the runtime hook and permission flow, which judge it then.
   - A dynamic command (variable, concatenation, template interpolation, malformed call) is left untouched and never causes a refusal.
   - Identical literal edits are deduplicated; partially overlapping edits are skipped instead of refusing the script, leaving the calls to the runtime gate.
   - `CodemodeDecision` has only `Allow` and `Rewrite`; `CodemodeDecision::Deny` and the JSON `deny` result from `writer codemode_gate` are removed.
2. **Remove the whole-script heuristics and refusals.** Delete `names_curl`, the dynamic Python `names_python(code)` branch (the `names_python` helper stays for unreadable shell lines), the literal whole-script deny branch, and the nested/overlapping deny. `ShellSite::Dynamic` is no longer needed; the scanner returns literal sites only. The plugin's `execute.before` branch for `execute` still calls `writer codemode_gate` and applies a rewrite; it fails closed only on gate transport/parse errors (timeout, unknown kind), as before.
3. **Every shell call inside a script is judged at runtime by the one Rust decision.** OpenCode invokes the plugin's `execute.before` for an inner `shell` call with `{tool: "shell", input: {command}, codemode: true}`; the plugin calls `writer shell_gate command=-` (`ShellGate::decide`) and applies a rewrite to `event.input.command`, prefixes the note on `execute.after`, and leaves Allow/Ask to the host flow; a Deny throws the reason. The permission ask follows about the command the plugin left, and Writer's transport answers it with `ShellGate::answer_ask` and the existing mode policy. The runtime shell policy is unchanged: Python rewrites to `writer run_python ...`, secrets/keychain tools are denied, `pip`/`uv run`/`uvx` refusals hold, `curl`/`wget` are denied while the Python feature's online guidance is active (`SHELL_ONLINE`), and `auto`/other mode answers are the existing ones.
4. **Python redirection guarantee.**
   - Literal Python in a script is rewritten by `codemode_gate` before the script runs (and the runtime hook would also rewrite it).
   - Dynamic Python in a script is rewritten by the runtime `execute.before` shell hook when the inner call happens: `ShellGate::decide` returns `writer run_python ...`, never a raw Python command.
   - The generated OpenCode config's `deny_shell` rules for `python`, `python3`, `pip`, `pip3`, `uv run`, `uvx` (from the Python feature's guidance) remain the fail-closed backstop when the plugin hook is not applied; a hook that times out, fails to answer, or returns an unknown kind rejects the call. Claude's `PreToolUse` hook and `--disallowedTools` backstop are unchanged.
5. **Not changed:** `writer codemode_gate` remains the plugin's whole-script CLI call (now only literal rewrites); `ShellGate::decide`, `ShellGate::answer_ask`, `shared/shell-gate-vectors.json`, config rules, modes and Claude behaviour stay as they are. No new dependency and no duplicate shell decision in JavaScript.

## Consequences

- Good: a dynamically built `tools.shell` command is no longer refused because its script text mentions `curl` or Python; it runs and is judged from the actual command by the runtime shell gate.
- Good: one decision point per actual shell call, `ShellGate::decide`; the whole-script gate has no judgment beyond deterministic literal rewrites, and `names_curl`/dynamic refusal code is removed.
- Good: Python guarantees remain: literal Python is rewritten before execution, dynamic Python is rewritten by the inner `execute.before` shell hook, and the config's Python deny rules still block raw Python if the hook is absent.
- Bad: a script containing a literal denied command (for example `pip install`) now starts and fails at that inner call instead of being refused before the script runs. Any earlier tool calls the script made have already run, as they already could before a later dynamic or denied call; the denied command itself never runs.
- Bad: a script containing a literal `curl` command is no longer refused whole-script; it runs and the runtime gate applies `SHELL_ONLINE` (when active), otherwise the normal permission flow decides. This matches a direct shell call.
- Neutral: overlapping literal edit spans in malformed nested script text are skipped and left to the runtime per-call gate rather than refusing the script.
- Neutral: the runtime inner-call hook wiring is source-confirmed in OpenCode 2.4.0–2.5.1; the direct-shell event shape/order is runtime-probed with 2.4.3. A real-window check of a dynamic Python and dynamic curl script remains on the verification list.

## Addendum (2026-12-16, same-day testing follow-up): a plain `find` in a skill folder

Testing the runtime gate on a Code Mode script found `find .agents/skills/<name> -maxdepth 2 -type f` refused with "Writer can't read this command line (a wrapper such as eval, xargs or sudo that starts another command)". `find` is on `OPAQUE_WRAPPERS` for `-exec` and the other running/writing predicates, but a plain listing is read-only. A `find` whose arguments pass the read-only list's `find` rule (`shell_readonly::args_allowed`, shared with `ShellGate` rather than repeated) is now a normal read-only command (allowed inside the vault, asked otherwise); a `find` with `-exec`, `-delete` or another running/writing predicate stays opaque and keeps the wrapper refusal when it names Python or a skill folder. The rule is recorded in [ADR 2026-12-02](2026-12-02-gate-every-agent-shell-call-through-one-writer-decision-before-it-runs.md) addendum 2026-12-16; cases are pinned in `shared/shell-gate-vectors.json`.

## Implementation Plan

- **Affected paths:**
  - `apps/desktop/src-tauri/src/agent/shell_gate.rs`: remove `CodemodeDecision::Deny`, `names_curl`, the dynamic/literal/nested whole-script refusals and `ShellSite::Dynamic`; make `codemode_decide` rewrite-only with duplicate/overlap skipping; update doc comments and the codemode tests (literal Python/skill rewrite; dynamic Python/curl, concatenation, denied literals return Allow with code unchanged; comments/continuations/nesting; Python routing off; runtime `decide` still rewrites Python).
  - `apps/desktop/src-tauri/src/cli/shell_gate.rs`: update the `writer codemode_gate` doc comment; add a CLI test for rewrite-only JSON (literal Python rewrite, dynamic/denied script returns `allow`).
  - `apps/desktop/features/opencode/rust/plugin_tools.rs` and `apps/desktop/features/opencode/goldens/plugin/server.js`: update the plugin comment for rewrite-only whole-script gate; extend the Node hook test to cover an `execute` event through `codemodeGate` and a runtime `shell` event rewriting Python, plus deny/unknown/timeout fail-closed paths; regenerate the golden.
  - `apps/desktop/src-tauri/src/agent/shell_readonly.rs` and `shell_gate.rs` plus `apps/desktop/shared/shell-gate-vectors.json`: safe `find` (arguments allowed by the read-only list) is not opaque and is judged read-only; `find -exec` stays refused as opaque and `find -delete` asks; add the `find` vector cases.
  - `SPECs/opencode-backend-spec.md` section 4.7, `SPECs/native-agent-spec.md` shell gate OpenCode paragraph, ADR [2026-12-07](2026-12-07-let-auto-mode-approve-everything-but-real-risk-and-make-code-mode-a-proper-path.md) and [2026-12-12](2026-12-12-answer-every-shell-command-in-auto-in-the-opencode-backend.md) addenda, `CHANGELOG.md`, `TODOS.md`.
- **Dependencies:** none.
- **Patterns to follow:** the one Rust decision `ShellGate::decide`; the plugin copies JSON; `answer_ask` resource verification; config `deny_shell` as the Python backstop; never log command text or paths.
- **Patterns to avoid:** adding a JavaScript-side shell classifier or Python rewrite; re-adding whole-script token heuristics; removing the runtime shell gate or config deny rules; writing a second rewrite implementation outside `ShellGate`.

### Verification

- [x] `cargo test` for `agent::shell_gate`, `cli::shell_gate` and the opencode plugin tool tests: literal Python/skill rewrite still happens; dynamic python/curl/concat and literal `pip` return `Allow` with unchanged code; no `codemode_decide` path returns a whole-script denial; runtime `decide` still rewrites Python and refuses denied commands; the plugin Node test applies rewrite/deny on a `shell` event (the runtime path for inner calls) and a literal rewrite on an `execute` event.
- [x] `node scripts/check-adr.cjs --dir docs/decisions` passes; spec/ADR/changelog wording describes rewrite-only `codemode_gate` and runtime Python redirection.
- [x] `cargo fmt --check` and `cargo clippy` relevant to the changed crate pass (no new warns).
- [ ] Real window (maintainer): an OpenCode chat runs a Code Mode script with dynamically built `curl ... ${ip}` and is not refused as a whole script (the runtime gate decides); a dynamically built `python3 -c ...` is rewritten to `writer run_python` at runtime and never runs raw Python; a literal Python shell call still becomes `writer run_python`; `pip install` is still refused.

## Alternatives Considered

- **Remove the whole-script pre-gate entirely** (delete `writer codemode_gate` and the plugin `execute` branch): simpler, since the runtime hook rewrites every inner shell call; rejected in favor of Option A to keep deterministic literal rewrites before a script starts and the existing CLI seam intact.
- **Keep whole-script refusals but narrow the token heuristic**: rejected because any static scan of JavaScript cannot know a dynamically built command and still false-positives; the runtime hook sees the actual command.
- **Resolve JavaScript expressions or parse the script with an interpreter**: rejected as a second evaluator that duplicates the runtime gate, adds dependencies and still cannot guarantee coverage.
- **Drop the config Python deny patterns and rely only on the hook**: rejected; keeping `deny_shell` fails closed when the plugin hook is not applied, as required by the gate ADR.

## More Information

- Related: [ADR 2026-12-07](2026-12-07-let-auto-mode-approve-everything-but-real-risk-and-make-code-mode-a-proper-path.md) point 3 (Code Mode proper path; whole-script gate amended 2026-12-16), [ADR 2026-12-12](2026-12-12-answer-every-shell-command-in-auto-in-the-opencode-backend.md) (auto answers shell permissions; whole-script gate note amended 2026-12-16), [ADR 2026-12-02](2026-12-02-gate-every-agent-shell-call-through-one-writer-decision-before-it-runs.md) and its 2026-12-03/04 addenda (the one shell decision and OpenCode plugin hook).
- Evidence: OpenCode source `packages/core/src/tool.ts` `beforeExecute`/`run` and `packages/core/src/codemode/tool.ts` (inner `executeTool`/`run` passes `codemode: true`); `fixtures/plugin-shell-order-probe.json`, `fixtures/plugin-tools-probe.json`.
