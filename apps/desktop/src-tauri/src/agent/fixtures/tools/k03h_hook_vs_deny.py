"""K3h (ADR 2026-12-15): does the tool hook's `allow` override a person's deny rule for a Writer tool, where base's
argv allow did not? Standard library only, run with `python3 -I`; the safety rules of `k_common` apply (a fresh folder
under K_WORK, HOME and CLAUDE_CONFIG_DIR inside it, a dummy key, the local fake model).

For `manual` and `auto`, the model calls `mcp__writer__search` once with `--disallowedTools mcp__writer__search` (the
person's deny, as Writer passes the setting), under the two launches of K3g (`argv`: base's allow entries, no tool
hook; `hook`: no entry, the hook answering `allow`). Every question is answered deny. Recorded: questions, whether the
call reached the server, and the text the model got. Then the same with the person's `ask` rule instead
(`permissions.ask: ["mcp__writer__search"]` in the temp config dir's `settings.json`): asked, or allowed by the hook?

Results: `k-k03h-hook-vs-deny.json` (scrubbed). Nothing here changes Writer."""
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403
import k03e_asked_not_allowed as k3e
import k03g_hook_vs_argv as k3g


def run(name, mode, hook, rule="deny"):
    d = fresh("k3h-" + name)  # noqa: F405
    rec = os.path.join(d["root"], "fm.jsonl")
    srv, port = fake_model.start(rec, reply="done", keep_body=True, steps=[{"calls": [["mcp__writer__search", {}]]}])  # noqa: F405
    if rule == "ask":
        json.dump({"permissions": {"ask": ["mcp__writer__search"]}}, open(os.path.join(d["cfg"], "settings.json"), "w"))
        extra = () if hook else k3g.ALLOW_SET
    else:
        extra = ("--disallowedTools", "mcp__writer__search") if hook else (*k3g.ALLOW_SET, "--disallowedTools", "mcp__writer__search")
    try:
        h = k3g.Launch(d, port, mode, extra, "deny", 0.0, 1, "ours", hook=hook)
        h.start("go")
    finally:
        srv.shutdown()
    out = k3e.facts(h, rec)
    out["hooks"] = h.hooks
    return {k: out[k] for k in ("questions", "writer_side_calls", "answered_by", "hooks")}


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    out = {"question": "K3h: the tool hook's allow against a person's deny or ask rule", "claude_version": version, "rows": {}}
    for rule in ("deny", "ask"):
        for mode in ("manual", "auto"):
            for launch in ("argv", "hook"):
                key = f"{rule}/{mode}/{launch}"
                out["rows"][key] = run(key.replace("/", "-"), mode, launch == "hook", rule)
                print(key, "->", json.dumps(out["rows"][key])[:400], flush=True)
    save("k03h-hook-vs-deny", out)  # noqa: F405


if __name__ == "__main__":
    main()
