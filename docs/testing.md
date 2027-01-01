# Running and writing tests

## The commands

Rust, from `apps/desktop/src-tauri`:

```bash
cargo test --lib -- git:: agent::runner_tests    # the modules you touched
cargo test --lib                                 # everything
```

Web, from `apps/desktop`: `pnpm exec vp test run <file or folder>`, or `pnpm exec vp test run` for everything.

- **Use the default thread count.** `--test-threads=2` is not needed: a test that fails only with more threads has a limit that is too short for a loaded machine, and that is what to fix.
- **Name the modules you touched** while you work, and leave the whole Rust suite to CI (Linux, on pull requests and on pushes to the default branch). Several filters go after `--`, one run for all of them.
- In a lane worktree, set up the lane's `.cargo/` first ([worktrees.md](./workflows/worktrees.md)), or the tests you run may be another lane's.

## Why a run is slow on a Mac

It is the program starts, not the processor. On a Mac with endpoint security software each start (`fork` and `exec`) is checked, one at a time for the whole machine. Measured on 2026-12-30: about 250 ms for `/usr/bin/true`, and about four a second in total whether 1 or 18 threads ask, with the machine's load at 3 of 18 cores. The same tests on a CI machine have no such wait.

So a test that starts forty programs takes ten seconds alone and minutes in a full run, and it makes every other test wait. The whole Rust suite starts some 6,000 processes: about 14 minutes on that machine. Anything else that starts programs in a loop takes from the same budget: other lanes, editor and agent hooks, a fake left behind by a killed test run.

To see what a machine gives: `time /usr/bin/true`. More than a few milliseconds means that this section applies.

## Rules for a test that starts a program

`src-tauri/src/test_script.rs` owns this; its header has the details.

- **Do not start one** if the test does not need it: lay down the files a command would leave (`git/sync_tests.rs`, `pair`), or make a state once and copy it (`World::start_from`).
- **Write a fake with `test_script::write_program`**, in shell builtins (`read`, `case`, `${x#y}`, `: > file`). Each `cat`, `sed`, `touch` or `$(dirname ...)` is another start. Never `fs::write` and a mode: on Linux a program another test starts at that moment holds the file open for writing, and yours fails with "Text file busy". A test looks for these; `write_executable` is for a script whose exact text matters.
- **A fake that waits** for its test waits at a `test_script::Gate`; one that hangs runs `test_script::HANG`. Never a `sleep` in a loop: when the test dies the loop goes on, for days. A test looks for these.
- **Run git with `test_script::git()`** and the global configuration `git::test_child::GLOBAL_CONFIG`: not macOS's stub, no maintenance after each fetch.
- **A wait is a limit on a hang.** "Until the fake is there" waits `test_script::PATIENCE` (two minutes; it costs nothing when the thing happens). A short limit of the product on a program that should answer at once goes through `process_run::answer_limit`, which is longer in a test build. Where speed is the point (a Stop returns within its limit), start the clock after the programs have started.
- **What a test holds open, another test's program holds too**, from its `fork` to its `exec`: a dropped listener can still accept, a dropped file lock can still be held. Never "listen, drop, and nobody answers": a server that is away is at `test_port::CLOSED`, one that comes back at a `test_port::Away`.
- **Read your own log lines with `logging::test_records_of`.** `test_records` has the lines of every test that runs now: only for "nobody logged this secret".
- **No test starts the user's shell, their sign-in tools or a real `claude` or `opencode`.** `plugin_env` answers for the login shell in a test build; `test_script::write_failing` puts programs that only fail in front of the real ones.
