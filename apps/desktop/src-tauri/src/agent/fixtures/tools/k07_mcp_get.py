"""K7 (ADR 2026-12-31 "Give a server the desktop's MCP servers"): what `claude mcp get <name>` prints, for each kind of server and
value. The temp user config (never the real one) holds made-up servers; no model is involved. The output is kept as it is printed,
but for the words `scrub_text` changes (it makes `Auth` of `Authorization`): `mcp_servers.rs` reads the definition back from it. On macOS run it under a `sandbox-exec` profile that denies the
keychain, `/usr/bin/security` and the real home's agent folders: the program looks for a stored sign-in of a remote server."""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *

DEAD = "http://127.0.0.1:9"
SERVERS = {
    "remote": {"type": "http", "url": DEAD + "/mcp", "headers": {"Authorization": "Bearer sentinel-header", "X-Region": "eu-west", "X-Api-Key": "${PROBE_KEY}"}},
    "events": {"type": "sse", "url": DEAD + "/sse"},
    "query": {"type": "http", "url": DEAD + "/mcp?api_key=sentinel-query&team=a"},
    "signed": {"type": "http", "url": DEAD + "/mcp", "oauth": {"clientId": "client-1", "callbackPort": 3118, "scopes": "read write", "authServerMetadataUrl": "https://auth.example/.well-known/x"}},
    "local": {"type": "stdio", "command": NODE, "args": ["-e", "process.exit(1)", "--flag=a b", "two words", "--api-key", "sentinel-arg"], "env": {"API_TOKEN": "sentinel-env", "LOG_LEVEL": "info", "FROM_ENV": "${PROBE_KEY}"}},
    "bare": {"command": NODE, "args": []},
    "helper": {"type": "http", "url": DEAD + "/mcp", "headersHelper": "/bin/echo {}"},
    "off": {"type": "http", "url": DEAD + "/mcp", "headers": {"X-Region": "eu-west"}},
}

d = fresh("k7")
write_user_servers(d, SERVERS)
R = {"question": "K7: claude mcp get", "claude_version": subprocess.run([BIN, "--version"], capture_output=True, text=True, env=env(d)).stdout.strip(), "servers": {}}
p, secs = run(["mcp", "list"], d)
R["list"] = {"exit": p.returncode, "stdout": p.stdout.replace(NODE, "/usr/bin/node")}
for name in [*SERVERS, "no-such-server"]:
    p, secs = run(["mcp", "get", name], d)
    R["servers"][name] = {"exit": p.returncode, "stdout": p.stdout.replace(NODE, "/usr/bin/node"), "stderr": p.stderr}
save("k07-mcp-get", R)
