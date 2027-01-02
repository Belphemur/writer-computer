"""K8 (ADR 2026-12-31 "Give a server the desktop's MCP servers"): does a `--mcp-config` file reach its servers with the values of
`${WRITER_MCP_<n>}` from the environment, in a header, a URL query, an argument and a variable of a server's own; what a name that
is not set becomes; and does the file add to the servers of the user's config. The model is the local fake, every address is this
machine, the values are made up. Run it as k07 is run."""
import http.server, json, os, sys, threading
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *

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
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "k8", "version": "1"}} if body["method"] == "initialize" else {"tools": []}
        data = json.dumps({"jsonrpc": "2.0", "id": body["id"], "result": result}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Mcp)
threading.Thread(target=srv.serve_forever, daemon=True).start()
base = f"http://127.0.0.1:{srv.server_port}"
d = fresh("k8")
out_file = os.path.join(d["root"], "local.json")
script = "require('fs').writeFileSync(process.argv[1], JSON.stringify({arg: process.argv[2], env: process.env.LOCAL_KEY, inherited: process.env.WRITER_MCP_0 || null}))"
write_user_servers(d, {"usr": {"type": "http", "url": base + "/usr"}})
config = {"mcpServers": {
    "remote": {"type": "http", "url": base + "/remote?key=${WRITER_MCP_1}", "headers": {"X-Key": "${WRITER_MCP_0}"}},
    "gone": {"type": "http", "url": base + "/gone", "headers": {"X-Gone": "${WRITER_MCP_99}"}},
    "local": {"type": "stdio", "command": NODE, "args": ["-e", script, out_file, "${WRITER_MCP_2}"], "env": {"LOCAL_KEY": "${WRITER_MCP_3}"}},
}}
path = os.path.join(d["root"], "mcp.json")
json.dump(config, open(path, "w"))
model, port = fake_model.start(os.path.join(d["root"], "fm.jsonl"), reply="done")
e = env(d, f"http://127.0.0.1:{port}")
e.update({"WRITER_MCP_0": "value-zero", "WRITER_MCP_1": "value-one", "WRITER_MCP_2": "value two", "WRITER_MCP_3": "value-three"})
try:
    p = subprocess.run([BIN, "-p", "go", "--output-format", "stream-json", "--verbose", "--mcp-config", path], cwd=d["cwd"], env=e, capture_output=True, text=True, timeout=240, stdin=subprocess.DEVNULL)
finally:
    model.shutdown()
init = next((json.loads(l) for l in p.stdout.splitlines() if '"subtype":"init"' in l), {})
save("k08-mcp-config-env", {
    "question": "K8: --mcp-config with ${NAME} references", "claude_version": subprocess.run([BIN, "--version"], capture_output=True, text=True, env=env(d)).stdout.strip(),
    "exit": p.returncode, "http": SEEN, "local": json.load(open(out_file)) if os.path.exists(out_file) else None,
    "init_servers": init.get("mcp_servers"), "stderr": p.stderr[:600]})
