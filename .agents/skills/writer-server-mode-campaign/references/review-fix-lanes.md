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

## Getting the join to LAND (2026-12-27)

The join took six blind review rounds. Rounds 1 to 4 each returned NO-LAND; rounds 3 and 4 found their blockers in
code the fix round before had just added. What changed that:

- **A fix round fixes blockers only.** Briefs that said "fix every low" and "look for the same mistake elsewhere" made
  each round a 2,000 to 3,000 line diff with new behaviour, and the next fresh reviewer found its mediums in that new
  code. From round 5 the brief was: only the listed findings, the smallest correct change, no refactor, no sibling
  hunt, remove code where that closes a finding, everything else to `TODOS.md` by finding number. Rounds 5 and 6 were
  13 and 4 files, and round 6 returned LAND.
- **The lead adds no feature during a fix round.** A retry of a failed volume deletion, added by the lead's own
  decision, was the next round's data-loss blocker (a Docker volume keeps the label of the setup that created it, so
  a label cannot show whose volume it is now). It was taken back.
- **A review brief separates who decided what.** List the maintainer's decisions as settled, and the lead's
  auto-mode decisions as "not settled: say so if one is wrong". Listing both as settled shielded a wrong one from the
  only independent read it got.
- **A narrow round gets a narrow review.** One reviewer for the range of that round, with a rule that a finding in
  code the range did not touch or make worse goes under "Outside the range" and does not decide the verdict.
- **After a LAND: one fix pass, then land.** No second review of that pass, so its brief says to prefer a clear
  refusal over new machinery.
- **Merging a later phase into the reviewed join** (phase 10 was cut before the join's rules existed): the join's
  rules win; name in the brief each rule the phase must now hold (here: the recreated container keeps the record's
  setup label; one per-server guard; one progress path). The plain resolution may not compile on its own: commit the
  resolution and the changes it needs as one merge commit. Then a blind review of the phase as it would land.

## Tests, CI and watching agents

- **The full Rust suite runs on CI, not on the review machine.** Where every process start costs about 250 ms, the
  full library run takes 54 minutes at two threads and fails on timing when run in parallel; on Linux CI it takes
  about 6 minutes. Engineers run the modules they touched; the lead pushes and starts `ci.yml` by hand
  (`workflow_dispatch`). Read the result per job: the run's overall conclusion says "failure" when a non-blocking
  macOS job was cancelled, while the "CI gate" job is the one that decides.
- **A job's log can be read while the run is still going** through the jobs API (`actions/jobs/<id>/logs`); the run's
  own log view waits for the whole run.
- **CI found what the review machine could not:** a GNU `stat` format that differs from the BSD one, a test that ran
  through its neighbour's fake program, and a real defect behind a flaky test (a limit shared by all chats). Find the
  cause of each failure; do not lengthen a wait.
- **Every background agent gets a stall watchdog:** a small script that exits, which wakes the lead, when the agent's
  transcript has not grown for 20 minutes and no build or test process uses CPU. An engineer waiting an hour on a
  test run looks the same as a hung one without it.

## Answering the threads

Have an agent draft one answer per unresolved thread into a JSON file, checked against the code at the landed commit,
with a verdict each (fixed, fixed differently, decided, deferred, not fixed) and never post. The lead checks that every
cited commit, path and test name exists, reads every answer that is not "fixed", then posts with a resumable script
and resolves only what is fixed or decided by the maintainer. An answer that would say "not fixed, and not tracked" is
held back until it is fixed or has a `TODOS.md` line. Count the threads first: bots add their own (here 148, not 137).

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

## When another machine advanced the branch

The owner may pull a branch that a session elsewhere moved on (a review round, the lanes, a new phase). Recover the facts
from the branch itself before acting, not from memory:

- `git fetch origin`; compare `HEAD` with `origin/<branch>`; `git log --oneline <last-verified-sha>..HEAD`; list new
  ADRs (`git diff --name-only <base>..HEAD -- docs/decisions/`), the spec's §9.2 as-built lines, `TODOS.md` and
  `CHANGELOG.md`. Those, plus the PR's review comments, are the only record — there are no local reports/briefs for those
  rounds and the lane worktrees are gone.
- Backfill the ledger through `state.py` (never hand-edit): an `add-row` for the new phase and one for the review round,
  `append-verified --from <file>` for the recovered facts, `set-next-action --from <file>` rewritten for the new head,
  then `check` and read the rows back. A row number is one past the last existing row.
- A commit signed on the other machine reads `%G? = E` locally (its public key is not in this keyring). Check the signature
  on GitHub (`gh api repos/<owner>/<repo>/commits/<sha> --jq .commit.verification.verified`) before judging it. A foreign
  commit may also carry a `Co-Authored-By` trailer against the campaign rule: record the breach on the ledger, never
  rewrite pushed history, and keep new commits signed with no trailer.
- Sync the campaign skill from the branch copy first (the repo copy is canonical and may have bumped its version or added
  a reference): mirror it to the assistant profile, `diff -rq` both copies, re-run its `test_state.py`.
- The next review round is a narrow one: range `<last-reviewed-sha>..HEAD`, the "Outside the range does not decide the
  verdict" rule, brief built from the new ADRs (one focus question per real shipped name) — never copied focus questions
  from an older brief.
