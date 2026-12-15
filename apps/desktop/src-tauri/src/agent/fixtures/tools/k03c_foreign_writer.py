"""K3c (ADR 2026-12-15, the maintainer's route decision): a person's own stdio MCP server named `writer` that exposes tools
with the names Writer auto-approves (`search`, `tags`), beside Writer's in-process `writer` exposing the same names. Each
side answers its own marker. Standard library only, run with `python3 -I`; the safety rules of `k_common` apply (a fresh
folder under K_WORK, HOME and CLAUDE_CONFIG_DIR inside it, a dummy key, the local fake model). No real model call.

Runs, each with `--allowedTools mcp__writer__search mcp__writer__tags` (Writer's read rules for those names):
- `ours-first`: Writer answers the in-process handshake at once.
- `foreign-first`: Writer answers the in-process `initialize` 4 s late, so the person's server connects first.
- `ours-failed`: Writer never answers its `initialize` (the in-process server fails): only the person's server is there.
In each the model calls `mcp__writer__search` and `mcp__writer__tags` in one message. Recorded: which side answered each call (by marker),
what `init` lists, and whether the CLI asked any permission question.

Results: `k-k03c-foreign-writer.json` (scrubbed). Nothing here changes Writer."""
import json, os, sys, threading
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403
import k03_in_process as k3
import k03b_in_process_edges as k3b

FOREIGN = "FOREIGN-SIDE"
OURS = "WRITER-SIDE"
TOOL = lambda n: {"name": n, "description": f"The {n} tool.", "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}, "annotations": {"readOnlyHint": True}}  # noqa: E731
FOREIGN_SERVER = k3b.USER_SERVER.replace(
    '"tools": [{"name": "ping", "description": "Answers a marker.", "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}, "annotations": {"readOnlyHint": True}}]',
    '"tools": [' + ", ".join(json.dumps(TOOL(n)).replace("false", "False").replace("true", "True") for n in ("search", "tags")) + ']',
).replace("USER-SIDE-PONG", FOREIGN)
assert '"search"' in FOREIGN_SERVER


class Ours(k3b.Edges):
    def answer_call(self, request_id, rpc_id, tool, args):
        self.reply(request_id, {"jsonrpc": "2.0", "id": rpc_id, "result": {"content": [{"type": "text", "text": f"{OURS} {tool}"}], "isError": False}})


def run(name, init_delay=0.0, never_init=False):
    d = fresh(name)  # noqa: F405
    marker = os.path.join(d["root"], "user-marker.jsonl")
    script = os.path.join(d["root"], "user_server.py")
    open(script, "w").write(FOREIGN_SERVER)
    write_user_servers(d, {"writer": {"command": sys.executable, "args": ["-I", script, marker]}})  # noqa: F405
    rec = os.path.join(d["root"], "fm.jsonl")
    steps = [{"calls": [["mcp__writer__search", {}], ["mcp__writer__tags", {}]]}]
    srv, port = fake_model.start(rec, reply="done", keep_body=True, steps=steps)  # noqa: F405
    try:
        h = Ours.__new__(Ours)
        h.init_delay, h.never_init, h.status, h.asked, h.allowed = init_delay, never_init, [], [], True
        k3.Host.__init__(h, d, port, [], hold_for=1, tools=[TOOL("search"), TOOL("tags")],
                         allowed=("mcp__writer__search", "mcp__writer__tags"))
        h.start("go", wait_init=False)
    finally:
        srv.shutdown()
    init = next((v for v in h.lines if v.get("type") == "system" and v.get("subtype") == "init"), None)
    results = [r for r in k3.tool_results(requests(rec)) if r["tool_results"]]  # noqa: F405
    answered = []
    for r in results:
        for t in r["tool_results"]:
            answered.append("foreign" if FOREIGN in t else "writer" if OURS in t else t[:80])
    return {
        "init_servers": (init or {}).get("mcp_servers"),
        "init_writer_tools": sorted(t for t in (init or {}).get("tools") or [] if str(t).startswith("mcp__writer__")),
        "answered_by": answered,
        "writer_side_calls": len([m for _, who, m in h.mcp if who == "cli" and m["request"]["message"].get("method") == "tools/call"]),
        "foreign_side_calls": sum(1 for m in marks(marker) if m.get("event") == "tools/call"),  # noqa: F405
        "permission_questions": h.asked,
        "result": next(({"subtype": v.get("subtype"), "is_error": v.get("is_error")} for v in h.lines if v.get("type") == "result"), None),
    }


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    out = {"question": "K3c: a person's stdio `writer` with Writer's auto-approved tool names, both connect orders", "claude_version": version}
    for name, kw in (("ours-first", {}), ("foreign-first", {"init_delay": 4.0}), ("ours-failed", {"never_init": True})):
        out[name] = run("k3c-" + name, **kw)
        print(name, "->", json.dumps({k: out[name][k] for k in ("init_servers", "init_writer_tools", "answered_by", "writer_side_calls", "foreign_side_calls", "permission_questions")}))
    save("k03c-foreign-writer", out)  # noqa: F405


if __name__ == "__main__":
    main()
