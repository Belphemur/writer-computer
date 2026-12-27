#!/usr/bin/env python3
"""Deterministic, stdlib-only editor for the server-mode campaign state file.

The state file (`.claude/worktrees/server-mode-state.md` in the main checkout) is the single durable
record of the writer-computer server-mode campaign. Every edit is a pure function of the file
content plus the arguments given on the command line: no clock is read, no environment except the
explicit `WC_STATE_TIME` fallback, no randomness, atomic write (temp file + os.replace), and an
unchanged result never rewrites the file.

Subcommands
    show                         print the parsed state as JSON (read-only)
    check                        validate the invariants; exit 1 with reasons when broken
    set-updated --time STAMP     rewrite the `Last updated:` line (STAMP required, e.g. "2026-12-24 16:49 EST")
    set-row PHASE ...            rewrite individual cells of a phase-board row
    add-row PHASE --phase TEXT [--status TEXT] [--job TEXT] [--head TEXT] [--verdict TEXT]
                                 append a board row (issue-fix rounds live here as extra rows); refuses duplicates
    append-verified LINE|--from F  append one `- ...` bullet to `## Verified so far` (idempotent)
    set-next-action --from F|-   replace the body of `## Next action`

Usage from anywhere:
    python3 scripts/state.py show
    python3 scripts/state.py --state /path/to/server-mode-state.md check
    python3 scripts/state.py set-updated --time "2026-12-24 16:49 EST"
    python3 scripts/state.py set-row 5 --status '**fixing** — ...' --head '`e2ff951d` (pushed) · local `cc833474`'
    python3 scripts/state.py add-row 9 --phase 'Owner issue #120 fix round' --status '**fixing** — ...' --job '`-issue120` (running)' --head '`e384...` (pushed)' --verdict 'issue #120: 47 findings'
    python3 scripts/state.py append-verified --from /tmp/bullet.txt
    python3 scripts/state.py set-next-action --from /tmp/next.md
    python3 -m unittest discover -s scripts -p 'test_state.py'      # the test suite

Tests: `test_state.py` beside this file (`python3 -m unittest discover -s scripts -p 'test_state.py'`).
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import tempfile
from pathlib import Path


def worktrees_dir() -> Path:
    """`.claude/worktrees` (git-ignored) of the main checkout this script is in, or in a worktree of."""
    for parent in Path(__file__).resolve().parents:
        if (parent / ".git").is_dir():  # a worktree has a file there
            return parent / ".claude" / "worktrees"
    return Path.cwd()


DEFAULT_STATE = worktrees_dir() / "server-mode-state.md"

UPDATED_RE = re.compile(r"^Last updated: ", re.M)
UPDATED_SUFFIX = " (check `date` — edit this line whenever you touch the file)."
BOARD_HEADER = "## Phase board"
VERIFIED_HEADER = "## Verified so far"
NEXT_HEADER = "## Next action"
BOARD_COLUMNS = ("phase", "status", "job", "head", "verdict")  # column 0 is the row number
ALLOWED_STATUS = {"pending", "implementing", "in review", "fixing", "done"}


class StateError(Exception):
    """A refused edit or an unreadable file; the message says what and where."""


# ----- cell helpers -------------------------------------------------------------------------

def _split_row(line: str) -> list[str]:
    """Split a markdown table row on unescaped `|`, dropping the leading/trailing empties."""
    parts: list[str] = []
    buf = ""
    i = 0
    while i < len(line):
        ch = line[i]
        if ch == "\\" and i + 1 < len(line) and line[i + 1] == "|":
            buf += "\\|"
            i += 2
            continue
        if ch == "|":
            parts.append(buf)
            buf = ""
        else:
            buf += ch
        i += 1
    parts.append(buf)
    if parts and parts[0] == "":
        parts = parts[1:]
    if parts and parts[-1] == "":
        parts = parts[:-1]
    return parts


def _escape_cell(text: str) -> str:
    one_line = " ".join(text.replace("\r", "").split())
    return one_line.replace("|", "\\|")


def _unescape_cell(text: str) -> str:
    return text.replace("\\|", "|")


def _is_separator(cells: list[str]) -> bool:
    return all(re.fullmatch(r"\s*:?-{2,}:?\s*", c) for c in cells) and bool(cells)


def status_tag(status_cell: str) -> str:
    """The status word of a Status cell: the bold tag when present, else the first word."""
    plain = _unescape_cell(status_cell).strip()
    m = re.match(r"^\*\*(.+?)\*\*", plain)
    tag = m.group(1) if m else (plain.split()[0] if plain.split() else "")
    return tag.strip().rstrip(".,:;").lower()


def _section_span(lines: list[str], header: str) -> tuple[int, int]:
    """(start, end) line indexes of a `## ` section: header line included, end exclusive."""
    start = None
    for i, line in enumerate(lines):
        if line.rstrip() == header:
            start = i
            break
    if start is None:
        raise StateError(f"section {header!r} not found")
    end = len(lines)
    for i in range(start + 1, len(lines)):
        if lines[i].startswith("## "):
            end = i
            break
    return start, end


# ----- parsing ------------------------------------------------------------------------------

def parse(text: str) -> dict:
    lines = text.split("\n")
    updated = ""
    for line in lines:
        if line.startswith("Last updated: "):
            rest = line[len("Last updated: "):]
            updated = rest.split(" (", 1)[0]
            break
    rows = []
    bs, be = _section_span(lines, BOARD_HEADER)
    for i in range(bs + 1, be):
        line = lines[i]
        if not line.startswith("|"):
            continue
        cells = _split_row(line)
        if not cells or _is_separator(cells):
            continue
        first = _unescape_cell(cells[0]).strip()
        if not first.isdigit():
            continue  # the header row
        if len(cells) != len(BOARD_COLUMNS) + 1:
            continue
        row = {"line": i, "number": int(first)}
        for name, cell in zip(BOARD_COLUMNS, cells[1:]):
            row[name] = _unescape_cell(cell).strip()
        row["status_tag"] = status_tag(cells[2])
        rows.append(row)
    vs, ve = _section_span(lines, VERIFIED_HEADER)
    verified = [l for l in lines[vs + 1:ve] if l.startswith("- ")]
    ns, ne = _section_span(lines, NEXT_HEADER)
    next_action = [l for l in lines[ns + 1:ne]]
    return {
        "updated": updated,
        "rows": rows,
        "verified_bullets": len(verified),
        "next_action_lines": len([l for l in next_action if l.strip()]),
    }


# ----- edits --------------------------------------------------------------------------------

def set_updated(text: str, stamp: str) -> str:
    stamp = stamp.strip()
    if not stamp:
        raise StateError("an explicit timestamp is required (--time or WC_STATE_TIME)")
    if "\n" in stamp:
        raise StateError("the timestamp must be a single line")
    lines = text.split("\n")
    hits = [i for i, l in enumerate(lines) if l.startswith("Last updated: ")]
    if len(hits) != 1:
        raise StateError(f"expected exactly one 'Last updated:' line, found {len(hits)}")
    lines[hits[0]] = f"Last updated: {stamp}{UPDATED_SUFFIX}"
    return "\n".join(lines)


def set_row(text: str, number: int, **cells: str | None) -> str:
    lines = text.split("\n")
    bs, be = _section_span(lines, BOARD_HEADER)
    for i in range(bs + 1, be):
        line = lines[i]
        if not line.startswith("|"):
            continue
        parts = _split_row(line)
        if len(parts) != len(BOARD_COLUMNS) + 1 or not _unescape_cell(parts[0]).strip().isdigit():
            continue
        if int(_unescape_cell(parts[0]).strip()) != number:
            continue
        for idx, name in enumerate(BOARD_COLUMNS, start=1):
            value = cells.get(name)
            if value is None:
                continue
            if name == "status":
                tag = status_tag(value)
                if tag not in ALLOWED_STATUS:
                    raise StateError(
                        f"status must start with one of {sorted(ALLOWED_STATUS)} as **tag** or word; got {tag!r}"
                    )
            parts[idx] = f" {_escape_cell(value)} "
        lines[i] = "|" + "|".join(parts) + "|"
        return "\n".join(lines)
    raise StateError(f"phase row {number} not found in {BOARD_HEADER}")


def add_row(text: str, number: int, phase: str, status: str = "pending", job: str = "—",
            head: str = "—", verdict: str = "—") -> str:
    """Append a board row for `number` (issue-fix rounds live here after phase rows 1..8).

    Deterministic and safe on re-run: a row whose number already exists is left untouched and the
    text is returned unchanged (the caller reports `unchanged`).  The phase cell must be non-empty.
    """
    phase_clean = " ".join(str(phase).replace("\r", "").split())
    if not phase_clean:
        raise StateError("add-row needs a non-empty --phase")
    tag = status_tag(status)
    if tag not in ALLOWED_STATUS:
        raise StateError(
            f"status must start with one of {sorted(ALLOWED_STATUS)} as **tag** or word; got {tag!r}"
        )
    lines = text.split("\n")
    bs, be = _section_span(lines, BOARD_HEADER)
    for i in range(bs + 1, be):
        line = lines[i]
        if line.startswith("|"):
            cells = _split_row(line)
            if len(cells) == len(BOARD_COLUMNS) + 1 and _unescape_cell(cells[0]).strip() == str(number):
                return text  # idempotent: this board row already exists
    # last table line inside the board section (skip the blank lines that follow it)
    last = None
    for i in range(bs + 1, be):
        if lines[i].startswith("|"):
            last = i
    if last is None:
        raise StateError(f"no table found in {BOARD_HEADER}")
    cells = [str(number), phase_clean, status, job, head, verdict]
    row = "| " + " | ".join(_escape_cell(c) for c in cells) + " |"
    lines.insert(last + 1, row)
    return "\n".join(lines)


def append_verified(text: str, bullet: str) -> str:
    bullet = bullet.strip("\n").replace("\r", "")
    if not bullet.strip():
        raise StateError("an empty bullet is refused")
    bullet = bullet.strip()
    if not bullet.startswith("- "):
        bullet = "- " + bullet
    if "\n" in bullet:
        bullet = " ".join(part.strip() for part in bullet.split("\n") if part.strip())
    lines = text.split("\n")
    vs, ve = _section_span(lines, VERIFIED_HEADER)
    if any(l.strip() == bullet.strip() for l in lines[vs + 1:ve]):
        return text  # idempotent: the exact bullet is already there
    # trim trailing blank lines of the section, then add the bullet + one blank line
    insert_at = ve
    while insert_at - 1 > vs and lines[insert_at - 1].strip() == "":
        insert_at -= 1
    tail = lines[insert_at:ve]
    new_lines = lines[:insert_at] + [bullet, ""] + tail + lines[ve:]
    return "\n".join(new_lines)


def set_next_action(text: str, body: str) -> str:
    body = body.replace("\r\n", "\n").strip("\n")
    if not body.strip():
        raise StateError("the next-action body must not be empty")
    lines = text.split("\n")
    ns, ne = _section_span(lines, NEXT_HEADER)
    tail = [""] if ne < len(lines) else []  # keep one blank line before the next section
    new_lines = lines[:ns + 1] + [""] + body.split("\n") + tail + lines[ne:]
    return "\n".join(new_lines)


# ----- validation ---------------------------------------------------------------------------

def check(text: str) -> list[str]:
    problems: list[str] = []
    lines = text.split("\n")
    hits = [i for i, l in enumerate(lines) if l.startswith("Last updated: ")]
    if len(hits) != 1:
        problems.append(f"expected exactly one 'Last updated:' line, found {len(hits)}")
    elif not re.match(r"^Last updated: \d{4}-\d{2}-\d{2} \d{2}:\d{2} \S+", lines[hits[0]]):
        problems.append(f"Last updated line is not a timestamp: {lines[hits[0]]!r}")
    try:
        bs, be = _section_span(lines, BOARD_HEADER)
    except StateError as e:
        problems.append(str(e))
        return problems
    seen: list[int] = []
    for i in range(bs + 1, be):
        line = lines[i]
        if not line.startswith("|"):
            continue
        cells = _split_row(line)
        if _is_separator(cells):
            continue
        first = _unescape_cell(cells[0]).strip()
        if not first.isdigit():
            continue
        seen.append(int(first))
        if len(cells) != len(BOARD_COLUMNS) + 1:
            problems.append(f"line {i + 1}: phase row has {len(cells)} cells, expected {len(BOARD_COLUMNS) + 1}")
            continue
        tag = status_tag(cells[2])
        if tag not in ALLOWED_STATUS:
            problems.append(f"line {i + 1}: unknown status tag {tag!r}")
    if not seen:
        problems.append("no phase rows found")
    if seen != sorted(seen) or len(seen) != len(set(seen)):
        problems.append(f"phase rows out of order or duplicated: {seen}")
    for header in (VERIFIED_HEADER, NEXT_HEADER):
        try:
            _section_span(lines, header)
        except StateError as e:
            problems.append(str(e))
    return problems


# ----- io -----------------------------------------------------------------------------------

def read_state(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except OSError as e:
        raise StateError(f"cannot read state file {path}: {e}") from e


def write_state(path: Path, new_text: str, old_text: str) -> bool:
    """Atomic write; returns False (and writes nothing) when the content is unchanged."""
    if new_text == old_text:
        return False
    fd, tmp = tempfile.mkstemp(prefix=path.name + ".", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(new_text)
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise
    return True


# ----- cli ----------------------------------------------------------------------------------

def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    p.add_argument("--state", default=str(DEFAULT_STATE), help=f"state file (default {DEFAULT_STATE})")
    sub = p.add_subparsers(dest="cmd", required=True)

    sub.add_parser("show", help="print the parsed state as JSON")
    sub.add_parser("check", help="validate the invariants; exit 1 when broken")

    up = sub.add_parser("set-updated", help="rewrite the Last updated line")
    up.add_argument("--time", help="timestamp, e.g. '2026-12-24 16:49 EST' (else $WC_STATE_TIME)")

    row = sub.add_parser("set-row", help="rewrite cells of a phase row")
    row.add_argument("phase", type=int)
    row.add_argument("--status")
    row.add_argument("--job")
    row.add_argument("--head")
    row.add_argument("--verdict")

    ar = sub.add_parser("add-row", help="append a board row (issue-fix rounds); idempotent on the row number")
    ar.add_argument("phase_number", type=int, metavar="NUMBER")
    ar.add_argument("--phase", required=True, help="Phase cell text (e.g. 'Owner issue #120 fix round')")
    ar.add_argument("--status", help="Status cell; must start with an allowed tag (default **pending**)")
    ar.add_argument("--job")
    ar.add_argument("--head")
    ar.add_argument("--verdict")

    av = sub.add_parser("append-verified", help="append a bullet to the Verified section (idempotent)")
    av.add_argument("text", nargs="?")
    av.add_argument("--from", dest="src", help="read the bullet from a file, or '-' for stdin")

    na = sub.add_parser("set-next-action", help="replace the Next action body")
    na.add_argument("--from", dest="src", required=True, help="file with the numbered list, or '-' for stdin")
    return p


def _read_body(src: str) -> str:
    if src == "-":
        return sys.stdin.read()
    return Path(src).read_text(encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    path = Path(args.state).expanduser()
    try:
        if args.cmd in ("set-updated", "set-row", "add-row", "append-verified", "set-next-action", "check", "show"):
            old = read_state(path)
        if args.cmd == "show":
            print(json.dumps(parse(old), indent=2, ensure_ascii=False, sort_keys=True))
            return 0
        if args.cmd == "check":
            problems = check(old)
            if problems:
                for p in problems:
                    print(f"FAIL: {p}", file=sys.stderr)
                return 1
            print(f"OK: {path}")
            return 0
        if args.cmd == "set-updated":
            stamp = args.time if args.time is not None else os.environ.get("WC_STATE_TIME", "")
            new = set_updated(old, stamp)
        elif args.cmd == "set-row":
            if all(v is None for v in (args.status, args.job, args.head, args.verdict)):
                raise StateError("set-row needs at least one of --status/--job/--head/--verdict")
            new = set_row(old, args.phase, status=args.status, job=args.job, head=args.head, verdict=args.verdict)
        elif args.cmd == "add-row":
            new = add_row(
                old,
                args.phase_number,
                args.phase,
                status=args.status if args.status is not None else "pending",
                job=args.job if args.job is not None else "—",
                head=args.head if args.head is not None else "—",
                verdict=args.verdict if args.verdict is not None else "—",
            )
        elif args.cmd == "append-verified":
            if args.src:
                bullet = _read_body(args.src)
            elif args.text is not None:
                bullet = args.text
            else:
                raise StateError("append-verified needs TEXT or --from FILE")
            new = append_verified(old, bullet)
        elif args.cmd == "set-next-action":
            new = set_next_action(old, _read_body(args.src))
        else:
            raise StateError(f"unknown command {args.cmd}")
        changed = write_state(path, new, old)
        print(("updated" if changed else "unchanged") + f": {path}")
        return 0
    except StateError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    except OSError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
