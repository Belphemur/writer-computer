---
status: accepted
date: 2026-12-04
decision-makers: Writer maintainers
---

# Grant a home folder to a Python or skill run on a card

Partly superseded 2026-12-08 by [trust a skill with secrets or home folders from its first approved run until its files change](2026-12-08-trust-a-skill-with-secrets-or-home-folders-from-its-first-approved-run-until-its-files-change.md): a skill with folders asking on every run unless ticked "Always allow".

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

- Implementation notes, 2026-12-04 (the decision stands; these are how it was met):
  - `run_python` already had `files=` for vault files, so one parameter carries both: a line that is `~` or starts with `~/` is a grant, every other line is a vault file (`grants::split_files`).
  - The deny list also refuses a folder that holds a denied one (`~/Library`, `~/.config`), since granting it would hand the entry over; Writer's data folder and the vault are denied from where they really are, not from a fixed path.
  - An agent's offline run with folders reaches the app (it needs a card), so the call carries `offline` (the app runs a call online unless told, as it always did); it only takes the network away, so it is no part of a plugin call's digest. The run digest, the one-use ticket and the chat allowance ("Allow for this chat") are keyed on the folders with their modes and on the network, so an allowance for a folder offline never covers the same run online.
  - The skills validator is `skills_spec.rs` (finding `folder-grant`), not `write.rs`. A skill's tools take no folders: only the user writes `writer-files`, and an update keeps it. A skill with folders is guarded like one with secrets (`DiskSkill::guarded`): never trusted silently, Always allow per skill recorded with its folders (`SkillRun.files`), never on the shell route.
  - The shell gate's `skill_run` rewrite carries the skill's folders in its note; the run takes them from the skill itself, and a rewritten `python3` names none.

- Addendum, 2026-12-04, after the lane's security review, confirmed with the maintainer the same day:
  - **Write is an allow-list the user can extend.** `rw` is accepted for the folders under `writable` in `shared/sandbox-folders.json` (caches that tools refresh: `~/.aws/sso/cache`, `~/.aws/cli/cache`, `~/.kube/cache`, `~/.config/gcloud`, `~/.azure`) and for folders the user added. A deny-list for writes can never be complete: a writable `~/Library/LaunchAgents`, `~/.local/bin`, a user site-packages folder or `~/.aws/config` (`credential_process`) lets a script run code on the host outside the sandbox. So a `rw` line outside the list is not refused: the card shows it as "not allowed to write yet" with an "Allow writing here" button, and the New skill form has the same choice. Both say that read-only is usually enough and what writing allows, and both confirm through the native dialog (the agent and plugins can't press it). The user's additions are kept in Writer's Keychain document next to the shell rules, never in a file the agent can write, and are listed in Settings > Agent > Folders with Remove. The deny list stays fixed: nothing can add `~/.ssh`, the keychains or Writer's own folders. The host autostart folders join it.
  - **Linux: a seccomp filter, with the user's opt-in for sockets.** On Linux a read-only bind does not stop `connect()` to a unix socket inside a granted folder (Docker Desktop's socket, an SSH agent socket), and Landlock does not restrict pathname sockets. A run with grants on Linux therefore gets a seccomp filter passed to bubblewrap (`--seccomp <fd>`) that refuses `socket(AF_UNIX, …)`. The filter is built with the `seccompiler` crate (rust-vmm, pinned, Linux only), chosen by the maintainer over a hand-written program; the Landlock fallback's existing hand-written socket filter moves onto the same builder, so Writer has one seccomp implementation (x86_64 and aarch64, x32 covered; any other architecture refuses the run). The user can allow sockets for one folder (for example `~/.docker`), from the card or Settings > Agent > Folders, with the same native confirmation and a sentence saying it can give the script control of what listens there. That choice is stored with the folder in the same Keychain document. On macOS the offline profile already denies every socket; a folder with sockets allowed adds a rule for unix sockets under that folder only.
  - **The approval covers the folder that is bound.** The digest, the ticket, the chat allowance and the card carry the resolved home-relative path. When it differs from the declared one, the card shows both. The run resolves again just before the sandbox starts, and refuses if the result differs from what was approved.
  - **The tool's own paths work.** Each grant is also linked at its home-relative path inside the run's `HOME`, so tools that read `~/.aws/sso/cache` through `expanduser` find it. The variables table matches on the declared folder, so a linked `~/.aws` still gets `AWS_CONFIG_FILE`.
  - **The cards.** No new kind of prompt: the run card, the skill review card and the New skill form show one row per path with a Read-only / Read and write picker. Read and write is preselected only when the agent asked for it and the path is on the write list. Otherwise Read-only is preselected, with "Asked to write". Choosing write off the list, or "Allow sockets" (shown only when the folder holds a socket), goes through the native dialog and adds the path to the user's list. The run gets the modes the user chose, which can be stricter than the request.
  - **Files as well as folders.** A grant line may name one file (`~/.aws/config`, `~/.kube/config`). The agent is told to ask for the narrowest path, read-only unless the tool must write.
  - **Skills request paths, the user decides.** `skill_create` and `skill_update` take requested paths. The review card shows them with the picker, and only the user's choice is written into `metadata.writer-files`.
  - **The network is requested the same way.** `skill_create` and `skill_update` take `network=online|offline`; the card says "Uses the network" with an Online / Offline choice, and only the user's choice is written to `metadata.writer-network`. This is the agent's route to it; a file-tool edit of `SKILL.md` is possible but changes the skill, so its next run asks and its card shows "Uses the network". Online runs still need Settings > Agent > Python > Network (the card says when it is off).
  - **Credential files are never granted, even read-only.** A list in `shared/sandbox-folders.json` (reusing the secret-name rules of `shared/code-files.json`, never a second copy) names files that hold keys: `~/.aws/credentials`, `.env` files, `~/.docker/config.json`, `~/.netrc`, `~/.config/gcloud/credentials.db`, kube token files. A grant naming one is refused, and inside a granted folder they are hidden from the run. The card says "`credentials` hidden: use a Writer secret". Short-lived login tokens (`~/.aws/sso/cache`) are the exception, grantable only as their own path, and the card calls them login tokens.
  - **What the agent is told.** The `files=` description, the Python feature's guidance sentence and the `writer-python` and `writer-skills` skills say: paths outside the vault are invisible until named; ask for the narrowest; keys, tokens and passwords are Writer secrets, not files. In a skill, the agent declares them as the skill's secrets (`writer-secrets`), which the skill's own card asks for. In a one-off run it names them in `secrets=`, and asks with `ask_user_for_secret` only for a missing one. A run that fails on a missing home path, with no grant, gets the hint "Paths outside the vault need `files=`".

### 2026-12-16: a chat's own saved tool results are an exception to the never-granted list

- **What:** a `run_python` call made from a chat may be granted that chat's own saved tool results, read-only: for a Claude chat, `~/.claude/projects/<key of the chat's working folder>/<session id>/tool-results` and what is below it. Everything else under `~/.claude` stays never granted, and `~/.claude.json` with its `.backup` joins the list.
- **Why:** Claude Code saves a large tool result there and then hands the file to `run_python`; the refusal sent the agent to a shell command on the same file, which is no safer. Asked by the maintainer on 2026-12-16.
- **How it stays narrow:** the folder is handed to the resolver by the app, from the chat that asked (`BackendOps::saved_results`), never from the call's arguments; it is matched exactly, not by a search of the vault (Claude Code's folder key is lossy, so a search let a vault folder stand in for another project's data); the real path must stay inside it; `rw` is refused; `skill_run`, the skills validator, the folder choices and a call with no chat get no exception. The grant card and the remembered approvals are the existing ones.
- **Also:** an absolute path under the home folder is read as its `~/` form, since that is how an agent is given these paths.
- **Not covered:** a custom `CLAUDE_CONFIG_DIR`, a key Claude Code shortens for a very long path, OpenCode's shell output files. Those stay refused.
- **2026-12-16, decided by the maintainer: no card for the chat's own saved results.** The folder is no longer a grant: when the app hands a chat's run that folder and it exists, it is bound read-only with no `files=` line, no card, ticket or chat allowance, and it never turns a run that asks nothing into one that asks (`grants::Resolver::results_reach`, `grants::Reading::outside_reach`). A `files=` line that names it, or a file in it, is accepted and asks nothing; `rw` on it is still refused. A link may stand only where the resolver already followed one for it (`~/.claude` itself), never below it; a hard-linked file in it is hidden like a key file. The reach never refuses a run: a folder that fails these rules, or one this sandbox cannot honour (Landlock cannot hide what it holds; a unix socket in it), is left out and the run's answer says why. It is in no key or digest, so an earlier approval means what it meant. Every other refusal above stands: other sessions, the project folder, the rest of `~/.claude`, `skill_run`, the validator, staged-root runs and a call with no chat.
- **2026-12-17, decided by the maintainer: an information row on the online/secrets card, never a new ask.** An online run (the network, or a secret) that also has the chat's saved tool results bound shows one fixed row on its card, "Reads this chat's saved tool results", with no choice. The row is in no key, digest, ticket or chat allowance: an earlier "Allow for this chat" still covers the run, and no run asks because of it; an offline run with nothing else to ask still opens no card.
- **2026-12-17, decided by the lead in auto mode, for the maintainer's review: the saved results never change the socket filter.** A run that asks nothing behaves the same whether or not the chat has saved results: the reach does not count for bubblewrap's unix-socket filter, and a reach that holds a unix socket when it is looked at is always left out, with a note. A socket made in the folder after that look is the known limit.
