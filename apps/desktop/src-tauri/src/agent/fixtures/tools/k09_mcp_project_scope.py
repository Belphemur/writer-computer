"""K9 (ADR 2026-12-31 "Give a server the desktop's MCP servers"): what `claude mcp list` and `claude mcp get` say of the servers of a
folder's own `.mcp.json`: one nobody answered for, one the person approved and one they rejected. The folder, its servers and the
temp user config are made up. Run it as k07 is run."""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *

d = fresh("k9")
json.dump({"mcpServers": {name: stdio(name) for name in ("waits", "approved", "rejected")}}, open(os.path.join(d["cwd"], ".mcp.json"), "w"))
project = {"hasTrustDialogAccepted": True, "enabledMcpjsonServers": ["approved"], "disabledMcpjsonServers": ["rejected"]}
json.dump({"mcpServers": {}, "projects": {p: project for p in (d["cwd"], os.path.realpath(d["cwd"]))}}, open(os.path.join(d["cfg"], ".claude.json"), "w"))
os.makedirs(os.path.join(d["cwd"], ".claude"))
json.dump({k: v for k, v in project.items() if k.endswith("Servers")}, open(os.path.join(d["cwd"], ".claude", "settings.local.json"), "w"))

R = {"question": "K9: mcp list and mcp get of a folder's own servers", "claude_version": subprocess.run([BIN, "--version"], capture_output=True, text=True, env=env(d)).stdout.strip(), "servers": {}}
text = lambda t: t.replace(NODE, "/usr/bin/node").replace(SRV, "<server>")
p, _ = run(["mcp", "list"], d)
R["list"] = {"exit": p.returncode, "stdout": text(p.stdout)}
for name in ("waits", "approved", "rejected"):
    p, _ = run(["mcp", "get", name], d)
    R["servers"][name] = {"exit": p.returncode, "stdout": text(p.stdout), "stderr": p.stderr}
save("k09-mcp-project-scope", R)
