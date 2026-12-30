# Worktrees

A lane (one task an agent implements) gets its own git worktree, so parallel lanes never share a working tree. The main checkout is for direct fixes, landing and release builds.

## Creating a lane worktree

```bash
git worktree add -b <branch> .claude/worktrees/<lane> origin/writer-computer-agents
cd .claude/worktrees/<lane> && pnpm install --offline --frozen-lockfile
mkdir -p .cargo && ln -s /usr/bin/env .cargo/env && printf '[build]\nrustc-workspace-wrapper = ".cargo/env"\n' > .cargo/config.toml
```

The last line gives the lane its own copy of the app's build output ("The app's own artifacts" below). **Do not skip it**: without it a lane can run another lane's tests.

- **Packages:** every worktree runs its own install. pnpm keeps one content-addressed store for the machine and links packages from it, so the install is quick and costs almost no disk. Never link a worktree's `node_modules` to another checkout's: an install run through such a link relinks the other checkout's packages into the worktree, and removing the worktree then breaks them.
- **Rust build cache:** all lane worktrees build into one shared target folder, `.claude/worktrees/.target`, so dependencies are compiled and stored once and not once per lane (a lane's own target folder is 10 to 45 GB). Cargo reads it from a git-ignored config in the parent folder, which applies to every worktree under it with no step per lane:

  ```toml
  # .claude/worktrees/.cargo/config.toml
  [build]
  build-dir = ".target"
  ```

  Create that file once per machine if it is missing; if it says `target-dir`, change it to `build-dir` when no lane is building. It says `build-dir` (what cargo builds from: every crate, the test binaries), not `target-dir` (what it hands over: the app), so `debug/desktop` lands in the lane's own `apps/desktop/src-tauri/target`, a hard link, and no lane starts another's app.

- **The app's own artifacts:** cargo names an artifact after a hash that leaves out where the checkout is, so every lane's test binary had the same path in the shared folder, and a lane that built replaced it under a lane that was about to run it (or whose tests start `current_exe()` again). It was seen on 2026-12-30: a binary built in one lane held another lane's code minutes later. Each switch between lanes also rebuilt the whole app crate.

  `build.rustc-workspace-wrapper` is cargo's own way out: it applies to workspace members only and its path is part of their hash. `.cargo/env` is a link to `/usr/bin/env`, which just starts `rustc`; the path is the lane's, so the app crate gets the lane's own artifacts and incremental state while every dependency stays shared. Measured: no dependency was compiled again, the lane's first build of the app took 71 s, the next after a touch 15 s (before: 68 s after another lane had built). It costs some 2 GB per lane for one build. `.cargo/` is git-ignored. `cargo clippy` sets this wrapper itself, so its check metadata is still one per machine: it runs nothing, it only checks again after another lane did.

  To see whose code a test binary holds, count the source paths in it: `strings <binary> | grep -c '/worktrees/<lane>/'`.

- **Build lock:** Two lanes that build at the same moment wait for each other on cargo's build lock; test runs do not hold it. The main checkout keeps its own `apps/desktop/src-tauri/target` (the release build), so a lane never invalidates it.

`scripts/worktree.sh` is the older helper for a human's scratch worktree under `.worktrees/` with a random name; it does none of the above.

## Removing a lane worktree: always, as part of landing

A lane is not landed until its worktree is gone. Right after its pull request merges (or the lane is abandoned):

1. Check it holds nothing: `git -C .claude/worktrees/<lane> status --short` is empty and the branch head is the commit that merged (`gh pr view <n> --json headRefOid`). A worktree with uncommitted work or commits that never reached the remote is reported to the maintainer, never deleted.
2. `git worktree remove .claude/worktrees/<lane>`, then `git worktree prune`.
3. Delete the local branch once its pull request is merged (`git branch -D <branch>`; a squash merge leaves it "unmerged" for `-d`).

Before starting a new lane, run `git worktree list`: a worktree left from a merged lane is removed first.

## Keeping the caches small

- The shared target folder grows with every build of the app crate: on macOS each link leaves its object files next to the binary (about 20,000 files; the folder held 480 GB after twelve days). When no lane is in flight, delete it: `rm -rf .claude/worktrees/.target` (the next build recreates it).
- `pnpm store prune` drops packages no checkout uses any more. Run it after removing worktrees, when no install or test run is in flight.
- Check free disk space before a full validation (`df -h`): a full disk shows up as unrelated test failures ("No space left on device").

## Notes

- `.claude/worktrees/` and `.worktrees/` are git-ignored: worktrees are local only.
- The git stash is shared by every worktree: never use a bare `git stash`; set work aside with a commit on the lane's branch.
