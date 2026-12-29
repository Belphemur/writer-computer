# Supervised job lifecycle: daemon restarts, resumed rounds, watches

Operational rules for the job runner over the server-mode lane: what a `round > 1` means, what a daemon
shutdown looks like through the watch, and the watch check asked for routinely.

## `round > 1` means the previous round was cut short

Either `--timeout-s` aborted it mid-task (the lane worktree keeps the uncommitted edits and the next round
resumes from them, dirty files expected) **or the daemon was stopped/restarted** (`watch` reports
`event: stopped, stop_source: daemon`): `<supervisor> reload` (what another `<assistant>` cron doing
`job create … --force` + `reload` + `start` runs every 30 min) restarts the daemon and stops every running
job (rc=2).

- Never mistake that for a job failure: check `systemctl --user is-active <supervisor>` and
  `journalctl --user -u <supervisor> -n 20` (look for `shutdown signal=SIGTERM` right after
  `Stopping <supervisor>.service`), then resume with `<supervisor> start <job>` and re-arm the watch (a
  re-arming watcher also resumes a stopped job).
- Every daemon restart burns one `round` of `max_rounds`, so a 6–8 round job competing with a 30-min cron
  reload is exhausted in a few hours and dies `fatal`; while such a cron is enabled, raise `max_rounds` on
  the job def (`<supervisor-dir>/jobs/<job>.json`, plain edit, read at next load) to e.g. 40 before resuming
  rather than letting restarts silently eat the budget.
- Verify the live state after every resume: `<supervisor> status <job>` → `state: running`, `stop_source: null`.
  `start` exiting 0 is NOT the proof: a second daemon reload within the same second cuts the start too,
  leaving `state: stopped`, `stop_source: daemon` and `round` already incremented (a bare `start` on a
  `stopped` job advances the round even when the launch dies) — re-issue `start`, `sleep 4`, re-`status`
  until `running` with a fresh `client_pid`, and confirm the launch in
  `journalctl --user -u <supervisor> -n 15` (`job event=round_start detail="round N/40" job=<job>`).
- A resume with no commits since the paused head is expected — the round restarts from the same tree, so a
  daemon restart before the first task commits loses no work.
- After a daemon stop and resume the watch can re-emit `task_completed` for a task already committed and
  verified before the stop (the resumed round re-runs tests on the same tree) — check whether
  `git log --format='%h %G? %s' <base>..HEAD` gained a NEW commit; if HEAD did not move it is a replay:
  re-arm the watch and keep waiting.

## Steering a job that sits in one long turn

A steer frame only arrives when the job's turn ends, and `steer --interrupt` restarts the round without
delivering it — when the job sits in one long turn (a `cargo test`), also append an `URGENT on resume` block
to its `.cont.txt` (re-read on resume) before the interrupt, then verify `git log <base>..HEAD`.

## What the stop looks like in the watch notification

The stop arrives through the background-watch notification as a COMPLETED process with `exit_code=0` whose
output carries `{"event":"stopped","info":"daemon shutdown (stop_source=daemon) — re-arm to resume","job":"…","round":N,"session_path":"…","worktree":"…"}`
plus the tail of the session JSONL — exit 0 there is the watcher process ending cleanly, NOT the job finishing
(the report file is absent, `state: stopped`, `marker_found: false`).

Do not read that tail as progress: confirm with
`<supervisor> status <job> | jq '{state,round,client_pid,current_model,stop_source,marker_found}'`,
`git -C <worktree> log --format='%h %G? %s' <last pushed>..HEAD`, and
`git -C <worktree> status --short | wc -l` — a round paused mid-task leaves that task's files dirty in the
tree (name them in the state bullet); the resumed round continues from them, so leave them untouched.

Resume with `<supervisor> start <job>` (a bare re-arm is not the resume path you want to report), `sleep 10`,
re-`status` until `running` with a fresh `client_pid` and the `round` incremented, then `job_watch(job=…)`
again, and record the pause, the round's verified commits so far and the new watch proc in one
`state.py append-verified` bullet.

## Verifying the watches (asked routinely)

Three processes matter: the job watch (`pgrep -af '<supervisor> watch wc-server-mode'`), the issue watcher
(`pgrep -af writer_issue_watch` plus
`python3 $SKILL_DIR/scripts/writer_issue_watch.py --once --baseline <N>` → prints `no new issue (baseline N)`
and exits 1 when quiet, `NEW ISSUE #N` + exit 0 when one landed), and the job itself
(`<supervisor> status <job> | jq -c '{state,round,client_pid,stop_source}'` with `stop_source: null`).

Exactly ONE watch per running job: two armed watches both wake on every `task_completed` and the extra one
dies with `exit_code=-15` noise — `kill` it and keep one; check it is not a zombie with
`ps -o etime=,stat=,cmd= -p <pid>` (it should be `Ssl`/sleeping, elapsed matching the job) and
`ps -o ppid= -p <pid>` its parent is the live `<assistant>` server process (an orphan reparents to PID 1).
A finished job (`state: done`) needs no watch; a paused one (`stopped`) needs `start`/re-arm. Report the watch
pid + elapsed, the issue watcher baseline and the job state together as the watch check.

## A watch that silently vanished mid-round

The watch is a plain background process; it can end (a recycled session, a pruned background job, a stray
kill) with NO `stopped`/`done` notification, while `<supervisor> status <job>` still says `running` and the
job keeps committing. The owner has caught this mid-fix-round ("Watches are off right now").

- **A `task_completed` wake ends the watch by design (exit 0) — that is the ROUTINE case, not a death.** Re-arm after verifying the commit; only a watch that disappears with NO wake and a `running` job is the "vanished" case below.
- **Judge armed-ness from a non-empty `pgrep` match line, not from the shell's `$?`:** a pipeline (`pgrep -af … | grep -v bash | cut -c1-70`) reports the LAST stage's status, so empty output with `rc=0` means "nothing matched", not "watch alive". A tool result you cannot see (elided/pruned) proves nothing either — re-run the bare `pgrep -af '<supervisor> watch <job>'` and read the PID line.
- **Check on every turn that touches job state,** not only on a status question: `pgrep -af '<supervisor> watch wc-server-mode'`.
  Empty output with `state: running` (or `round > 0` and no watch) means the watch is gone — re-arm at once.
- **Re-arm:** start the watcher as a normal background process with completion notification
  (`<supervisor> watch <job> -t`, background, notify) and confirm the new pid; then record it in the ledger
  (`state.py append-verified` one line: job, round, watch pid, and that the watch had lapsed).
- **Catch the ledger up in the same turn:** while the watch was off the job may have landed several commits
  and moved the board. Read `git log --format='%h %G? %s' <last pushed>..HEAD`, `git show --stat` per new commit,
  the current board, and write one `Verified` bullet covering every landed task before replying. Verify each
  committed finding at its own `path:line` (a commit subject naming a group does not prove each landed), not
  from the task-completion wake alone.
