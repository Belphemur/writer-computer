#!/usr/bin/env python3
"""Block until a new GitHub issue appears on Belphemur/writer-computer.

Prints one line per new issue and exits 0, which wakes whoever started it in the background; the
lead re-arms it after handling. Baseline = highest issue number already known (default 118).
Usage: python3 writer_issue_watch.py [--baseline N] [--interval 45] [--once] [--state FILE]
It asks GitHub through `gh` every `--interval` seconds until then. The state file ({"baseline": N})
is in the main checkout's git-ignored `.claude/worktrees` unless `--state` says otherwise.
Exit codes: 0 a new issue, 1 none (`--once`), 2 GitHub could not be asked (`--once`, or
MAX_FAILURES times in a row).
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from pathlib import Path

from state import worktrees_dir

REPO = "Belphemur/writer-computer"
STATE = worktrees_dir() / "writer_issue_watch.json"
MAX_FAILURES = 5
DEFAULT_BASELINE = 118
SKIP_AUTHORS = {"app/renovate"}


class Unreadable(Exception):
    """GitHub gave no answer: not the same as "no new issue"."""


def open_issues() -> list[dict]:
    try:
        r = subprocess.run(
            ["gh", "issue", "list", "-R", REPO, "--state", "all", "--limit", "40",
             "--json", "number,title,createdAt,author,url,state"],
            capture_output=True, text=True, timeout=90,
        )
    except (OSError, subprocess.TimeoutExpired) as e:
        raise Unreadable(f"gh could not run: {type(e).__name__}") from e
    if r.returncode != 0:
        raise Unreadable(f"gh issue list failed: {r.stderr.strip()[:200]}")
    try:
        return json.loads(r.stdout)
    except json.JSONDecodeError as e:
        raise Unreadable("gh issue list gave no JSON") from e


def load_baseline(explicit: int | None, state: Path) -> int:
    if explicit is not None:
        return explicit
    if state.exists():
        try:
            return int(json.loads(state.read_text()).get("baseline", DEFAULT_BASELINE))
        except Exception:
            pass
    return DEFAULT_BASELINE


def save_baseline(n: int, state: Path) -> None:
    state.parent.mkdir(parents=True, exist_ok=True)
    state.write_text(json.dumps({"baseline": n}))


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


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--baseline", type=int, default=None)
    ap.add_argument("--interval", type=int, default=45)
    ap.add_argument("--once", action="store_true")
    ap.add_argument("--state", type=Path, default=STATE)
    a = ap.parse_args(argv)
    base = load_baseline(a.baseline, a.state)
    failures = 0
    while True:
        try:
            new = find_new(base)
            failures = 0
        except Unreadable as e:
            print(e, file=sys.stderr)
            failures += 1
            if a.once or failures >= MAX_FAILURES:
                return 2
            time.sleep(max(10, a.interval))
            continue
        if new:
            for i in new:
                print(f"NEW ISSUE #{i['number']} [{i['state']}] created {i['createdAt']} by {(i.get('author') or {}).get('login')}: {i['title']}")
                print(f"  url: {i['url']}")
            save_baseline(max(i["number"] for i in new), a.state)
            return 0
        if a.once:
            print(f"no new issue (baseline {base})")
            return 1
        time.sleep(max(10, a.interval))


if __name__ == "__main__":
    raise SystemExit(main())
