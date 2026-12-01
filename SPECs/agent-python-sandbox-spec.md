# Agent Python sandbox

ADR: [2026-11-30 Run the agent's Python in a sandbox through Writer's MCP server](../docs/decisions/2026-11-30-run-agent-python-in-a-sandbox-through-writers-mcp-server.md). Feature `python` (`apps/desktop/features/python/`), engine `src-tauri/src/pysandbox/`, skill `writer-python`.

## Tools

`run_python` (a read: no prompt) and `run_python_online` (a write: asks every call, open-world; hidden and refused while `agent.python.network` is off and on Linux). Served by `writer mcp` to every backend; also `writer run_python code=...`.

| Parameter      | Meaning                                                                                                                                    |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `code`         | the script (required)                                                                                                                      |
| `dependencies` | requirements, one per line, plus a PEP 723 block in the code; plain `name[extras]` and specifiers only; at most 32; needs uv               |
| `files`        | vault-relative files or folders, one per line; copied read-only to `vault/` in the working directory; hidden, secret and protected refused |
| `timeout`      | seconds, 1 to 300, default 30                                                                                                              |

Result: `exit N (X s[, dependencies installed in Y s])`, `--- stdout ---`, `--- stderr ---` (each: first and last 32 KiB, a note for the bytes cut). Non-zero exit, timeout and every refusal are error results.

## Toolchain

`agent.python.binary`, else `uv`, else `python3` (standard library only). Missing: an error naming how to install uv or Python. Nothing is installed.

## Run

1. Phase 1 (uv, set not yet built): `uv venv`, `uv pip install --no-build` in the sandbox with network and a read-only disk view, writes to the cache, the new environment and the run folder. Environment kept at `<app data>/python/envs/<hash of the sorted set>`, at most 8 and 2 GiB, least recently used first; one whose interpreter is gone is rebuilt.
2. Phase 2: `python -I -B -u -X utf8 script.py` in the sandbox: reads the system, the interpreter's prefix and the environment; writes the run folder; no network unless `run_python_online`.
3. Limits: timeout kills the process group, and so does a normal exit (background processes do not outlive the run; `setsid` escapes on macOS); `RLIMIT_FSIZE` 256 MiB, no cores, `RLIMIT_AS` 4 GiB (Linux). Environment: locale and time zone only, `HOME`/`TMPDIR`/caches in the run folder.

Sandbox: macOS `sandbox-exec`; Linux `bwrap`, else Landlock (`pysandbox/landlock_sandbox.rs`: reads the system, the interpreter and the environment, writes the run folder and `/dev/null`; the ruleset must be `FullyEnforced`, so Linux 6.2 or newer; an offline run adds a seccomp filter that fails `socket()`, x86_64 and aarch64). None working: the tool refuses with each reason. No unsandboxed setting.

## Settings

`agent.python.binary` (string, blank: automatic), `agent.python.network` (boolean, default off; allows `run_python_online`), kill switch `features.python.enabled`.

## Tests

`pysandbox/` unit tests (profile, `bwrap` argv, Landlock rules and the choice order, toolchain selection, requirement checks, staging, a fake interpreter and sandbox: policy, secrets absent, timeout kills the tree, output caps, uv phases and reuse, missing tools) and real-sandbox tests that skip without a sandbox and `python3` (and a Linux-only Landlock test that skips without kernel support) (write and read outside denied, network blocked with a local listener, runaway killed). Feature tests: `features/python/rust/tests.rs`.

## Not done

Returning produced files (an `outputs` list); online runs on Linux (needs `pasta` or `slirp4netns`); `requires-python`; private package indexes; macOS memory limit; routing the environment through `host_env` (issue #4).
