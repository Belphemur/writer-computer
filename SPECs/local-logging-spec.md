# Local logging

Decision: [ADR 2026-11-16](../docs/decisions/2026-11-16-always-write-local-error-logs.md). Code: `apps/desktop/src-tauri/src/logging.rs`, `commands/logs.rs`, `apps/desktop/src/lib/logger.ts`.

## Goal

Every run of Writer and of the `writer` CLI writes errors and warnings to local files, so a problem reported from the real app can be diagnosed afterwards. Logs never leave the machine.

## Where and how long

- Directory: the OS log dir of the app identifier (`~/Library/Logs/com.writer-computer/` on macOS; `$XDG_DATA_HOME/<id>/logs` on Linux; `%LOCALAPPDATA%\<id>\logs` on Windows).
- `writer.<YYYY-MM-DD>.log` for the app, `cli.<YYYY-MM-DD>.log` for the CLI. Daily rotation (UTC), at most 3 files per prefix, older ones deleted at startup and on rotation.
- Headless host (`writer serve`): `<data-dir>/logs/writer.<YYYY-MM-DD>.log` through `logging::init_host`, never the OS log dir; details in [`SPECs/server-mode-spec.md`](server-mode-spec.md) §2.1.

## Line format

One JSON object per line:

```json
{
  "pid": 4242,
  "timestamp": "2026-11-16T10:00:00.123456Z",
  "level": "ERROR",
  "fields": {
    "message": "TypeError: x is not a function",
    "source": "plugin",
    "window": "main",
    "plugin": "copilot",
    "phase": "load",
    "version": "4.0.20",
    "stack": "...",
    "repeats": 0
  },
  "target": "frontend"
}
```

Targets: `frontend` (all webview events), `app`, `panic`, `cli`, `ipc`, `plugin_proc` (plugin child process stderr head, 2 KB, and non-zero exits at info), the headless host's `serve`, `agent`, `gateway` and `control` (see [`SPECs/server-mode-spec.md`](server-mode-spec.md) §2.1), and each Rust module path (`log::` macros).

## Levels

`error`, `warn` and `info` by default. Setting `diagnostics.log-level` (`error|warn|info|debug`, default `info`) applies at runtime; `WRITER_LOG=<level|off>` overrides it. Debug adds the file watcher's diagnostics (`target: "watcher"`) that used to need `WRITER_WATCHER_LOG`.

## Sources

- Rust: `log::` and `tracing` macros, one subscriber; `eprintln!` calls were replaced. A panic hook logs message, location, thread and a backtrace, then flushes before abort.
- Frontend: `installGlobalLogging()` (called first in `main.tsx`) forwards `window.onerror`, `unhandledrejection`, `console.error`/`console.warn` (originals still run), failed IPC commands (command name and error text, never arguments), React error boundary catches, plugin errors (`recordPluginError`: plugin id, phase, version, message, stack) and the missing-API diagnostic (warn, phase `missing-api`; only when `writer.plugins.debug` is on or in dev). Plugin phases in use: `load`, `unload`, `seed`, `prime-agent-paths`, `command:run|check`, `event:<name>`, `ribbon`, `modal-open`, `view-close`, `settings-tab`, `bases-view:*`, `missing-api`.
- Plugin processes: stderr head and non-zero exit, with plugin id and program name.
- CLI: a failed command logs its name, exit code and the first 500 characters of stderr (never its arguments).
- IPC (the CLI-to-app socket, `target: "ipc"`): one `info` line per connection with the command's registered name (`-` for a request that never reached a command), the outcome (`ok` or the error code such as `unauthorized`, `invalid_path`, `timeout`) and `duration_ms`. Never arguments, paths, note contents, the command string a client sent or the token; `ipc::tests` checks a request with a secret file name, a heading and a guessed token leaves none of them in the log. Endpoint problems at startup are `log::warn!` without a path. A chat-bound call refused because it cannot be tied to a live chat (`this chat has no running agent`) logs one `warn` with the check that failed, named as a class (`no chat key`, `the session names no live chat`, `the call is not from the chat's process tree`, `the chat is closed`, …): never a chat id, a session, a key or a call.
- Batching: entries are buffered for 1 s or 50 entries, identical messages (same level, source, plugin, phase, first 300 chars) are sent once per 60 s with a `repeats` count later, 100 entries per 10 s per window at most (Rust caps 300 per 10 s overall), message 4000 and stack 8000 characters.

## Privacy rules

Applied by `logging::sanitize_line` on the writer thread to every line:

- Vault roots become `<vault>`, the home directory (and any `/Users/<x>`, `/home/<x>`) becomes `~`.
- `sk-...`, GitHub and Slack tokens, AWS key ids, `Bearer ...`, `Authorization: ...`, `api_key=`, `token=`, `password=`, `secret=` style pairs (also inside JSON) and URL userinfo become `[redacted]`; URL query strings become `?[redacted]`.
- Lines over 16 KB have their strings truncated.
- The OpenCode server (`target: "opencode"`): each step of a start with its elapsed time (launch, ready line, version, config read, event stream, configuration gate), the program file name and its fixed arguments (`serve --hostname 127.0.0.1 --port 0`, no secret in them), the count of environment variables (never their names or values), and the loopback port it listens on (not a secret; the password is never logged). A start that fails logs one `warn` with its reason; an early exit or a missing ready line adds the exit code or signal and the tail of the process's output, the last 12 lines and at most 600 bytes, kept in memory only: the server's password is replaced literally, the pipeline's patterns (home and vault paths, secret shapes) run, and only then is the text cut to its newest bytes. Later steps log the session's creation, readiness and announcement with their elapsed time, the first dropped event of each server start, and the start watchdog when it ends a turn. No ids, paths or message contents.
- Failed `git`, `git-lfs`, `gh` and `fj` calls log their stderr on target `git`, named by program and subcommand only (`git fetch`, `gh auth`; an option's value such as `-H nas` is never the name, each forge table entry declares its own valued options), never by arguments. What protects it: URL credentials are stripped, the pipeline patterns above run over the whole stderr, and only then is it cut to 4 KiB (so a token straddling the cut is never half shown). Writer's tokens are read only inside the credential helper process, whose request and answer and every call's stdout are never logged (`git/log_tests.rs`). Limits: a token with no recognisable shape (a Forgejo hex token) has no pattern, and a generic long-hex pattern is not added because it would redact commit SHAs, which are useful in git logs. git's `GIT_TRACE*` and `GIT_CURL_VERBOSE` variables are removed from every child (they would print request headers). Hook output (a `pre-push` hook's stderr) can be logged, redacted like the rest. It may hold remote host and repository names (already in the remote URL Writer logs).
- Nothing logs note contents, `secretStorage` values or clipboard text; callers pass error text, not data. A plugin that prints a note in its own `console.error` would have that text capped but not recognized: this is a known limit.

## UX

- Command palette: "Open log folder" and "Copy recent errors" (last 200 error/warn lines, redacted, one line each).
- Settings > Logs: the log folder path, the same two buttons, and the level setting. Failed plugins in Settings > Manage plugins say "details: Settings, Logs".
- No new capability permission: opening the folder uses the opener plugin from Rust.
- Log view (ADR 2026-11-23): the core component `src/components/log-view.tsx` shows one target's lines, today's last 200 then live, in a settings section (Settings > Git > Logs is the first; the next feature adds its target to `logging::tail::WATCHABLE_TARGETS`). Time, level and message per line, monospace, errors in `--danger`, warnings in `--warning`; the Errors filter and "Show logs" mean errors and warnings (a failed call that is not a refused sign-in logs as a warning); All / Errors, Copy (the visible lines), Open log folder; pinned to the end unless scrolled up; no feed while the section is closed.
- Commands `log_tail { target, limit <= 500 }` (the last 4 MiB of today's `writer.*.log`, newest last), `log_watch { target }` (returns an id; lines arrive as the `log:line` event `{ id, line }` on the asking window) and `log_unwatch { id }`, only for allowlisted targets. The feed is fed by the writer thread after `sanitize_line` (`logging/tail.rs`: a counter check when nobody watches, else a text compare of `"target":"<t>"` against the open feeds (a line of no feed's target is not parsed) and a non-blocking `try_send`), so the view shows exactly what the file holds. At most 50 lines per second per feed, then a "n lines skipped" line; at most 8 feeds per window; feeds end on `log_unwatch`, when the section closes, when the window is destroyed and when its page (re)loads.

## Tests

Rust (`logging::tests`, `logging::tail::tests` (tail bounded and target-only, feeds, rate cap, lifetime), `commands::logs::tests`, `git::log_tests`): path and secret redaction, JSON validity after truncation, level resolution and runtime reload, file naming, retention of 3 files per prefix, concurrent writers (8 threads) produce whole lines, 50k events do not block with a dead disk, `log` crate bridge, recent-errors merge, panic description, frontend entry shape and rate limiter. Frontend (`tests/logger.test.ts`, `plugin-error-logging.test.ts`, `logs-section.test.tsx`, `command-registry.test.ts`, `log-view.test.tsx`, `logs-ipc.test.ts`): batching, dedupe, caps, rate limit, handler wiring, IPC failure logging, plugin phases, the Settings block and palette commands.

## Not verified

Not run in a real window: the log folder opening in Finder, real file rotation across midnight, the panic flush under `panic = "abort"`, the `writer` symlink path writing `cli.*.log`.

## Lifecycle and crash lines

- `writer started` on launch, `writer exiting` (`stage=exit-requested`, then `stage=exit`) on quit. Panics are logged by the panic hook (message, location, backtrace, flushed before abort).
- Native crashes, force quits, `kill -9` and power loss leave no line, so a `writer.running` file in the log directory holds the pid while the app runs and is removed on a clean exit. If the next launch finds it with a dead pid it logs a warn: `previous run did not exit cleanly`.
