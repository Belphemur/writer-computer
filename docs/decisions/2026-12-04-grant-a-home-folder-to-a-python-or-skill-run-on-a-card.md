---
status: accepted
date: 2026-12-04
decision-makers: Writer maintainers
---

# Grant a home folder to a Python or skill run on a card

This ADR refines [Run agent Python in a sandbox through Writer's MCP server](2026-11-30-run-agent-python-in-a-sandbox-through-writers-mcp-server.md), where a run sees no part of the home folder. It sits next to two ADRs:

- [Give each secret its own consumers…](2026-12-02-give-each-secret-its-own-consumers-and-hand-agent-secrets-to-online-python-runs-by-name.md), whose approval rules it reuses;
- [Manage vault and project skills…](2026-12-02-manage-vault-and-project-skills-in-a-skills-feature-under-agent.md), whose front matter declares the grants.

It also applies to the shell gate's rewrites ([gate ADR](2026-12-02-gate-every-agent-shell-call-through-one-writer-decision-before-it-runs.md)), because a rewritten `python3` or skill script carries the same grants.

Specs: [`SPECs/agent-python-sandbox-spec.md`](../../SPECs/agent-python-sandbox-spec.md) and [`SPECs/agent-skills-spec.md`](../../SPECs/agent-skills-spec.md).

## Context and Problem Statement

The maintainer, 2026-12-04, asked that a skill or a Python run can be granted a folder such as `~/.aws`, so that boto3 finds its profile, approved like a secret.

Today a run's `HOME`, `TMPDIR` and caches are its own run folder (`pysandbox/run.rs`). The sandbox reads only the system folders:

- the macOS profile in `pysandbox/policy.rs`;
- bubblewrap `--ro-bind` on Linux;
- the Landlock fallback (`landlock_sandbox.rs`).

So `~/.aws/config`, `~/.aws/credentials`, `~/.config/gcloud` and `~/.kube/config` are invisible. Skills written to run outside Writer fail inside it, and the only way around is pasting keys as secrets.

## Decision Drivers

- **Use what the user already has.** Their AWS profile, SSO login or kube config, never a copy kept by Writer.
- **Approved on a card, like a secret.** The card says what the script can read. Always allow follows the secrets rules.
- **Fail closed.** No folder that holds the user's identity keys or Writer's own data, whatever the card says, and no escape through a link.
- **One sandbox rule.** The same grant on macOS, Linux bubblewrap and Landlock.

## Considered Options

1. **Grant the folder.** Writer binds the folder into the run, read-only by default, with write as an opt-in. _Chosen._
2. **Writer resolves AWS keys.** Writer runs the user's `aws configure export-credentials` on the host and hands short-lived `AWS_*` values as scrubbed secrets. No folder enters the sandbox, but it covers AWS only. _A possible later option._
3. **Both, folder first.** _Rejected for now._ Option 2 can be added later without changing option 1.

## Decision Outcome

Chosen option: grant the folder.

1. **What a grant is.** A folder under the user's home, `~/<relative path>`. A grant has one mode:
   - read-only, the default;
   - read and write, an opt-in that the card names, for example `~/.aws/sso/cache` so SSO tokens can refresh.

   A grant makes the folder appear inside the run at its usual absolute path. The run's `HOME` stays the run folder. Each tool's own variable points it at the real folder. The table lives in `shared/sandbox-folders.json`, data, not code:
   - `~/.aws` gives `AWS_CONFIG_FILE` and `AWS_SHARED_CREDENTIALS_FILE`;
   - `~/.config/gcloud` gives `CLOUDSDK_CONFIG`;
   - `~/.kube` gives `KUBECONFIG`;
   - `~/.azure` gives `AZURE_CONFIG_DIR`.

   A granted folder that is not in the table is bound with no variable.

2. **Who asks.**
   - A skill declares its grants in its front matter, `metadata.writer-files`, one per line: `~/.aws` or `~/.aws/sso/cache rw`. This is the same place and grammar as `metadata.writer-secrets`.
   - `run_python` takes `files=`, with the same lines. It is a registry parameter, so the MCP tool, the shell route and the OpenCode plugin all get it. A shell rewrite of `python3` passes no `files=`.
   - A skill's grants are its own, never ones the agent names (like secrets).

3. **The card.** Each grant shows as one row: the folder, then "read-only" or "read and write". A sentence says: "The script can read every file in these folders, keys included; Writer can't hide them from its output."

   Approval follows the secrets rules:
   - a skill gets Always allow per skill, revoked when its files change;
   - `run_python` gets Allow once, or Allow for this chat (D7). It never gets a project-wide Always allow.

   A grant is part of what was approved. A run that asks for a different set of folders asks again.

4. **What can never be granted.** The list lives in `shared/sandbox-folders.json` and is checked when the grant is declared, when the card is built and again at run time.
   - Only paths under the home folder, never the home folder itself, and no `..` after normalising.
   - The deny list, each with everything under it, case-insensitive on macOS:
     - `~/.ssh`, `~/.gnupg`;
     - `~/Library/Keychains`, `~/.local/share/keyrings`;
     - Writer's app data folder;
     - `~/.claude`, `~/.config/opencode`, `~/.codex`;
     - browser profiles: `~/Library/Application Support/{Google/Chrome,Firefox,BraveSoftware,Microsoft Edge}`, `~/.mozilla`, `~/.config/{google-chrome,chromium,BraveSoftware}`;
     - `~/.config/gh`, `~/.config/git`, `~/.gitconfig`, `~/.git-credentials`, `~/.netrc`;
     - `~/.zshrc`, `~/.bashrc`, `~/.profile` and the other shell start files;
     - the vault, which already has its own rules.
   - **Links.** The granted path is resolved once (`fs_entry`-style) and the real path must also pass the rules. A link inside a read-write grant that points outside it is not followed for writes. The sandbox binds the resolved path.

5. **The sandbox.**
   - **macOS:** each grant is a `(subpath (param "G<n>"))` read rule, plus a write rule when the grant is read and write. No new string goes into the profile text; the paths are passed as params, as the run folder already is.
   - **Linux bubblewrap:** `--ro-bind` or `--bind` for each grant.
   - **Landlock fallback:** read and write rules for the grants.
   - A grant changes nothing about the network. An online run is still decided by `online=` and secrets.

6. **Known limits**, stated in the spec:
   - **Values are not scrubbed.** The output scrubber knows only Writer's secrets. Values read from granted files are not scrubbed; the card says so.
   - **`credential_process` and helpers.** A `credential_process` or `exec` helper named in a granted config runs inside the sandbox. It sees only the system folders and the grants, and it can't reach the keychain. So a keychain-backed helper (`aws-vault` in keychain mode) fails, with the tool's own error.
   - **Expired SSO tokens.** With a read-only grant, an expired SSO token fails. The user runs `aws sso login` on their own machine, or grants `~/.aws/sso/cache rw`.

### Consequences

- Good: boto3, gcloud and kubectl skills run unchanged, using the user's own profiles and logins.
- Good: one grammar for skills and `run_python`, one deny list, one table, and the same rule on every sandbox.
- Bad: a granted script can print the keys of the granted files. Only the card and the user's approval guard that. This is why `run_python` never gets a project-wide Always allow for grants.
- Neutral: AWS key resolution by Writer stays available as a later, stricter option.

## Implementation Plan

- **Data:** `shared/sandbox-folders.json` holds `deny` (paths and patterns) and `vars` (folder to variables). It is read by Rust only; no TS twin unless the card needs the variables.
- **Grammar and checks:** one parser and validator for a grant line. It returns a home-relative path and a mode, or a refusal with the rule's reason. It lives next to the secrets name rules (`pysandbox/secrets.rs` style), in `pysandbox/grants.rs` (new). It is used by:
  - the skills validator (front matter `writer-files`, `features/skills/rust/write.rs` and its spec checks);
  - `features/python/rust/cli.rs` (the `files=` parameter, with a registry `ParamSpec` that carries the stdin rule if one line per grant needs it);
  - the run.
- **Policy:**
  - `pysandbox/policy.rs` gains `grants: Vec<Grant>` on the run policy;
  - the macOS profile gets params `G<n>`;
  - bubblewrap gets the binds;
  - `landlock_sandbox.rs` gets the paths;
  - `run.rs` sets the table's variables.
- **Approval and cards:**
  - `pysandbox/app_run.rs`, `features/python/rust/ipc.rs` and `features/skills/rust/ipc.rs`: the approval key includes the sorted grants;
  - the run card and the skill card show the rows;
  - the D7 chat allowance key includes the grants;
  - the skill trust hash already covers `SKILL.md`, so a changed grant re-asks.
- **Shell gate:** the skill rewrite carries the skill's grants. A rewritten `python3` carries none.
- **Docs:**
  - `SPECs/agent-python-sandbox-spec.md`: a "Folder grants" section;
  - `SPECs/agent-skills-spec.md`: `writer-files`;
  - the managed skills text (`writer-skills`, `writer-cli`), with `BUNDLE_VERSION` bumped.
- **Patterns to follow:** secrets by name; one validator; registry parameters; params in the macOS profile, never string splicing.
- **Patterns to avoid:**
  - copying files into the run;
  - a second deny list in TS;
  - following links for writes;
  - logging paths (log the count and the mode only).

## Verification

- [ ] A run granted `~/.aws` (read-only) reads `~/.aws/config` through `AWS_CONFIG_FILE`. Without the grant it can't, on the macOS profile and in the bubblewrap argv tests.
- [ ] A read-only grant refuses a write inside it. A `rw` grant allows it, only under that folder.
- [ ] Every deny-list path, the home folder, a `..` path and a link that resolves into a denied path are refused at declaration, card and run time.
- [ ] The card shows each folder and its mode, and the "keys included" sentence.
- [ ] Always allow:
  - for a skill: per skill, re-asked when its grants change;
  - for `run_python`: Allow once and Allow for this chat only, with the chat key including the grants.
- [ ] The skill rewrite in the shell gate carries the skill's grants.
- [ ] No log line holds a path.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check` and `node scripts/check-adr.cjs --dir docs/decisions` pass.

## More Information

- Decided with the maintainer on 2026-12-04, choosing the recommended option in each case:
  - grant the folder;
  - read-only by default, write opt-in;
  - skills and `run_python` both declare;
  - a fixed deny list.
- A later option is AWS key resolution on the host (option 2). It would give scrubbed, short-lived values with no folder in the sandbox.
