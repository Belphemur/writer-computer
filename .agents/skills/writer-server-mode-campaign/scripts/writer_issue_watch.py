#!/usr/bin/env python3
"""Block until a new GitHub issue appears on Belphemur/writer-computer.

Prints one line per new issue and exits 0 so the Hermes background notify fires; the lead
re-arms it after handling. Baseline = highest issue number already known (default 118).
Usage: python3 writer_issue_watch.py [--baseline N] [--interval 45] [--once]
State file: ~/.hermes/cache/scratch/writer_issue_watch.json ({"baseline": N}).
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from pathlib import Path

REPO = "Belphemur/writer-computer"
STATE = Path.home() / ".hermes" / "cache" / "scratch" / "writer_issue_watch.json"
DEFAULT_BASELINE = 118
SKIP_AUTHORS = {"app/renovate"}


def open_issues() -> list[dict]:
    r = subprocess.run(
        ["gh", "issue", "list", "-R", REPO, "--state", "all", "--limit", "40",
         "--json", "number,title,createdAt,author,url,state"],
        capture_output=True, text=True, timeout=90,
    )
    if r.returncode != 0:
        print(f"gh issue list failed: {r.stderr.strip()[:200]}", file=sys.stderr)
        return []
    try:
        return json.loads(r.stdout or "[]")
    except json.JSONDecodeError:
        return []


def load_baseline(explicit: int | None) -> int:
    if explicit is not None:
        return explicit
    if STATE.exists():
        try:
            return int(json.loads(STATE.read_text()).get("baseline", DEFAULT_BASELINE))
        except Exception:
            pass
    return DEFAULT_BASELINE


def save_baseline(n: int) -> None:
    STATE.parent.mkdir(parents=True, exist_ok=True)
    STATE.write_text(json.dumps({"baseline": n}))


def find_new(baseline: int) -> list[dict]:
    out = []
    for i in open_issues():
        if i["number"] <= baseline:
            continue
        author = (i.get("author") or {}).get("login") or ""
        if author in SKIP_AUTHORS:
            continue
        out.append(i)
    out.sort(key=lambda x: x["number"])
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--baseline", type=int, default=None)
    ap.add_argument("--interval", type=int, default=45)
    ap.add_argument("--once", action="store_true")
    a = ap.parse_args()
    base = load_baseline(a.baseline)
    while True:
        new = find_new(base)
        if new:
            for i in new:
                print(f"NEW ISSUE #{i['number']} [{i['state']}] created {i['createdAt']} by {(i.get('author') or {}).get('login')}: {i['title']}")
                print(f"  url: {i['url']}")
            save_baseline(max(i["number"] for i in new))
            return 0
        if a.once:
            print(f"no new issue (baseline {base})")
            return 1
        time.sleep(max(10, a.interval))


if __name__ == "__main__":
    raise SystemExit(main())
