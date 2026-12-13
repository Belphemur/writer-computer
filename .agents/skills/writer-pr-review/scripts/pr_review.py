#!/usr/bin/env python3
"""Read and answer the review threads of a GitHub pull request through `gh`.

Subcommands:
  threads <pr> [--all] [--full]   list review threads (unresolved by default) and the
                                  top-level reviews and comments, as readable text
  reply <thread-id> <body-file>   answer a review thread (body from a file, `-` for stdin)
  resolve <thread-id>             mark a review thread resolved
  comment <pr> <body-file>        post one top-level comment on the pull request
  trigger <pr>                    ask CodeRabbit to review (it skips repos under 10 stars)
  wait <pr> [--bot] [--after N]   block until the bot's next review lands
  merge <pr> [--validated-locally] [--admin]   squash-merge a clean PR

The repository defaults to Belphemur/writer-computer; pass --repo owner/name to change it.
Only `gh` talks to GitHub (its own auth); this script never reads a token.
"""

from __future__ import annotations

import argparse
import html
import json
import re
import subprocess
import sys

DEFAULT_REPO = "Belphemur/writer-computer"
PREVIEW = 1200

THREADS_QUERY = """
query($owner: String!, $name: String!, $pr: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $pr) {
      title state url headRefName
      reviewThreads(first: 50, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id isResolved isOutdated path line originalLine
          comments(first: 50) {
            pageInfo { hasNextPage endCursor }
            nodes { author { login } body createdAt url }
          }
        }
      }
    }
  }
}
"""

REPLY = """
mutation($id: ID!, $body: String!) {
  addPullRequestReviewThreadReply(input: {pullRequestReviewThreadId: $id, body: $body}) {
    comment { url }
  }
}
"""

# reviews and top-level comments paginate on their own cursors, like the threads
REVIEWS_QUERY = """
query($owner: String!, $name: String!, $pr: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $pr) {
      reviews(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { author { login } state body }
      }
    }
  }
}
"""

COMMENTS_QUERY = """
query($owner: String!, $name: String!, $pr: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $pr) {
      comments(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { author { login } body url }
      }
    }
  }
}
"""

THREAD_COMMENTS_QUERY = """
query($id: ID!, $after: String) {
  node(id: $id) {
    ... on PullRequestReviewThread {
      comments(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { author { login } body createdAt url }
      }
    }
  }
}
"""

RESOLVE = """
mutation($id: ID!) {
  resolveReviewThread(input: {threadId: $id}) { thread { id isResolved } }
}
"""


def gh_graphql(query: str, **variables: object) -> dict:
    args = ["gh", "api", "graphql", "-f", f"query={query}"]
    for key, value in variables.items():
        if value is None:
            continue
        # -F types numbers; -f keeps strings as strings (a body that looks like a number stays text).
        flag = "-F" if isinstance(value, int) else "-f"
        args += [flag, f"{key}={value}"]
    done = subprocess.run(args, capture_output=True, text=True)
    if done.returncode != 0:
        sys.exit(f"gh api graphql failed: {done.stderr.strip()}")
    data = json.loads(done.stdout)
    if data.get("errors"):
        sys.exit(f"GraphQL errors: {json.dumps(data['errors'], indent=2)}")
    return data["data"]


def readable(body: str, full: bool) -> str:
    """Bot reviews (Qodo, CodeRabbit) are HTML soup: keep the words, drop the markup."""
    text = re.sub(r"<!--.*?-->", "", body, flags=re.S)
    text = re.sub(r"<img[^>]*alt=\"([^\"]*)\"[^>]*>", r"[\1]", text)
    text = re.sub(r"<br\s*/?>|</p>|</pre>|</summary>|</li>|</h\d>", "\n", text)
    text = re.sub(r"<[^>]+>", "", text)
    text = html.unescape(text)
    text = re.sub(r"[ \t]+\n", "\n", text)
    text = re.sub(r"\n{3,}", "\n\n", text).strip()
    if not full and len(text) > PREVIEW:
        text = text[:PREVIEW].rstrip() + f"\n… ({len(text) - PREVIEW} more chars, --full to see)"
    return text


def indent(text: str, by: str = "    ") -> str:
    return "\n".join(by + line if line else line for line in text.splitlines())


def split_repo(repo: str) -> tuple[str, str]:
    owner, _, name = repo.partition("/")
    if not owner or not name:
        sys.exit(f"--repo must be owner/name, got {repo!r}")
    return owner, name


def cmd_threads(args: argparse.Namespace) -> None:
    owner, name = split_repo(args.repo)
    threads: list[dict] = []
    after = None
    pr = None
    while True:
        data = gh_graphql(THREADS_QUERY, owner=owner, name=name, pr=args.pr, after=after)
        pr = data["repository"]["pullRequest"]
        if pr is None:
            sys.exit(f"No pull request #{args.pr} in {args.repo}")
        page = pr["reviewThreads"]
        threads += page["nodes"]
        if not page["pageInfo"]["hasNextPage"]:
            break
        after = page["pageInfo"]["endCursor"]

    # a thread's replies paginate too: fetch past the first page instead of dropping them
    for t in threads:
        page = t["comments"]
        while page["pageInfo"]["hasNextPage"]:
            page = gh_graphql(
                THREAD_COMMENTS_QUERY, id=t["id"], after=page["pageInfo"]["endCursor"]
            )["node"]["comments"]
            t["comments"]["nodes"] += page["nodes"]

    shown = [t for t in threads if args.all or not t["isResolved"]]
    print(f"#{args.pr} {pr['title']} [{pr['state']}] {pr['url']} (branch {pr['headRefName']})")
    print(f"Review threads: {len(threads)} total, {sum(not t['isResolved'] for t in threads)} unresolved\n")
    for t in shown:
        flags = [f for f, on in (("resolved", t["isResolved"]), ("outdated", t["isOutdated"])) if on]
        line = t["line"] or t["originalLine"]
        print(f"== THREAD {t['id']}  {t['path']}:{line}" + (f"  ({', '.join(flags)})" if flags else ""))
        for c in t["comments"]["nodes"]:
            who = (c["author"] or {}).get("login", "ghost")
            print(f"  -- {who} {c['createdAt']} {c['url']}")
            print(indent(readable(c["body"], args.full)))
        print()

    def fetch_all(query: str, field: str) -> list[dict]:
        nodes: list[dict] = []
        after = None
        while True:
            page = gh_graphql(query, owner=owner, name=name, pr=args.pr, after=after)[
                "repository"
            ]["pullRequest"][field]
            nodes += page["nodes"]
            if not page["pageInfo"]["hasNextPage"]:
                return nodes
            after = page["pageInfo"]["endCursor"]

    reviews = [r for r in fetch_all(REVIEWS_QUERY, "reviews") if r["body"].strip()]
    comments = [c for c in fetch_all(COMMENTS_QUERY, "comments") if c["body"].strip()]
    if reviews or comments:
        print("== TOP-LEVEL (no thread to resolve; answer with `comment` only when it asks something)")
    for r in reviews:
        who = (r["author"] or {}).get("login", "ghost")
        print(f"  -- review by {who} [{r['state']}]")
        print(indent(readable(r["body"], args.full)))
    for c in comments:
        who = (c["author"] or {}).get("login", "ghost")
        print(f"  -- comment by {who} {c['url']}")
        print(indent(readable(c["body"], args.full)))


def read_body(path: str) -> str:
    body = sys.stdin.read() if path == "-" else open(path, encoding="utf-8").read()
    if not body.strip():
        sys.exit("Refusing to post an empty body")
    return body


def cmd_reply(args: argparse.Namespace) -> None:
    data = gh_graphql(REPLY, id=args.thread, body=read_body(args.body_file))
    print(data["addPullRequestReviewThreadReply"]["comment"]["url"])


def cmd_resolve(args: argparse.Namespace) -> None:
    thread = gh_graphql(RESOLVE, id=args.thread)["resolveReviewThread"]["thread"]
    print(f"{thread['id']} resolved={thread['isResolved']}")


def cmd_comment(args: argparse.Namespace) -> None:
    body = read_body(args.body_file)
    done = subprocess.run(
        ["gh", "pr", "comment", str(args.pr), "-R", args.repo, "--body-file", "-"],
        input=body, capture_output=True, text=True,
    )
    if done.returncode != 0:
        sys.exit(f"gh pr comment failed: {done.stderr.strip()}")
    print(done.stdout.strip())


def unresolved_threads(repo: str, pr: int) -> list[dict]:
    owner, name = split_repo(repo)
    threads, after = [], None
    while True:
        page = gh_graphql(THREADS_QUERY, owner=owner, name=name, pr=pr, after=after)[
            "repository"
        ]["pullRequest"]["reviewThreads"]
        threads += page["nodes"]
        if not page["pageInfo"]["hasNextPage"]:
            return [t for t in threads if not t["isResolved"]]
        after = page["pageInfo"]["endCursor"]


def cmd_merge(args: argparse.Namespace) -> None:
    """Squash-merge only a clean PR: every thread resolved, every check passed or skipped."""
    open_threads = unresolved_threads(args.repo, args.pr)
    if open_threads:
        sys.exit("Refusing to merge, unresolved threads:\n" + "\n".join(
            f"  {t['id']} {t['path']}:{t['line'] or t['originalLine']}" for t in open_threads))
    done = subprocess.run(
        ["gh", "pr", "checks", str(args.pr), "-R", args.repo, "--json", "name,bucket"],
        capture_output=True, text=True,
    )
    if done.returncode not in (0, 8):  # 8: some checks pending
        sys.exit(f"gh pr checks failed: {done.stderr.strip()}")
    # With --validated-locally the lead ran the full suite on the PR head: pending checks may still
    # be running, but a check that already failed always blocks.
    allowed = ("pass", "skipping", "pending") if args.validated_locally else ("pass", "skipping")
    blocking = [c for c in json.loads(done.stdout or "[]") if c["bucket"] not in allowed]
    if blocking and not args.admin:
        sys.exit("Refusing to merge, checks not green:\n" + "\n".join(
            f"  {c['bucket']}: {c['name']}" for c in blocking))
    view = subprocess.run(
        ["gh", "pr", "view", str(args.pr), "-R", args.repo, "--json", "title,number,state,headRefOid"],
        capture_output=True, text=True, check=True,
    )
    pr = json.loads(view.stdout)
    if pr["state"] != "OPEN":
        sys.exit(f"PR #{args.pr} is {pr['state']}, nothing to merge")
    # the checks above are for this head: a push landing after them must not ride along, so
    # the head is read again immediately before merging and a change aborts (re-run then)
    head = subprocess.run(
        ["gh", "pr", "view", str(args.pr), "-R", args.repo, "--json", "headRefOid"],
        capture_output=True, text=True, check=True,
    )
    current = json.loads(head.stdout)["headRefOid"]
    if current != pr["headRefOid"]:
        sys.exit(
            f"PR #{args.pr} head moved ({pr['headRefOid']} -> {current}) after the checks: "
            "re-run merge so the new head is checked"
        )
    command = ["gh", "pr", "merge", str(args.pr), "-R", args.repo, "--squash",
               "--subject", f"{pr['title']} (#{pr['number']})"]
    # Branch protection requires the checks: with local validation, auto-merge lets GitHub squash
    # it the moment they pass instead of the agent waiting; `--admin` only on the maintainer's word.
    if args.admin:
        command.append("--admin")  # only on the maintainer's explicit request
    elif args.validated_locally:
        command.append("--auto")
    merged = subprocess.run(command, capture_output=True, text=True)
    if merged.returncode != 0:
        sys.exit(f"gh pr merge failed: {merged.stderr.strip()}")
    state = subprocess.run(
        ["gh", "pr", "view", str(args.pr), "-R", args.repo, "--json", "state,autoMergeRequest"],
        capture_output=True, text=True, check=True,
    )
    after = json.loads(state.stdout)
    if after["state"] == "MERGED":
        print(f"PR #{args.pr} squash-merged")
    elif after.get("autoMergeRequest"):
        print(f"PR #{args.pr}: auto-merge (squash) armed, GitHub merges it when the required checks pass")
    else:
        sys.exit(f"PR #{args.pr} is {after['state']} and no auto-merge is armed: {merged.stdout.strip()}")


BOTS = {"coderabbit": "coderabbitai", "qodo": "qodo-code-review"}


def bot_activity(repo: str, pr: int, login: str) -> tuple[int, str | None]:
    """How many reviews the bot has submitted on the PR, and the time of its latest one."""
    done = subprocess.run(
        ["gh", "pr", "view", str(pr), "-R", repo, "--json", "reviews,headRefOid"],
        capture_output=True, text=True, check=True,
    )
    data = json.loads(done.stdout)
    mine = [r for r in data["reviews"] if (r.get("author") or {}).get("login") == login]
    return len(mine), (mine[-1].get("submittedAt") if mine else None)


def bot_limit_notice(repo: str, pr: int, login: str) -> str | None:
    """The bot's own "limit reached" line, when its latest PR comment says no review is coming."""
    done = subprocess.run(
        ["gh", "pr", "view", str(pr), "-R", repo, "--json", "comments"],
        capture_output=True, text=True, check=True,
    )
    mine = [c for c in json.loads(done.stdout)["comments"] if (c.get("author") or {}).get("login") == login]
    if not mine:
        return None
    text = readable(mine[-1]["body"], full=True)
    if not re.search(r"review limit reached|rate limit", text, re.I):
        return None
    when = re.search(r"next included review available in [^.\n]*", text, re.I)
    return when.group(0) if when else "review limit reached"


def cmd_trigger(args: argparse.Namespace) -> None:
    """Ask CodeRabbit for a review. The repo has fewer than 10 stars, so it never reviews on its own."""
    done = subprocess.run(
        ["gh", "pr", "comment", str(args.pr), "-R", args.repo, "--body", "@coderabbitai review"],
        capture_output=True, text=True,
    )
    if done.returncode != 0:
        sys.exit(f"gh pr comment failed: {done.stderr.strip()}")
    count, _ = bot_activity(args.repo, args.pr, BOTS["coderabbit"])
    print(f"CodeRabbit asked to review #{args.pr} ({count} review(s) so far); "
          f"then: wait {args.pr} --after {count}")


def cmd_wait(args: argparse.Namespace) -> None:
    """Block until the bot has more than `--after` reviews on the PR, or the deadline passes."""
    import time

    login = BOTS[args.bot]
    deadline = time.monotonic() + args.timeout
    while True:
        count, at = bot_activity(args.repo, args.pr, login)
        if count > args.after:
            print(f"{login}: review {count} on #{args.pr} at {at}")
            return
        limit = bot_limit_notice(args.repo, args.pr, login)
        if limit:
            sys.exit(f"{login} will not review #{args.pr} now: {limit}")
        if time.monotonic() > deadline:
            sys.exit(f"{login} posted no new review on #{args.pr} within {args.timeout}s "
                     f"({count} so far); check its PR comment for a rate limit or error")
        time.sleep(30)


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--repo", default=DEFAULT_REPO)
    sub = p.add_subparsers(dest="cmd", required=True)

    t = sub.add_parser("threads")
    t.add_argument("pr", type=int)
    t.add_argument("--all", action="store_true", help="include resolved threads")
    t.add_argument("--full", action="store_true", help="do not shorten long bodies")
    t.set_defaults(fn=cmd_threads)

    r = sub.add_parser("reply")
    r.add_argument("thread")
    r.add_argument("body_file")
    r.set_defaults(fn=cmd_reply)

    s = sub.add_parser("resolve")
    s.add_argument("thread")
    s.set_defaults(fn=cmd_resolve)

    c = sub.add_parser("comment")
    c.add_argument("pr", type=int)
    c.add_argument("body_file")
    c.set_defaults(fn=cmd_comment)

    tr = sub.add_parser("trigger", help="ask CodeRabbit for a review (it never reviews this repo on its own)")
    tr.add_argument("pr", type=int)
    tr.set_defaults(fn=cmd_trigger)

    w = sub.add_parser("wait", help="block until a bot posts a new review")
    w.add_argument("pr", type=int)
    w.add_argument("--bot", choices=sorted(BOTS), default="coderabbit")
    w.add_argument("--after", type=int, default=0, help="reviews already counted (from trigger)")
    w.add_argument("--timeout", type=int, default=1200, help="seconds")
    w.set_defaults(fn=cmd_wait)

    m = sub.add_parser("merge")
    m.add_argument("pr", type=int)
    m.add_argument("--validated-locally", action="store_true",
                   help="the full validation ran locally on the PR head: do not wait for pending checks")
    m.add_argument("--admin", action="store_true",
                   help="bypass branch protection: only when the maintainer explicitly asked")
    m.set_defaults(fn=cmd_merge)

    args = p.parse_args()
    args.fn(args)


if __name__ == "__main__":
    main()
