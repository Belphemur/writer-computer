---
name: writer-pr-review
description: Get a Writer pull request reviewed and merged - trigger CodeRabbit (it never reviews this repo on its own), wait for the bot reviews, list every thread (human and bot reviewers like Qodo or CodeRabbit), check each claim against the code, fix what is real, answer every thread with the evidence, resolve it, and squash-merge. Use when asked to review, handle, answer or resolve PR comments, review threads or bot findings on a GitHub pull request of this repo.
---

# Handling review comments on a pull request

Every thread gets three things: a verdict you checked yourself, an answer that shows the evidence, and the right end state. A reviewer (human or bot) is a lead, never an authority: a finding is real only once the code, a test or the library's source says so.

The script `scripts/pr_review.py` (Python, stdlib only, talks to GitHub only through `gh`) does the GitHub side. Run it from the repo root:

```
python3 .agents/skills/writer-pr-review/scripts/pr_review.py threads <pr>            # unresolved threads + top-level reviews/comments
python3 .agents/skills/writer-pr-review/scripts/pr_review.py threads <pr> --all --full
python3 .agents/skills/writer-pr-review/scripts/pr_review.py reply <thread-id> <body-file>
python3 .agents/skills/writer-pr-review/scripts/pr_review.py resolve <thread-id>
python3 .agents/skills/writer-pr-review/scripts/pr_review.py comment <pr> <body-file>
python3 .agents/skills/writer-pr-review/scripts/pr_review.py trigger <pr>            # ask CodeRabbit for a review
python3 .agents/skills/writer-pr-review/scripts/pr_review.py wait <pr> --after N      # block until its next review (--bot qodo for Qodo)
python3 .agents/skills/writer-pr-review/scripts/pr_review.py merge <pr>              # squash, only when clean
```

The repo defaults to `Belphemur/writer-computer` (`--repo owner/name` otherwise). Write bodies to a file in the scratchpad and pass its path (or `-` for stdin), so quotes and backticks survive.

## Steps

1. **Get the bot reviews.** Qodo reviews every PR on its own. CodeRabbit does not: the repo has fewer than 10 stars, so its comment says "does not receive automatic reviews". Run `trigger <pr>` once, when the PR is open (never again after a later push, see step 7), then `wait <pr> --after N` with the count `trigger` printed (default timeout 20 minutes). A CodeRabbit comment about a rate limit ("Review limit reached", the free OSS quota) means no review is coming: `wait` stops at once and prints it. Go on with the other bot's review, say so in the report and in the PR, and do not wait for the reset unless the maintainer asks. Also `wait <pr> --bot qodo` when Qodo has not posted yet. Handle both bots' threads in the steps below.
2. **Read everything.** `threads <pr> --full`. Note the PR's branch and its worktree (`git worktree list`); fixes go there, never in the main checkout unless the branch lives there.
3. **Assess each thread** before writing anything. For each one, decide:
   - **Real**: you can show the failure (a test that fails, a code path you traced, the library source). Fix it.
   - **Not real**: the claim is wrong. Find the evidence that says so: the line that handles the case, the library code (`node_modules/...`, `~/.cargo/registry/src/...`) with its line number, an existing test.
   - **Real but out of scope or a design call**: say so, file it in `TODOS.md` or ask the maintainer (`writer-decisions` first). Do not silently widen the PR.
   - **Unclear**: say what you need. Leave it open.
     Apply the repo's rules while judging (`engineering-philosophy`, the governing spec and ADR). A bot's "suggested fix" is often a second source of truth or a fallback that hides an error: do not take it as written.
4. **Fix the real ones** in the PR's worktree, add a regression test that fails without the fix, run the validation (`vp check`, `vp test run`, and `cargo test` / `cargo clippy` / `cargo fmt --check` when Rust changed), then commit signed (`git commit -S`, the co-author trailer) and push the PR's branch. One commit per finding or one for the round, conventional message naming what changed.
5. **Answer every thread**, then resolve it:
   - Fixed: what was wrong, what changed, the commit hash, the test that covers it. Then `resolve`.
   - Not real: the reasoning with file:line or library evidence, short and civil. Then `resolve`.
   - Deferred: why, and where it is tracked. Resolve only if the reviewer is a bot; a human's thread waits for them.
   - Unclear or a question to the maintainer: answer, and leave it open.
     A thread opened by a human is resolved by you only when you fixed exactly what they asked; otherwise answer and let them resolve it.
6. **Top-level reviews and comments** have no thread. Bot summaries (Qodo's "PR Summary", CodeRabbit's walkthrough or "skip review" notice) need no answer. A top-level comment that asks or claims something gets one `comment` that answers all of them together.
7. **Re-check once, do not wait again.** `threads <pr>` must show no unresolved thread except the ones you deliberately left open. After the push that fixes the first review's threads, do not `trigger` CodeRabbit again and do not `wait` for another bot review (the maintainer's rule, 2026-12-18: later rounds kept finding new problems in the previous round's fixes and nothing landed). Go to the merge once the checks are green. A thread a bot opens later anyway is answered if that is cheap, otherwise tracked in `TODOS.md` and resolved with a pointer to it.
8. **Squash-merge** once the review is done and fixed, when the maintainer has asked for merging (they did on 2026-12-07 for PRs handled with this skill): `merge <pr>`. It refuses while any thread is unresolved or any check is pending or failing, then runs `gh pr merge --squash` with the PR's title as the subject. When you ran the full validation yourself on the PR's head commit (`vp check`, the whole `vp test run`, and the cargo suite if Rust changed), pass `--validated-locally`: it does not wait for pending checks (the maintainer's rule), but a check that already failed still blocks. Branch protection requires the checks, so it turns on auto-merge (`gh pr merge --squash --auto`) and GitHub squashes the PR the moment they pass; if one fails instead, the merge never happens and you handle it like any failure. Pass `--admin` (`merge <pr> --admin`) only when the maintainer explicitly says to admin-merge or force-merge that PR in the session; it bypasses branch protection, so it is never your call. A thread you deliberately left open (a question to the maintainer, a human's deferred thread) blocks the merge: that is the point. A failing check that also fails on the base branch is still a failure: re-run a known flaky job once (`gh run rerun --failed`), otherwise report it and wait. After the merge, pull the base branch in the main checkout and remove the lane's worktree. Lane worktrees get their own `pnpm install --offline --frozen-lockfile`, never `node_modules` symlinks into the main checkout: an install run through a symlink relinks the main checkout's packages into the worktree, and removing the worktree then breaks them.
9. **Report** to the user: each thread, its verdict (fixed / not real / deferred / open), the commits, the merge commit, and what still waits on someone.

## Rules

- Merge only through `merge` (squash, every thread resolved, every check green). Never close, approve or request changes on the PR, never dismiss someone's review, never merge with `--admin` unless the maintainer explicitly asked for it.
- Answers are written by the agent, so they say so through the content, not a signature: plain facts, no claims of having tested what you did not run.
- Never quote note contents, local absolute paths or secrets in a comment; repo-relative paths are fine.
- Never push to `master` or upstream; the PR branch only (see `docs/workflows/subagents.md`).
- If the bot keeps re-raising a finding you already answered, answer once more with a pointer to the first answer and resolve; do not loop on it.
