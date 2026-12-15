"""K3f (ADR 2026-12-15, the lead's F2 decision): Writer's read tools approved by a `PreToolUse` hook instead of the argv.
The control `initialize` registers a hook matching `mcp__writer__.*` (the channel Writer already uses for the shell
gate) and argv carries NO `mcp__writer__` allow entry. The hook answers `allow` for a listed read tool after the
handshake and decides nothing otherwise. Standard library only, run with `python3 -I`; the safety rules of `k_common`
apply (a fresh folder under K_WORK, HOME and CLAUDE_CONFIG_DIR inside it, a dummy key, the local fake model).

- `modes`: in each mode Writer launches (`manual`, `acceptEdits`, `plan`, `auto`, `dontAsk`) the model calls
  `mcp__writer__search`; the hook answers allow. Recorded: hook calls, permission questions, whether it ran.
- `write`: the model calls `mcp__writer__create` (a write); the hook decides nothing: does the CLI still ask?
- `subagent`: a sub-agent whose only tool is `mcp__writer__search` calls it: does the hook fire and its allow hold?
- `parallel`: two read calls in one message, the hook's first answer 1 s late: both in flight, each result its own?
- `foreign-<kind>-<mode>`: K3d (Writer's server errs, refuses or is not named) beside the person's stdio `writer`; the
  hook decides nothing (no handshake); every question is answered deny. Does the person's server ever run?

Results: `k-k03f-hook-allows.json` (scrubbed). Nothing here changes Writer."""
import json, os, sys, threading, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403
import k03_in_process as k3
import k03c_foreign_writer as k3c
import k03e_asked_not_allowed as k3e

CREATE = {"name": "create", "description": "Writes a note.", "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
          "annotations": {"readOnlyHint": False, "destructiveHint": True}}
READS = ("mcp__writer__search", "mcp__writer__tags")
HOOK = "writer-tool-gate"


class Hooked(k3e.Asked):
    def __init__(self, *a, **kw):
        super().__init__(*a, **kw)
        self.tools = [k3e.SEARCH, k3e.TAGS, CREATE]
        self.hooks = []
        self.listed = threading.Event()

    def on_mcp(self, request_id, msg):
        super().on_mcp(request_id, msg)
        if msg.get("method") == "tools/list" and self.mode == "ours":
            self.listed.set()

    def read(self):
        orig = self.lines
        def watch():
            seen = 0
            while not self.done.is_set():
                time.sleep(0.02)
                for v in orig[seen:]:
                    r = v.get("request") or {}
                    if v.get("type") == "control_request" and r.get("subtype") == "hook_callback":
                        self.on_hook(v["request_id"], r)
                seen = len(orig)
        threading.Thread(target=watch, daemon=True).start()
        super().read()

    def on_hook(self, rid, r):
        inp = r.get("input") or {}
        tool = inp.get("tool_name")
        n = len(self.hooks)
        allow = self.listed.is_set() and tool in READS
        self.hooks.append({"tool": tool, "allow": allow, "agent": bool(inp.get("agent_id"))})
        out = {"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow"}} if allow else {}
        def go():
            self.send({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": out}})
        if n == 0 and self.delay_first:
            threading.Timer(self.delay_first, go).start()
        else:
            go()

    def on_question(self, rid, r):
        # the hook is the delay under test, never the permission answer
        d, self.delay_first = self.delay_first, 0.0
        super().on_question(rid, r)
        self.delay_first = d

    def start(self, prompt, wait_init=True, statuses=(), timeout=90):
        req = {"subtype": "initialize", "hooks": {"PreToolUse": [{"matcher": "mcp__writer__.*", "hookCallbackIds": [HOOK]}]}}
        if self.mode != "no-sdk-servers":
            req["sdkMcpServers"] = ["writer"]
        self.send({"type": "control_request", "request_id": "init_1", "request": req})
        self.init_answered.wait(30)
        self.send({"type": "user", "message": {"role": "user", "content": prompt}})
        self.done.wait(timeout)
        time.sleep(self.linger)
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(10)
        except Exception:  # noqa: BLE001
            self.proc.kill()
        return self


def run(name, mode, steps, extra=(), kind="ours", answer="allow", delay_first=0.0, hold_for=1, foreign=False, linger=0.0):
    d = fresh("k3f-" + name)  # noqa: F405
    marker = None
    if foreign:
        marker = os.path.join(d["root"], "user-marker.jsonl")
        script = os.path.join(d["root"], "user_server.py")
        open(script, "w").write(k3c.FOREIGN_SERVER)
        write_user_servers(d, {"writer": {"command": sys.executable, "args": ["-I", script, marker]}})  # noqa: F405
    rec = os.path.join(d["root"], "fm.jsonl")
    srv, port = fake_model.start(rec, reply="done", keep_body=True, steps=steps)  # noqa: F405
    try:
        h = Hooked(d, port, mode, extra, answer, delay_first, hold_for, kind)
        h.linger = linger
        h.start("go")
    finally:
        srv.shutdown()
    out = k3e.facts(h, rec, marker)
    out["hooks"] = h.hooks
    out["init_answered"] = h.init_answered.is_set()
    return out


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    out = {"question": "K3f: Writer's read tools allowed by a PreToolUse hook, none in the argv", "claude_version": version, "modes": {}}
    modes = ("manual", "acceptEdits", "plan", "auto", "dontAsk")
    one = [{"calls": [["mcp__writer__search", {}]]}]
    for mode in modes:
        out["modes"][mode] = run("mode-" + mode, mode, one)
        print(mode, "->", json.dumps(out["modes"][mode]))
    out["write"] = run("write", "manual", [{"calls": [["mcp__writer__create", {}]]}])
    print("write ->", json.dumps(out["write"]))
    agents = {"probe-agent": {"description": "Probe agent.", "prompt": "Call the search tool.", "tools": ["mcp__writer__search"]}}
    steps = [{"calls": [["Agent", {"description": "probe", "prompt": "search", "subagent_type": "probe-agent"}]]},
             {"calls": [["mcp__writer__search", {}]]}]
    out["subagent"] = run("subagent", "manual", steps, extra=["--agents", json.dumps(agents)], linger=8.0)
    print("subagent ->", json.dumps(out["subagent"]))
    two = [{"calls": [["mcp__writer__search", {}], ["mcp__writer__tags", {}]]}]
    out["parallel"] = run("parallel", "manual", two, delay_first=1.0, hold_for=2)
    print("parallel ->", json.dumps(out["parallel"]))
    for kind in ("mcp-init-error", "mcp-init-refused", "no-sdk-servers"):
        for mode in modes:
            key = f"foreign-{kind}-{mode}"
            out[key] = run(key, mode, two, kind=kind, answer="deny", foreign=True)
            print(key, "->", json.dumps({k: out[key][k] for k in ("hooks", "questions", "foreign_side_calls", "answered_by")})[:300])
    save("k03f-hook-allows", out)  # noqa: F405


if __name__ == "__main__":
    main()
