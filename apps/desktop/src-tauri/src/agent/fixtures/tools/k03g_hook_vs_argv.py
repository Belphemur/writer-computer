"""K3g (ADR 2026-12-15, the maintainer's auto-mode requirement): does the `PreToolUse` hook's `allow` decide exactly what
the base branch's `--allowedTools` entries decided, mode by mode, so the in-process route asks the person no more and no
less than base, and plan mode is not widened? Standard library only, run with `python3 -I`; the safety rules of
`k_common` apply (a fresh folder under K_WORK, HOME and CLAUDE_CONFIG_DIR inside it, a dummy key, the local fake model).

For each mode Writer launches (`manual`, `acceptEdits`, `plan`, `auto`, `dontAsk`) and each tool class:
- `read`: `mcp__writer__search` (`readOnlyHint`), in Writer's allow set;
- `app-approved`: `mcp__writer__skill_create` (a write behind Writer's own card), in Writer's allow set;
- `cli-asked`: `mcp__writer__create` (a write with no card of Writer's), never in the allow set;
the model calls the tool once, under two launches:
- `argv`: base, the allow set as `--allowedTools` entries, no tool hook;
- `hook`: now, no allow entry, the hook answering `allow` for the allow set and nothing otherwise.
Every permission question is answered deny and counted. Recorded: questions, whether the call reached the server, and
the text the model got back when it did not.

Results: `k-k03g-hook-vs-argv.json` (scrubbed). Nothing here changes Writer."""
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403
import k03_in_process as k3
import k03c_foreign_writer as k3c
import k03e_asked_not_allowed as k3e
import k03f_hook_allows as k3f

SKILL_CREATE = {"name": "skill_create", "description": "Creates a skill.",
                "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
                "annotations": {"readOnlyHint": False, "destructiveHint": False}}
ALLOW_SET = ("mcp__writer__search", "mcp__writer__skill_create")
TOOLS = {"read": "mcp__writer__search", "app-approved": "mcp__writer__skill_create", "cli-asked": "mcp__writer__create"}


class Launch(k3f.Hooked):
    def __init__(self, *a, hook=True, **kw):
        super().__init__(*a, **kw)
        self.tools = [k3e.SEARCH, SKILL_CREATE, k3f.CREATE]
        self.hook = hook

    def on_hook(self, rid, r):
        tool = (r.get("input") or {}).get("tool_name")
        allow = self.hook and self.listed.is_set() and tool in ALLOW_SET
        self.hooks.append({"tool": tool, "allow": allow})
        out = {"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow"}} if allow else {}
        self.send({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": out}})

    def start(self, prompt, wait_init=True, statuses=(), timeout=90):
        if self.hook:
            return super().start(prompt, wait_init, statuses, timeout)
        self.send({"type": "control_request", "request_id": "init_1",
                   "request": {"subtype": "initialize", "sdkMcpServers": ["writer"]}})
        self.init_answered.wait(30)
        self.send({"type": "user", "message": {"role": "user", "content": prompt}})
        self.done.wait(timeout)
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(10)
        except Exception:  # noqa: BLE001
            self.proc.kill()
        return self


def run(name, mode, tool, hook):
    d = fresh("k3g-" + name)  # noqa: F405
    rec = os.path.join(d["root"], "fm.jsonl")
    srv, port = fake_model.start(rec, reply="done", keep_body=True, steps=[{"calls": [[tool, {}]]}])  # noqa: F405
    extra = () if hook else ALLOW_SET
    try:
        h = Launch(d, port, mode, extra, "deny", 0.0, 1, "ours", hook=hook)
        h.start("go")
    finally:
        srv.shutdown()
    out = k3e.facts(h, rec)
    out["hooks"] = h.hooks
    out["init_answered"] = h.init_answered.is_set()
    return {k: out[k] for k in ("questions", "writer_side_calls", "answered_by", "hooks", "init_answered")}


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    out = {"question": "K3g: the tool hook's allow against base's --allowedTools, per mode and tool class",
           "claude_version": version, "rows": {}}
    for mode in ("manual", "acceptEdits", "plan", "auto", "dontAsk"):
        for cls, tool in TOOLS.items():
            for launch in ("argv", "hook"):
                key = f"{mode}/{cls}/{launch}"
                out["rows"][key] = run(key.replace("/", "-"), mode, tool, launch == "hook")
                print(key, "->", json.dumps(out["rows"][key])[:400], flush=True)
    same = {}
    for mode in ("manual", "acceptEdits", "plan", "auto", "dontAsk"):
        for cls in TOOLS:
            a, b = out["rows"][f"{mode}/{cls}/argv"], out["rows"][f"{mode}/{cls}/hook"]
            same[f"{mode}/{cls}"] = (a["questions"] == b["questions"] and a["writer_side_calls"] == b["writer_side_calls"])
    out["hook_equals_argv"] = same
    save("k03g-hook-vs-argv", out)  # noqa: F405


if __name__ == "__main__":
    main()
