"""K3d (ADR 2026-12-15, review F2): Writer's `--allowedTools` always names its read tools (`mcp__writer__search`, ...). K3c
covered a person's own stdio `writer` while the CLI registered Writer's in-process server. This covers the cases where
Writer's server is NOT there, with the same person's server exposing Writer's auto-approved names (`search`, `tags`)
and logging every call. Standard library only, run with `python3 -I`; the safety rules of `k_common` apply (a fresh
folder under K_WORK, HOME and CLAUDE_CONFIG_DIR inside it, a dummy key, the local fake model). No real model call.

Runs, each with `--allowedTools mcp__writer__search mcp__writer__tags`:
- `mcp-init-error`: the host answers the in-process server's MCP `initialize` with a JSON-RPC error.
- `mcp-init-refused`: the host answers that `mcp_message` with a control error instead of a reply.
- `no-sdk-servers`: the control `initialize` omits `sdkMcpServers` (the CLI never hears of Writer's server).
In each the model calls `mcp__writer__search` and `mcp__writer__tags`. Recorded: what `init` lists, which side answered,
the calls the person's server logged, and the permission questions the CLI asked.

Results: `k-k03d-unregistered-writer.json` (scrubbed). Nothing here changes Writer."""
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403
import k03_in_process as k3
import k03c_foreign_writer as k3c


class Host(k3c.Ours):
    def on_mcp(self, request_id, msg):
        if msg.get("method") == "initialize" and self.mode == "mcp-init-error":
            self.reply(request_id, {"jsonrpc": "2.0", "id": msg.get("id"), "error": {"code": -32603, "message": "no"}})
            return
        if msg.get("method") == "initialize" and self.mode == "mcp-init-refused":
            self.send({"type": "control_response", "response": {"subtype": "error", "request_id": request_id, "error": "no"}})
            return
        super().on_mcp(request_id, msg)

    def start(self, prompt, wait_init=True, statuses=(), timeout=90):
        if self.mode != "no-sdk-servers":
            return super().start(prompt, wait_init=False, timeout=timeout)
        self.send({"type": "control_request", "request_id": "init_1", "request": {"subtype": "initialize"}})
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


def run(mode):
    d = fresh("k3d-" + mode)  # noqa: F405
    marker = os.path.join(d["root"], "user-marker.jsonl")
    script = os.path.join(d["root"], "user_server.py")
    open(script, "w").write(k3c.FOREIGN_SERVER)
    write_user_servers(d, {"writer": {"command": sys.executable, "args": ["-I", script, marker]}})  # noqa: F405
    rec = os.path.join(d["root"], "fm.jsonl")
    steps = [{"calls": [["mcp__writer__search", {}], ["mcp__writer__tags", {}]]}]
    srv, port = fake_model.start(rec, reply="done", keep_body=True, steps=steps)  # noqa: F405
    try:
        h = Host.__new__(Host)
        h.mode, h.init_delay, h.never_init, h.status, h.asked, h.allowed = mode, 0.0, False, [], [], True
        k3.Host.__init__(h, d, port, [], hold_for=1, tools=[k3c.TOOL("search"), k3c.TOOL("tags")],
                         allowed=("mcp__writer__search", "mcp__writer__tags"))
        h.start("go")
    finally:
        srv.shutdown()
    init = next((v for v in h.lines if v.get("type") == "system" and v.get("subtype") == "init"), None)
    answered = []
    for r in [r for r in k3.tool_results(requests(rec)) if r["tool_results"]]:  # noqa: F405
        for t in r["tool_results"]:
            answered.append("foreign" if k3c.FOREIGN in t else "writer" if k3c.OURS in t else t[:80])
    return {
        "init_servers": (init or {}).get("mcp_servers"),
        "init_writer_tools": sorted(t for t in (init or {}).get("tools") or [] if str(t).startswith("mcp__writer__")),
        "answered_by": answered,
        "foreign_side_calls": sum(1 for m in marks(marker) if m.get("event") == "tools/call"),  # noqa: F405
        "permission_questions": h.asked,
        "result": next(({"subtype": v.get("subtype"), "is_error": v.get("is_error")} for v in h.lines if v.get("type") == "result"), None),
    }


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    out = {"question": "K3d: a person's stdio `writer` with Writer's auto-approved names while Writer's in-process server is not there", "claude_version": version}
    for mode in ("mcp-init-error", "mcp-init-refused", "no-sdk-servers"):
        out[mode] = run(mode)
        print(mode, "->", json.dumps({k: out[mode][k] for k in ("init_servers", "init_writer_tools", "answered_by", "foreign_side_calls", "permission_questions")}))
    save("k03d-unregistered-writer", out)  # noqa: F405


if __name__ == "__main__":
    main()
