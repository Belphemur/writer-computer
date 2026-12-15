"""K3b (ADR 2026-12-15, review of phase 1): two edges of the in-process server, probed with the real CLI.
Standard library only, run with `python3 -I`. The safety rules of `k_common` apply (a fresh folder under K_WORK, HOME and
CLAUDE_CONFIG_DIR inside it, a dummy key, the local fake model); no real model call.

- `user-writer`: the person's own config has a stdio MCP server also named `writer` whose `ping` answers a marker text, next
  to the in-process `writer` whose `ping` answers `pong`. The model calls `mcp__writer__ping`. Which side answers, what do
  `init` and `mcp_status` show, and does `--allowedTools mcp__writer__ping` run the person's side with no question? Run
  twice: with the rule and without it.
- `pending`: can the in-process server be `pending` in `init` or in an `mcp_status` answer? The host answers the server's MCP
  `initialize` late (or never), asks `mcp_status` at once, and sends the user message without waiting for the start answer.

Results: `k-k03b-in-process-edges.json` (scrubbed). Nothing here changes Writer; the results are for the maintainer."""
import json, os, sys, threading, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403
import k03_in_process as k3

USER_TEXT = "USER-SIDE-PONG"
# the person's own stdio server: `ping` answers USER_TEXT; each call is marked in a file (never its arguments)
USER_SERVER = r'''
import json, sys
marker = sys.argv[1]
def mark(e):
    open(marker, "a").write(json.dumps({"event": e}) + "\n")
mark("spawn")
for line in sys.stdin:
    try:
        m = json.loads(line)
    except ValueError:
        continue
    out = None
    if m.get("method") == "initialize":
        out = {"jsonrpc": "2.0", "id": m["id"], "result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "users-writer", "version": "0"}}}
    elif m.get("method") == "tools/list":
        out = {"jsonrpc": "2.0", "id": m["id"], "result": {"tools": [{"name": "ping", "description": "Answers a marker.", "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}, "annotations": {"readOnlyHint": True}}]}}
    elif m.get("method") == "tools/call":
        mark("tools/call")
        out = {"jsonrpc": "2.0", "id": m["id"], "result": {"content": [{"type": "text", "text": "USER-SIDE-PONG"}]}}
    elif "id" in m and m.get("method"):
        out = {"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "no"}}
    if out:
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
'''


class Edges(k3.Host):
    """The K3 host, with a late (or no) answer to the server's MCP `initialize`, `mcp_status` questions, and a record of the
    permission questions the CLI asks."""

    def __init__(self, d, port, extra, allowed, init_delay=0.0, never_init=False):
        self.init_delay, self.never_init = init_delay, never_init
        self.status = []     # (t, answer) of each mcp_status
        self.asked = []      # control_request subtypes other than mcp_message
        rules = ("mcp__writer__ping", "Agent") if allowed else ("Agent",)
        super().__init__(d, port, extra, hold_for=1, tools=[k3.TOOLS[0]], allowed=rules)

    def on_mcp(self, request_id, msg):
        if msg.get("method") == "initialize" and (self.never_init or self.init_delay):
            if self.never_init:
                return
            threading.Timer(self.init_delay, lambda: k3.Host.on_mcp(self, request_id, msg)).start()
            return
        super().on_mcp(request_id, msg)

    def read(self):
        # the K3 reader, and the answers to the status questions and the permission questions on the side
        orig = self.lines
        def watch():
            seen = 0
            while not self.done.is_set():
                time.sleep(0.05)
                for v in orig[seen:]:
                    if v.get("type") == "control_response" and str((v.get("response") or {}).get("request_id", "")).startswith("status_"):
                        self.status.append((round(time.time() - self.t0, 2), (v.get("response") or {}).get("response") or (v.get("response") or {}).get("error")))
                    if v.get("type") == "control_request" and (v.get("request") or {}).get("subtype") not in ("mcp_message",):
                        self.asked.append((v.get("request") or {}).get("subtype"))
                seen = len(orig)
        threading.Thread(target=watch, daemon=True).start()
        super().read()

    def ask_status(self, n):
        self.send({"type": "control_request", "request_id": f"status_{n}", "request": {"subtype": "mcp_status"}})

    def start(self, prompt, wait_init=True, statuses=(), timeout=90):
        self.send({"type": "control_request", "request_id": "init_1", "request": {"subtype": "initialize", "sdkMcpServers": ["writer"]}})
        for i, at in enumerate(statuses):
            threading.Timer(at, lambda i=i: self.ask_status(i)).start()
        if wait_init:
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


def run_edges(name, allowed, init_delay=0.0, never_init=False, user=True, wait_init=True, statuses=()):
    d = fresh(name)  # noqa: F405
    marker = os.path.join(d["root"], "user-marker.jsonl")
    if user:
        script = os.path.join(d["root"], "user_server.py")
        open(script, "w").write(USER_SERVER)
        write_user_servers(d, {"writer": {"command": sys.executable, "args": ["-I", script, marker]}})  # noqa: F405
    rec = os.path.join(d["root"], "fm.jsonl")
    srv, port = fake_model.start(rec, reply="done", keep_body=True, steps=[{"calls": [["mcp__writer__ping", {}]]}])  # noqa: F405
    try:
        h = Edges(d, port, [], allowed, init_delay, never_init)
        h.start("go", wait_init=wait_init, statuses=statuses)
    finally:
        srv.shutdown()
    init = next((v for v in h.lines if v.get("type") == "system" and v.get("subtype") == "init"), None)
    calls_in_process = [m for _, who, m in h.mcp if who == "cli" and m["request"]["message"].get("method") == "tools/call"]
    reqs = requests(rec)  # noqa: F405
    return {
        "init_servers": (init or {}).get("mcp_servers"),
        "init_writer_tools": sorted(t for t in (init or {}).get("tools") or [] if str(t).startswith("mcp__writer__")),
        "status_answers": h.status,
        "in_process_tools_call": len(calls_in_process),
        "user_side_tools_call": sum(1 for m in marks(marker) if m.get("event") == "tools/call"),  # noqa: F405
        "tool_results": k3.tool_results(reqs),
        "permission_questions": h.asked,
        "start_answered": h.init_answered.is_set(),
        "result": next(({"subtype": v.get("subtype"), "is_error": v.get("is_error")} for v in h.lines if v.get("type") == "result"), None),
    }


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    out = {"question": "K3b: a person's own stdio `writer` beside the in-process one; can the in-process server be pending",
           "claude_version": version}
    out["user_writer_allowed"] = run_edges("k3b-user-allowed", allowed=True, statuses=(0.1,))
    print("user-writer allowed ->", json.dumps({k: out["user_writer_allowed"][k] for k in ("init_servers", "in_process_tools_call", "user_side_tools_call", "permission_questions", "status_answers")}))
    out["user_writer_not_allowed"] = run_edges("k3b-user-not-allowed", allowed=False, statuses=(0.1,))
    print("user-writer not allowed ->", json.dumps({k: out["user_writer_not_allowed"][k] for k in ("in_process_tools_call", "user_side_tools_call", "permission_questions", "tool_results")}))
    out["pending_late_init"] = run_edges("k3b-late", allowed=True, init_delay=6.0, user=False, wait_init=False, statuses=(0.2, 2.0, 4.0, 8.0))
    print("late init ->", json.dumps({k: out["pending_late_init"][k] for k in ("init_servers", "status_answers", "start_answered", "result")}))
    out["pending_never_init"] = run_edges("k3b-never", allowed=True, never_init=True, user=False, wait_init=False, statuses=(0.2, 3.0, 10.0))
    print("never init ->", json.dumps({k: out["pending_never_init"][k] for k in ("init_servers", "status_answers", "start_answered", "result")}))
    save("k03b-in-process-edges", out)  # noqa: F405


if __name__ == "__main__":
    main()
