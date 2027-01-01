"""C16 (ADR 2026-12-31 "Give a server the desktop's MCP servers"): where OpenCode fills `{env:NAME}` in in an `mcp.servers` entry of Writer's
file (address, header, command, environment, OAuth options), what a name that is not set becomes, and whether a value with a quote and a
backslash arrives as it is. Then: does a local server inherit the server's own private variables, and does it start when its entry
empties them. Both MCP servers are this file's own, every value is made up, and no model is asked."""
import http.server, json, os, sys, threading, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gc_helpers import *

PRIVATE = ["OPENCODE_SERVER_PASSWORD", "OPENCODE_CONFIG", "OPENCODE_DISABLE_PROJECT_CONFIG", "OPENCODE_DISABLE_CLAUDE_CODE", "OPENCODE_DISABLE_AUTOUPDATE"]
PLAIN = {"WRITER_MCP_0": "value-zero", "WRITER_MCP_1": "/mcp?key=value-one", "WRITER_MCP_2": "value two", "WRITER_MCP_3": "value-three", "WRITER_MCP_4": "value-four"}
HARD = {**PLAIN, "WRITER_MCP_0": "quo\"te\\back", "WRITER_MCP_2": "quo\"te\\back two", "WRITER_MCP_3": "quo\"te\\back"}
SEEN = []


class Mcp(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.send_response(405)
        self.end_headers()

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
        SEEN.append({"path": self.path, "method": body.get("method"), "x_key": self.headers.get("X-Key"), "x_gone": self.headers.get("X-Gone")})
        if "id" not in body:
            self.send_response(202)
            self.end_headers()
            return
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "c16", "version": "1"}} if body["method"] == "initialize" else {"tools": []}
        data = json.dumps({"jsonrpc": "2.0", "id": body["id"], "result": result}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def run(name, values):
    SEEN.clear()
    web = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Mcp)
    threading.Thread(target=web.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{web.server_port}"
    wrapper = os.path.join(WORK, "c16-server.cjs")
    with open(wrapper, "w") as f:
        f.write(f"""const fs = require("fs"), [out, arg] = process.argv.slice(2), names = {json.dumps(PRIVATE)};
fs.writeFileSync(out, JSON.stringify({{ arg, own: process.env.LOCAL_KEY ?? null, inherited: Object.fromEntries(names.map((n) => [n, process.env[n] === undefined ? "unset" : process.env[n] === "" ? "empty" : "set"])) }}));
process.argv.splice(2, 2);
require({json.dumps(SRV)});
""")
    files = {k: os.path.join(WORK, f"c16-{name}-{k}.json") for k in ("local", "emptied")}
    local = lambda out, more: {"type": "local", "command": [NODE, wrapper, out, "{env:WRITER_MCP_2}", "--name", "x"], "environment": {"LOCAL_KEY": "{env:WRITER_MCP_3}", **more}}
    servers = {
        "remote": {"type": "remote", "url": base + "{env:WRITER_MCP_1}", "headers": {"X-Key": "{env:WRITER_MCP_0}", "X-Gone": "{env:WRITER_MCP_99}"}, "oauth": False},
        "local": local(files["local"], {}),
        "emptied": local(files["emptied"], {n: "" for n in PRIVATE}),
        "signed": {"type": "remote", "url": base + "/signed", "disabled": True, "oauth": {"client_id": "writer", "client_secret": "{env:WRITER_MCP_4}"}},
    }
    out = {}
    try:
        with Server(f"c16-{name}", cfg=writer_cfg(servers=servers), global_config={}, env=values) as s:
            out["status"] = wait_status(s, {k: "connected" for k in ("remote", "local", "emptied")}, timeout=40)
            _, config = s.api("GET", "/api/config")
            docs = config.get("data", config) if isinstance(config, dict) else config
            found = [d["info"]["mcp"]["servers"]["signed"]["oauth"] for d in docs if "signed" in ((d.get("info") or {}).get("mcp") or {}).get("servers", {})]
            out["signed_oauth"] = found
    except Exception as e:
        out["error"] = repr(e)[:400]
    finally:
        web.shutdown()
    out["http"] = [dict(r) for r in SEEN if r["method"] == "initialize"]
    for k, path in files.items():
        out[k] = json.load(open(path)) if os.path.exists(path) else None
    return out


save("c16-mcp-references", {"question": "C16: {env:NAME} in an MCP server's entry", "version": version(), "plain": run("plain", PLAIN), "quotes": run("quotes", HARD)})
