# Fixing a PR-wide review with parallel lanes

How the round-3 review of PR #122 (140 defects: 17 high, 60 medium, 63 low, posted as 137 inline threads) was fixed on
2026-12-26. Use it when a review of the whole branch is too large for one fix round.

## Shape

1. **Split by path ownership, not by phase or severity.** Each finding goes to the lane that owns the file it anchors
   to. Six lanes were cut (gateway core, gateway adapter, server, control, web, host), each in its own worktree on a
   `fix/<round>-<lane>` branch from the PR head. A lane's brief is one markdown file listing its findings.
2. **One common brief** for every engineer (worktree rules, settled owner policies, "fix the class, not the line",
   validation, report shape with a "Seams added" section), plus one common brief for every blind reviewer (first line
   `VERDICT: LAND` or `VERDICT: NO-LAND`, findings table, may read only "Seams added" of the engineer reports).
3. **Per lane: fix round, signed commit by the lead, push, fresh blind reviewer.** `NO-LAND` starts another fix round
   with a new reviewer each time; `LAND` closes the lane as it stands and its residual findings are carried to the join.
   Rounds needed: web 3, gateway 3, server 2, control 2, host 1.
4. **Join lanes that share files before their review.** The two gateway lanes edited the same engine; they were merged
   into one branch with the next fix round and reviewed once as one lane.
5. **The join is its own row on the board.** An integration branch from the PR head; the closed lanes merged one at a
   time with signed merge commits (the lead commits, an engineer resolves conflicts and never commits); then one fix pass
   on the residuals of every lane review, one blind review of the join, the full gates run alone, and only then the merge
   into the PR branch (fetch first, never rebase).

## What went wrong, and the rule that came out of it

- **A lane review says LAND with a hole that only shows across lanes.** Each merge found semantic breaks outside the
  conflict markers (a failed vault read as "still opening"; a helper one lane replaced and another still called; text
  with two sources; queued text lost on a declined move). Brief the merge engineer to check every cleanly merged file
  that two lanes touched, and to name the test for each cross-lane invariant.
- **Names built against another lane.** The web lane was written against commands and fields the Rust lanes had to
  provide. Keep a list of them on the ledger from the first report, and check each by hand at the merge: some were never
  built, one was sent by nobody, one was sent and never read.
- **The same function written twice in two lanes.** Expect it; keep one at the merge.
- **A commit message that claims more than the code does.** One said a command reports progress through an event that
  only its sibling sends. It cannot be amended once pushed: correct it on the ledger, fix it in the join, and never
  repeat the claim in a thread answer. Write commit messages from the reviewer's facts, not from the engineer's summary.
- **Lanes share one Rust target folder.** A green run may have compiled another lane; check the log names this
  worktree. Reviewers must not build scratch copies into the shared folder. The joined branch gets its own full gate run
  with no other agent running.
- **Reviewers edited the worktree for probes** (restored afterwards). Tell them never to, and read the changed-path list
  before every commit, because the commit script stages everything.
- **Residuals of a LAND are not all deferrable.** Security, data-loss and duplication residuals are fixed in the join
  pass; only the rest may go to `TODOS.md`.
- **Tests red on the review machine and on the untouched base** (process-start deadlines of 150 ms to 1.5 s against slow
  starts): list them once in every brief so no engineer chases them, and leave their verdict to CI.

## Posting a large review on GitHub

One request with all inline comments was refused (`422`, "Line could not be resolved" for about half of them) and the
files API returned no patch for many files. What worked: open a pending review, add each thread one at a time through
GraphQL (`addPullRequestReviewThread`) with a pause of a few seconds, keep a resumable state file, then submit. A submit
that answers `502` may have succeeded: read the review's state before any retry. Probing per file trips the secondary
rate limit.

## Owner decisions

Ask the questions the fix needs in one dialog before the lanes start, and put the answers in the common brief as settled
policies. Decisions made while the owner is away go in the ADR marked "decided in auto mode, review" and in `TODOS.md`.
A feature that grows out of the review (here: guided remote setup and update in place) is a new phase with its own ADR,
never a residual of the fix round.
