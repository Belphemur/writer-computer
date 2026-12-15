"""K3 (ADR 2026-12-15 "Serve Writer's tools to Claude in-process"): the in-process MCP server over the chat's stream-json channel.
Standard library only, run with `python3 -I`. The safety rules of `k_common` apply: a fresh folder under K_WORK, HOME and
CLAUDE_CONFIG_DIR inside it, a dummy key, the local fake model (`shared/capture/fake_model.py`); no real model call.

This script is the host: it names the server `writer` in its `initialize` control request (`sdkMcpServers`) and answers the
CLI's `mcp_message` control requests itself, the way Writer's transport does. Two probes, then two fixtures:

- `parallel`: the model calls two read-only tools of the server in one message. The host holds the first call's answer until
  the second call arrives (or 15 s pass), then answers both, the LATER call first: were they in flight at once, and did both
  results reach the model, each under its own call?
- `parallel-plain`: the same with tools that carry no annotations.
- `duplicate`: the person's own config also has a stdio server named `writer`: which one does `init` list?
- `subagent`: the model launches a sub-agent defined with `--agents` whose only tool is `mcp__writer__ping`; the sub-agent calls
  it: does the call reach the in-process server, and does its result reach the sub-agent?

Fixtures (scrubbed, with K_FIXTURES set): `claude-init-in-process.json` (the real `system/init` with the server connected) and
`claude-in-process-session.jsonl` (the `mcp_message` requests of the parallel session, in order, with the host's replies)."""
import json, os, subprocess, sys, threading, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403

# read-only, as Writer's read tools are annotated (`cli::mcp::tool_json`): the CLI may run such tools concurrently
READ = {"readOnlyHint": True, "openWorldHint": False}
TOOLS = [
    {"name": "ping", "description": "Answers pong.", "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}, "annotations": READ},
    {"name": "echo", "description": "Answers its text.", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "additionalProperties": False}, "annotations": READ},
]
# what Writer answers a revision it does not list (`cli::mcp::PROTOCOLS`, newest first)
PROTOCOL = "2025-06-18"


class Host:
    """One CLI process driven over stream-json, the in-process server `writer` answered here."""

    def __init__(self, d, port, extra, hold_for=0, tools=None, allowed=("mcp__writer__ping", "mcp__writer__echo", "Agent")):
        self.proc = subprocess.Popen(
            [BIN, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
             "--no-session-persistence", "--permission-mode", "default",
             "--allowedTools", *allowed] + extra,
            cwd=d["cwd"], env=env(d, f"http://127.0.0.1:{port}"), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, bufsize=1)
        self.lock = threading.Lock()
        self.lines = []          # every stdout line, parsed
        self.mcp = []            # (t, direction, line) of the mcp_message exchange
        self.calls_open = []     # tools/call requests not answered yet: (request_id, rpc id, tool, t)
        self.in_flight_max = 0
        self.hold_for = hold_for  # hold tools/call answers until this many are open (or 15 s), then answer the last first
        self.tools = tools or TOOLS
        self.held_since = None
        self.init_answered = threading.Event()
        self.done = threading.Event()
        self.t0 = time.time()
        threading.Thread(target=self.read, daemon=True).start()
        threading.Thread(target=self.release_on_timeout, daemon=True).start()

    def send(self, obj):
        line = json.dumps(obj)
        with self.lock:
            try:
                self.proc.stdin.write(line + "\n")
                self.proc.stdin.flush()
            except (OSError, ValueError):  # the run is over: a late answer has nobody to go to
                pass
        return line

    def reply(self, request_id, rpc):
        line = self.send({"type": "control_response", "response": {"subtype": "success", "request_id": request_id, "response": {"mcp_response": rpc}}})
        self.mcp.append((round(time.time() - self.t0, 2), "host", json.loads(line)))

    def answer_call(self, request_id, rpc_id, tool, args):
        text = "pong" if tool == "ping" else str((args or {}).get("text", ""))
        self.reply(request_id, {"jsonrpc": "2.0", "id": rpc_id, "result": {"content": [{"type": "text", "text": text}], "isError": False}})

    def release(self):
        with self.lock:
            open_, self.calls_open = self.calls_open, []
        for request_id, rpc_id, tool, args, _ in reversed(open_):
            self.answer_call(request_id, rpc_id, tool, args)

    def release_on_timeout(self):
        while not self.done.is_set():
            time.sleep(0.2)
            with self.lock:
                late = self.calls_open and time.time() - self.calls_open[0][4] > 15
            if late:
                self.release()

    def on_mcp(self, request_id, msg):
        method, rpc_id = msg.get("method"), msg.get("id")
        if method == "initialize":
            self.reply(request_id, {"jsonrpc": "2.0", "id": rpc_id, "result": {
                "protocolVersion": PROTOCOL,
                "capabilities": {"tools": {"listChanged": False}}, "serverInfo": {"name": "writer", "version": "0"}}})
        elif rpc_id is None:
            self.reply(request_id, {"jsonrpc": "2.0", "result": {}})
        elif method == "tools/list":
            self.reply(request_id, {"jsonrpc": "2.0", "id": rpc_id, "result": {"tools": self.tools}})
        elif method == "tools/call":
            p = msg.get("params") or {}
            with self.lock:
                self.calls_open.append((request_id, rpc_id, p.get("name"), p.get("arguments"), time.time()))
                self.in_flight_max = max(self.in_flight_max, len(self.calls_open))
                ready = len(self.calls_open) >= max(1, self.hold_for)
            if ready:
                self.release()
        else:
            self.reply(request_id, {"jsonrpc": "2.0", "id": rpc_id, "error": {"code": -32601, "message": "method not found"}})

    def read(self):
        for raw in self.proc.stdout:
            raw = raw.strip()
            if not raw:
                continue
            try:
                v = json.loads(raw)
            except ValueError:
                continue
            self.lines.append(v)
            if v.get("type") == "control_request" and (v.get("request") or {}).get("subtype") == "mcp_message":
                self.mcp.append((round(time.time() - self.t0, 2), "cli", v))
                self.on_mcp(v["request_id"], v["request"].get("message") or {})
            elif v.get("type") == "control_response" and (v.get("response") or {}).get("request_id") == "init_1":
                self.init_answered.set()
            elif v.get("type") == "result":
                self.done.set()
        self.done.set()

    def run(self, prompt, timeout=120):
        self.send({"type": "control_request", "request_id": "init_1", "request": {"subtype": "initialize", "sdkMcpServers": ["writer"]}})
        self.init_answered.wait(30)
        self.send({"type": "user", "message": {"role": "user", "content": prompt}})
        self.done.wait(timeout)
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        return self


def tool_results(reqs):
    """The tool results each fake-model request carried (the text of each `tool_result` of its last message)."""
    out = []
    for r in reqs:
        msgs = (r.get("body") or {}).get("messages") or []
        last = msgs[-1].get("content") if msgs else None
        got = []
        if isinstance(last, list):
            for b in last:
                if isinstance(b, dict) and b.get("type") == "tool_result":
                    c = b.get("content")
                    got.append(c if isinstance(c, str) else " ".join(x.get("text", "") for x in c if isinstance(x, dict)))
        # the launch tool's own result is CLI boilerplate (an agent id, a scratch path): only that it was there
        got = ["<launch text>" if "agentId" in g else scrub_text(g[:300]) for g in got]  # noqa: F405
        ids = [b.get("tool_use_id") for b in (last if isinstance(last, list) else []) if isinstance(b, dict) and b.get("type") == "tool_result"]
        out.append({"n": r["n"], "fired": r["fired"], "has_agent_tool": "Agent" in r["tools"], "tool_results": got, "tool_result_ids": ids})
    return out


def probe(name, steps, extra, hold_for, tools=None, user_servers=None):
    d = fresh(name)
    if user_servers:
        write_user_servers(d, user_servers)  # noqa: F405
    rec = os.path.join(d["root"], "fm.jsonl")
    srv, port = fake_model.start(rec, reply="done", keep_body=True, steps=steps)  # noqa: F405
    try:
        h = Host(d, port, extra, hold_for, tools).run("go")
    finally:
        srv.shutdown()
    calls = [m for _, who, m in h.mcp if who == "cli" and m["request"]["message"].get("method") == "tools/call"]
    init = next((v for v in h.lines if v.get("type") == "system" and v.get("subtype") == "init"), None)
    facts = {
        "tools_call_requests": len(calls),
        "tool_use_ids": [((c["request"]["message"].get("params") or {}).get("_meta") or {}).get("claudecode/toolUseId") for c in calls],
        "in_flight_max": h.in_flight_max,
        "answer_order": [m["response"]["response"]["mcp_response"].get("id") for _, who, m in h.mcp if who == "host" and "result" in m["response"]["response"]["mcp_response"] and "content" in m["response"]["response"]["mcp_response"]["result"]],
        "init_servers": (init or {}).get("mcp_servers"),
        "init_writer_tools": sorted(t for t in (init or {}).get("tools") or [] if str(t).startswith("mcp__writer__")),
        "requests": tool_results(requests(rec)),  # noqa: F405
        "result": next(({"subtype": v.get("subtype"), "is_error": v.get("is_error")} for v in h.lines if v.get("type") == "result"), None),
        "exit": h.proc.returncode,
    }
    return h, init, facts


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405

    # (a) two calls of the server in one model message; the host holds the first answer until the second call is in
    h_par, init, par = probe("k3-parallel", [{"calls": [["mcp__writer__ping", {}], ["mcp__writer__echo", {"text": "second"}]]}], [], hold_for=2)
    print("parallel ->", json.dumps({k: par[k] for k in ("tools_call_requests", "in_flight_max", "answer_order", "result")}), [(r["tool_results"], r["tool_result_ids"]) for r in par["requests"]])
    plain_tools = [{k: v for k, v in t.items() if k != "annotations"} for t in TOOLS]
    _, _, plain = probe("k3-parallel-plain", [{"calls": [["mcp__writer__ping", {}], ["mcp__writer__echo", {"text": "second"}]]}], [], hold_for=2, tools=plain_tools)
    print("parallel-plain ->", json.dumps({k: plain[k] for k in ("tools_call_requests", "in_flight_max", "result")}))
    # a stdio server named `writer` in the person's own config, beside the in-process one
    _, _, dup = probe("k3-duplicate", [{"calls": [["mcp__writer__ping", {}]]}], [], hold_for=1, user_servers={"writer": stdio("writer")})  # noqa: F405
    print("duplicate ->", json.dumps({k: dup[k] for k in ("init_servers", "init_writer_tools", "tools_call_requests", "result")}))

    # (b) a sub-agent whose only tool is the server's ping
    agents = {"probe-agent": {"description": "Probe agent.", "prompt": "Call the ping tool.", "tools": ["mcp__writer__ping"]}}
    steps = [
        {"calls": [["Agent", {"description": "probe", "prompt": "ping", "subagent_type": "probe-agent"}]]},
        {"calls": [["mcp__writer__ping", {}]], "unless": "Agent"},
    ]
    h_sub, _, sub = probe("k3-subagent", steps, ["--agents", json.dumps(agents)], hold_for=1)
    print("subagent ->", json.dumps({k: sub[k] for k in ("tools_call_requests", "result")}), [(r["has_agent_tool"], r["tool_results"]) for r in sub["requests"]])

    save("k03-in-process", {"question": "K3: Writer's tools served in-process over stream-json (sdkMcpServers)", "claude_version": version,  # noqa: F405
                            "parallel": par, "parallel_plain": plain, "duplicate": dup, "subagent": sub})

    if FIX and init:  # noqa: F405
        keep = {k: init.get(k) for k in ("type", "subtype", "mcp_servers", "tools")}
        keep["tools"] = [t for t in (keep.get("tools") or []) if str(t).startswith("mcp__writer__")]
        keep["claude_version"] = version
        open(os.path.join(FIX, "claude-init-in-process.json"), "w").write(scrub_text(json.dumps(keep, indent=1)) + "\n")  # noqa: F405
        session = "".join(scrub_text(json.dumps({"from": who, "line": m})) + "\n" for _, who, m in h_par.mcp)  # noqa: F405
        open(os.path.join(FIX, "claude-in-process-session.jsonl"), "w").write(session)
        print("fixtures written")


if __name__ == "__main__":
    main()
