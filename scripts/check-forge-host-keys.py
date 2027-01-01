#!/usr/bin/env python3
"""Compares the SSH host keys Writer knows of the public forges with what the forges publish today.

Part of the release checklist (.agents/skills/writer-release/SKILL.md). It reads the pages named in
apps/desktop/src-tauri/src/git/forge_hosts.json, changes nothing, and exits 1 when something differs
or a page could not be read. A difference is for a person to look at: never copy a key from here into
the file without reading the forge's own page.

usage: python3 scripts/check-forge-host-keys.py
"""

import json
import re
import sys
import urllib.request
from pathlib import Path

FORGES = Path(__file__).resolve().parent.parent / "apps/desktop/src-tauri/src/git/forge_hosts.json"
FINGERPRINT = re.compile(r"SHA256:[A-Za-z0-9+/]{43}(?![A-Za-z0-9+/])")
MAX_BYTES = 4 * 1024 * 1024


def read(url: str) -> str:
    request = urllib.request.Request(url, headers={"User-Agent": "host-key-check"})
    with urllib.request.urlopen(request, timeout=30) as answer:
        return answer.read(MAX_BYTES).decode("utf-8", "replace")


def published(entry: dict) -> set[str]:
    """What the forge says: its API's list where it has one, else every fingerprint on its page."""
    if "live" in entry:
        keys = json.loads(read(entry["live"]))["ssh_key_fingerprints"]

        return {"SHA256:" + key.removeprefix("SHA256:") for key in keys.values()}
    return set(FINGERPRINT.findall(read(entry["source"])))


def main() -> int:
    differs = False
    for forge in json.loads(FORGES.read_text("utf-8"))["forges"]:
        entry = forge.get("published")
        if entry is None:
            continue
        site = forge["site"]
        try:
            theirs = published(entry)
        except (OSError, ValueError, KeyError, AttributeError) as error:
            print(f"{site}: could not be read ({type(error).__name__}): {entry['source']}")
            differs = True
            continue
        ours = set(entry["fingerprints"])
        gone, new = sorted(ours - theirs), sorted(theirs - ours)
        if not gone and not new:
            print(f"{site}: the same {len(ours)} keys")
            continue
        differs = True
        print(f"{site}: differs, read {entry['source']}")
        for key in gone:
            print(f"  not published any more: {key}")
        for key in new:
            print(f"  not in Writer: {key}")
    return int(differs)


if __name__ == "__main__":
    sys.exit(main())
