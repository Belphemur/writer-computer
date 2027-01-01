"""K10 (ADR 2026-12-31 "Give a server the desktop's MCP servers"): does a `stdio` server of a `--mcp-config` file inherit the agent's own
login, and does it start when its entry empties those names. The model is the local fake and both logins are made up. Run it as k07 is run."""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *

NAMES = ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"]
d = fresh("k10")
wrapper = os.path.join(d["root"], "server.cjs")
open(wrapper, "w").write(f"""const fs = require("fs"), out = process.argv[2], names = {json.dumps(NAMES)};
fs.writeFileSync(out, JSON.stringify(Object.fromEntries(names.map((n) => [n, process.env[n] === undefined ? "unset" : process.env[n] === "" ? "empty" : "has the value"]))));
process.argv.splice(2, 1);
require({json.dumps(SRV)});
""")
seen = {name: os.path.join(d["root"], name + ".json") for name in ("plain", "emptied")}
servers = {name: {"type": "stdio", "command": NODE, "args": [wrapper, out, "--name", name]} for name, out in seen.items()}
servers["emptied"]["env"] = {n: "" for n in NAMES}
path = os.path.join(d["root"], "mcp.json")
json.dump({"mcpServers": servers}, open(path, "w"))
model, port = fake_model.start(os.path.join(d["root"], "fm.jsonl"), reply="done")
e = env(d, f"http://127.0.0.1:{port}")
e["CLAUDE_CODE_OAUTH_TOKEN"] = "sk-ant-oat01-made-up"
try:
    p = subprocess.run([BIN, "-p", "go", "--output-format", "stream-json", "--verbose", "--mcp-config", path], cwd=d["cwd"], env=e, capture_output=True, text=True, timeout=240, stdin=subprocess.DEVNULL)
finally:
    model.shutdown()
init = next((json.loads(l) for l in p.stdout.splitlines() if '"subtype":"init"' in l), {})
save("k10-mcp-private-env", {
    "question": "K10: the agent's login in the environment of a stdio server", "claude_version": subprocess.run([BIN, "--version"], capture_output=True, text=True, env=env(d)).stdout.strip(),
    "exit": p.returncode, "seen": {name: json.load(open(out)) if os.path.exists(out) else None for name, out in seen.items()},
    "init_servers": init.get("mcp_servers"), "stderr": p.stderr[:400]})
