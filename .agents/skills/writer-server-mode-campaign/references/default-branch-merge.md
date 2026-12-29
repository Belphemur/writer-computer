# Integrating the default branch into the lane (`feat/server-mode`)

Before opening the PR, the long-lived pushed lane integrates `origin/writer-computer-agents`. Because the lane is already pushed, this is a **signed merge commit**, not a rebase.

## Why merge, not rebase

A rebase rewrites every pushed commit and needs a force-push (forbidden). Merge keeps the lane's signed history, adds one signed merge commit; a rebase is only on the table before the merge commit lands (say so once to the owner, then proceed with merge).

## Procedure

1. **Measure (read-only, in the lane worktree)**:
   ```bash
   git fetch origin
   BASE=$(git merge-base HEAD origin/writer-computer-agents)
   git rev-list --left-right --count HEAD...origin/writer-computer-agents   # ahead / behind
   git diff --stat "$BASE" origin/writer-computer-agents | tail -1
   comm -12 <(git diff --name-only "$BASE"..HEAD | LC_ALL=C sort) \
            <(git diff --name-only "$BASE"..origin/writer-computer-agents | LC_ALL=C sort)
   ```
   `LC_ALL=C sort` both lists before `comm` — unsorted input errors `file 1 is not in sorted order`.
2. **Predict conflicts without touching the tree**: `git merge-tree --write-tree HEAD origin/writer-computer-agents` (git >= 2.38). Exit 1 prints the conflict paths and a merged-tree oid; exit 0 with a tree oid is a clean merge. Use it instead of `git merge --no-commit` (which leaves the tree mid-merge and can only be trialed when the worktree is clean and no job is running).
3. **Decide inline vs supervised job**: a default branch that only touches docs can be merged inline. When it brings **features built on code the lane refactored** (a trait split, renamed host port, changed method signatures), delegate to a `wc-server-mode-merge<N>` job: the integration is a semantic port plus full gates, not textual resolution. Same conventions as a phase job: one worktree, signed commits, no `Co-Authored-By`, plain push, gates sequentially (cargo then vp), task board updated with the commit.
4. **Brief content**: the exact merge command (`git merge -S origin/writer-computer-agents --no-ff`), the conflict list from `merge-tree`, and per-conflict semantic notes:
   - a feature ported across a trait split implements **both** traits (`Feature` + `TauriFeature<R>`) and is added to **every** list that enumerates features (`REGISTRY`, `tauri_registry`) plus the registry-count test (`plan(registry(), …).len()`);
   - shared modules where each side added a different helper keep **both** (e.g. `index/yaml.rs`: lane's `parse_chat` beside default's `emit`/`unkept`);
   - the lane's refactored signatures win (host port `&dyn Host` replacing `AppHandle<R>`), default's new behaviour is threaded through them;
   - run `pnpm install` first when the merge adds default deps via `pnpm-lock.yaml`.
5. **While the job is mid-merge the tree is not yours**: read-only git only (`git diff --name-only --diff-filter=U`, `git status --short`, `grep -c '^<<<<<<<' <file>`, `grep -rln '^<<<<<<< ' --include='*.rs' --include='*.ts' --include='*.tsx' --include='*.md' --include='*.json' . | grep -v node_modules`). Never `git add`, `reset`, `checkout`, `commit` — a stray `git add -A` stages the job's half-written files.
   - A conflict file edited down to 0 markers but still listed as `UU` / in `--diff-filter=U` is **resolved but unstaged**, not unresolved; the job stages at commit time.
6. **Verify at the `done` wake**:
   - `git log --format='%h %G? %s' <old head>..HEAD` shows a `G`-signed merge commit;
   - `git rev-list --parents -n1 HEAD | wc -w` -> 3 (two parents), `git rev-parse HEAD^2` equals the default head, `git merge-base --is-ancestor <default head> HEAD` -> 0;
   - marker sweep empty, `git status --short` clean, local == origin (after `git fetch`);
   - gates from the job session JSONL (`EXIT=0`, clippy only the known pre-existing `markdown_mask.rs:828`, vp test count);
   - spot-check the semantic ports in the tree (`impl Feature for <New>` + `impl<R: Runtime> TauriFeature<R> for <New>`, presence in both feature lists, both helpers in the shared module).
7. **Then** launch a fresh blind review over the merged range naming the ported feature's files and the merge commit as the review target.

## Conflict resolution record — `writer-computer-agents` #118/#119 into `feat/server-mode` (2026-12-24, merge `4eced47d`)

Facts measured before the merge: merge-base `9771028b`; default head `224c2cde` (2 commits ahead: `c93a026f` #118 `.chart` files, `224c2cde` #119); lane **ahead 90**; default `302 files +22337/−2956`; 42 files touched on both sides. Merge commit `4eced47d` (`G`, parents `0376c095` + `224c2cde`), 350 files +39768/−2465 vs default, plain push.

`git merge-tree --write-tree 0376c095 224c2cde` predicted **exactly 11 content conflicts** (the same count the real `git merge --no-ff --no-commit` produced), and the job closed them in 2 commits of work (docs, then Rust+charts, TS in the same round):

| Conflict                                                           | Resolution                                                                                                                                                                                                                                                                                                            |
| ------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AGENTS.md`, `CHANGELOG.md`, `TODOS.md`                            | keep both sides: lane's `Feature`/`TauriFeature<R>` sentence + default's `charts` bullet; default's #118/#119 changelog entries + the lane's three server-mode entries; the lane's `Server mode` task line, no duplicate                                                                                              |
| `apps/desktop/features/charts/rust/mod.rs` (new file from default) | ported to the split traits: `impl Feature for Charts` + `impl<R: Runtime> TauriFeature<R> for Charts`; `charts::Charts` added to BOTH `features::REGISTRY` and `features::tauri_registry`, registry-count test bumped to 18                                                                                           |
| `apps/desktop/src-tauri/src/features/mod.rs`                       | add `pub(crate) mod charts;` + the two registry entries (this is the conflict; the charts port is the same commit)                                                                                                                                                                                                    |
| `apps/desktop/src-tauri/src/watcher.rs`                            | kept lane host port: `emit_listing_changed(host: &dyn Host, …)` / `emit_file_created` (no `AppHandle`); default's `vault_edit.rs` `WindowCreates::made` call updated to pass `TauriHost::for_workspace`                                                                                                               |
| `apps/desktop/src-tauri/src/agent/project.rs`                      | default's `vault_ops::first_free(name, Numbering::FromTwo, …)` loop with the lane's `relocate::move_path_filtered(…, LinkEdits::All(device))` inside (ownership fence kept)                                                                                                                                           |
| `apps/desktop/src-tauri/src/agent/runner.rs`                       | lane's `ChatPort` signatures (`session_replaced(..., &self.label, ...)`, `replay_seed(..., FreshStart::ReplacedMissing)`) + default's `reseeding`/`flush_queue`/`take_owed`                                                                                                                                           |
| `apps/desktop/src-tauri/src/commands/index.rs`                     | lane's `ensure_index_with` unchanged + default's `ensure_ready`/`index_building`/`system_clock`/`use_test_index`                                                                                                                                                                                                      |
| `apps/desktop/src-tauri/src/index/yaml.rs`                         | both helpers: lane's `parse_chat` beside default's `emit`/`yaml_of`/`Unkept`/`unkept`                                                                                                                                                                                                                                 |
| `apps/desktop/features/agent/web/stores/agent-store.ts`            | keep lane's `CHAT_OWNERSHIP_REFUSED`/owner/epoch/handoff + default's #119 `HandOff`/`savedMessages`/settle rules; fold twins (`chat_fold.rs` + `chat-persist.ts`) both gained `saved_messages` (messages + pending steers) / `mark_undelivered` / `SteerUndelivered`, 32 goldens regenerated by the TS generator only |
| `apps/desktop/features/agent/tests/agent-persistence.test.tsx`     | keep both test sets; adapt to the merged store shape                                                                                                                                                                                                                                                                  |

Two facts worth pinning for the next merge:

- **Default branch commits can carry `Co-Authored-By` and sign with a key not in this machine's keyring** (`%G?` = `E` for `c93a026f`, `224c2cde`): upstream history, never rewrite it; in a range hygiene report list those two separately from the lane-authored commits (all `G`, `coauthored=0`). The merge commit itself is `G` with no co-author trailer.
- **`git add -A` while a merge job is still running stages its half-written files.** Seen: a lead's read-only check ran `git add -A` (its intent was to see if anything was left unmerged) and staged everything; the job's own `git commit -S` then took that index — harmless here because the job had finished editing and was in its gate/push phase, but it would have committed mid-edit work if the job were mid-task. Never `git add` during a running merge/fix job; use `git status --short | grep -E '^(UU|AA|DU|UD|AU|UA)'` to count unmerged entries.
- Imported defaults changed no `Cargo.toml`/`Cargo.lock` in this merge (verified: `git diff --stat 0376c095..4eced47d -- apps/desktop/src-tauri/Cargo.toml apps/desktop/src-tauri/Cargo.lock` empty); the new JS dep arrived via `pnpm-lock.yaml` (`echarts 6.1.0`, lockfile +26 lines) after `pnpm install`. A `pnpm install` can rewrite `AGENTS.md` with the Vite+ block — `git checkout -- AGENTS.md` if so.
