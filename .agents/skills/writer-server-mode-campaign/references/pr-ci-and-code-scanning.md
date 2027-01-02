# PR CI and Code scanning on the server-mode PR

How the lane's PR CI is read, what fails there, and the CodeQL alerts class. Use when a PR check is red, or
when the owner steers to look at CI/CodeQL comments.

## Reading the checks

- `gh pr checks <N> --repo <owner>/<repo>` gives the rollup; a failed GitHub Actions job is read with
  `gh run view <job-id> --log-failed | sed 's/\x1b\[[0-9;]*m//g'`.
- **CodeQL runs are not Actions runs.** `gh run view <id>` returns HTTP 404 for their ids and the CodeQL
  check row carries no usable log. Read the alerts instead:
  `gh api 'repos/<owner>/<repo>/code-scanning/alerts?state=open&per_page=100'` and filter by
  `most_recent_instance.ref` / `location.path` / `rule.id`. Querying with `?ref=refs/pull/<N>/head` returns
  nothing even while the PR check is red — do not conclude from the empty answer that the PR has no alerts.
- **A red CodeQL check is only a warning for most repos:** the repository ruleset can block on `critical`
  only, so `high` alerts leave `mergeStateStatus: UNSTABLE` with `mergeable: MERGEABLE` and every blocking
  check green. Say that plainly, and still track them.
- Compare against the base before attributing: alerts already open on the default branch (same path/rule,
  not touched by the PR) and alerts dismissed earlier with the reason "used in tests" are not new findings.
  A dismissal reason set by the owner is the owner's call; never re-raise a dismissed alert without new code.

- A failed `CodeQL` check row carries its findings as check-run annotations, readable without a log:
  `gh api repos/<o>/<r>/commits/<sha>/check-runs -q '.check_runs[] | select(.conclusion=="failure") | .id'` then
  `gh api repos/<o>/<r>/check-runs/<id>/annotations` (each: `annotation_level  path  start_line  message`). When every
  annotation points at a file already alerting on the default branch (e.g. `src/lib/attachments.ts` incomplete-sanitization),
  the red check is base-branch noise, not this branch's finding — say so and check the open-alert list against the base.
  In the same `check-runs` list a leg with `conclusion: null` (`Analyze (rust)`, `Linux bundles`) is still pending, not passing.

## A `workflow_run`-triggered workflow is a supply-chain surface

- A job that runs off `workflow_run` (CI finished → build/push an image) holds the BASE repo's
  `GITHUB_TOKEN`, `packages: write`, and checks out `workflow_run.head_sha`. Gate its `if` on
  `github.event.workflow_run.event == 'push'` AND
  `github.event.workflow_run.head_repository.full_name == github.repository` in addition to
  `conclusion == 'success'` — `head_branch` is attacker-choosable in a fork, so a fork PR named like the
  default branch passes a branch-name-only guard and gets its own commit built and published.
- Any branch literal repeated in the workflow (trigger `branches:`, `head_branch` guard, `workflow_dispatch`
  `github.ref` guard) is a claim about the repo: tie it to `release.json`'s `RELEASE.branch` and pin each
  occurrence in the JS workflow test rather than leaving three hardcoded copies that drift.
- A fixed guard is verified by reading the `if:` in the committed YAML (`git show <sha>:.github/workflows/<file>`)
  and the added pins in the test file — a `job.if` assertion must name the new conditions, not only the old one.
- A substring pin on a compound `if:` does not pin its connectives: `expect(job.if).toContain("event == 'push'")` still passes after one `&&` is weakened to `||` (every term is still present and the expression is never evaluated). Split the expression into its terms and assert the connective between them, or evaluate the condition over a small event table (a fork-push run, a fork-PR run, a dispatch on another ref) so a weakened guard fails the test.

## The `rust/cleartext-logging` class

- The rule flags a `log::`/`tracing` field whose value can carry a secret or a credential: a certificate
  pin, a token, a pairing code, a bearer string, an MCP stdio line, a URL with embedded credentials.
- Sinks include test files and TypeScript (the rule fires on `console.*` in a `.ts` too), so a fix round
  covers the production sites and the test helpers that print the value.
- **Fix direction:** either log a redacted form (`crate::logging::redact`, a fingerprint/length/prefix, never
  the value), or drop the field. Do not widen the log to avoid the rule and never add an allowlist comment
  to hide a real secret. Where a value is genuinely needed for diagnosis, log its existence and a short
  derived tag (a hash prefix), not the bytes.
- **`rust/hard-coded-cryptographic-value` is one alert for each literal that reaches a password**, tests
  included. All tests of the encrypted export take `secret_export::TEST_PASSWORD` and `WRONG_PASSWORD` and
  make near misses from them, so a new test adds no alert. Code scanning is GitHub's default setup: it has
  no config file, so a folder cannot be left out without changing how the repository is run (the owner's
  call). What is left is dismissed as "used in tests".
- A work item created by a steer ("make the CodeQL comment a task in the current run") is a normal board row:
  it takes the next `T<n>`, is verified like any other task (signed commit, clean tree, gates, per-alert
  grep of the changed line), and the closing summary names each alert id → what changed.
