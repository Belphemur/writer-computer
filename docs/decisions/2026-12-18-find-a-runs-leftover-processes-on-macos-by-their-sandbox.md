---
status: proposed
date: 2026-12-18
decision-makers: Writer maintainers
---

# Find a run's leftover processes on macOS by their sandbox

## Context and Problem Statement

When a `run_python` or skill run ends, Writer ends the processes the run left behind (`process_run/sweep.rs`). On macOS it knows them by four signals: the process group, descent from the run's first process, an environment mark, and holding the run's output pipes. A process that starts a new session, forks twice, clears its environment and closes its descriptors sheds all four and outlives its run, with the chat's temp folder still open to it. On Linux bubblewrap's PID namespace ends everything, so the gap is macOS only.

A process cannot leave its sandbox, and the kernel can be asked whether a process carries a given one (`sandbox_check` in `/usr/lib/libsandbox.1.dylib`). Probed on macOS 27.2 on 2026-12-18:

- A profile can deny `setsid` and `setpgid`, but `posix_spawn` with its own flags still leaves the group, and denying `posix_spawn` stops Homebrew's Python from starting. "Nothing leaves the group" is not available.
- "Denies one path" alone matches every sandboxed app on the machine (537 of 945 processes). Two answers identify a run: it may read one file and may not read the file beside it. A process with no sandbox may read both; another app's sandbox treats the two alike. With both, a daemon that had shed every other signal was found (2 of 970), ended, and gone at the next scan. A scan of every process took about 20 ms.
- **A path that does not exist answers "denied" for every process**, and the answer follows the path, not the file. So if the readable file is gone, no process is recognised; if the denied file is gone while the readable one remains, every process with no sandbox answers like a member (243 of 683 in a probe).
- A process that is exiting can answer "denied" to a question it would have answered "allowed" a moment earlier (198 false members in 80,000 lookups before the rule below).

This text was section 3 of a record written for another lane (the agent's card-free access to the chat temp folder), which was stopped on 2026-12-18 and never merged. The sweep does not depend on that lane, so the decision stands here on its own. The maintainer approved that record, section 3 included, before it was stopped; this record adds the safety rules found since, and is proposed again for that reason.

## Decision Drivers

- Ending a process that is not the run's is the worst outcome this code can have: it ends the user's other programs. Every rule below exists to make that impossible, and a doubt always means "do not end it".
- A run that cannot be proven ended must say so; it must never be reported as clean.
- No new dependency. A system interface with no public header is called from one small module.

## Considered Options

- **A. Add the sandbox pair as a fifth signal**, with controls that stop it from ever speaking for a process outside the run.
- **B. Deny `setsid`/`setpgid`/`posix_spawn` in the profile.** Breaks ordinary scripts and Homebrew's Python.
- **C. Leave the gap**, documented: a determined daemon outlives its run.

## Decision Outcome

Chosen option: **A**.

- **The pair.** Each run gets two files of its own, made by Writer before the spawn in a folder beside the run's folder that no phase of the run can write, rename or delete in (write-denied in the profile of the run and of the install phase, with a refusal of any grant that makes a folder above the pair writable). The run may read one; the other is denied by a literal rule placed after every allowance. The install phase's profile carries the pair too. The pair is kept until the sweep has ended and survives the age sweep with its run.
- **Membership** (`process_run/sandbox_check.rs`): a process is a member when it may read the readable file, may not read the denied file, and may still read the readable file when asked again after that. Any error, and a process that is gone, is "not a member".
- **Negative control, on every pass** (added after the review of 2026-12-18): Writer's own process has no sandbox and is never a member. Before and after the pair's questions of a pass, Writer asks the same question about itself and checks the pair's two files are the ones it made. If Writer answers like a member, or the pair is not intact, the pair's word is discarded for that pass: no process is counted on it, and the sweep is "not ended". This is what stops a missing denied file from making the user's other processes look like members.
- **Positive control:** the run's own first process (or a process already known by descent) must be seen answering as a member. A process found only by the machine-wide scan never satisfies it. Without it, identification does not work on this system and the sweep is "not ended".
- **The pair only adds to the other signals.** The pipe rules (held read ends, a holder counts only on descriptors 0 to 2, an unpinnable pipe is "not ended"), descent and the mark are unchanged. Before each kill the start time and the user are checked again, as today.
- **"Not ended"** (a sweep that does not settle, a failed lookup, a failed control, a lost pair) marks the chat's temp folder (`TempRoot::taint`) so later runs get a temp of their own, and the run's report says so.
- No `setsid` or `setpgid` deny. Linux is unchanged.

### Consequences

- Good: a daemon that sheds the group, its parent, its environment and its pipes is still found and ended.
- Bad: Writer calls a private system interface. If a macOS release changes its answers, the controls fail and every run reports "not ended" until the module is fixed; they do not fail towards ending strangers.
- Bad: each pass asks about every process of the user (about 20 ms).

## Implementation Plan

- `process_run/sandbox_check.rs`: the only caller of `sandbox_check`; `member_by` with the three questions. Pinned by a real-sandbox test.
- `process_run/sweep.rs`: `SandboxPair`, `in_pair`; pair hits of a pass are held apart and merged into the run's set only after that pass's negative control and intact check pass; `controlled` is set only from the run's own processes.
- `pysandbox/stage.rs` (the pair's folder, its life), `pysandbox/policy.rs` (the profile rules, the refusal of a writable folder above the pair), `pysandbox/run.rs`.
- Tests: a fake where the denied file is removed after the first poll and a non-member answers as the real kernel would: it is alive after `finish()` and `finish()` is false; a real-kernel test that deletes the denied file and asserts the test's own unsandboxed child survives; a fake where the leader is never a member and a stranger answers as one: `finish()` is false; the existing exiting-process test.
- Spec: `SPECs/agent-python-sandbox-spec.md`, the sweep paragraph.

### Verification

- [ ] With the denied file missing and the readable file present, no process outside the run is ended and the sweep reports "not ended"
- [ ] A process exiting between the questions is not counted
- [ ] A stranger answering as a member never satisfies the positive control
- [ ] A daemon that shed group, parent, environment and pipes is ended
- [ ] `sandbox_check` is named in one module only; no crate added
- [ ] Linux builds and runs nothing of the pair
- [ ] `node scripts/check-adr.cjs --dir docs/decisions` passes

## More Information

- 2026-12-18: an earlier build of this check ended unrelated processes on the maintainer's machine during test runs (the exiting-process answer). The independent review of this lane then found the missing-denied-file case. Both are closed by rules above; neither reached a merged build.
- Related: ADR 2026-12-17 (the chat's temp folder), PR #91 (the pipe rules).
- This lane's pull request is left open for the maintainer and is not merged by an agent: what it guards against is ending the user's programs.
