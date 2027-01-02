---
status: accepted
date: 2026-12-30
decision-makers: Writer maintainers
---

# Sync a server's vault over SSH with a deploy key set up from the desktop

**Who decided what.** The maintainer decided the flow on 2026-12-30: SSH beside https; a deploy key the server makes, by default; a mounted key as the alternative; the UI says to use a deploy key; host key checking on, with the fingerprint accepted once in the desktop; GitHub as a first-class forge; the same repository as the desktop; a mounted clone syncs too; the better experience wins over the narrower boundary, and the conflict is written down. How each is built was designed here and is marked **(decided in auto mode, review)**.

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §4.3, §5.1, §5.2, §5.5, §9.2 Phase 14; [`SPECs/git-sync-spec.md`](../../SPECs/git-sync-spec.md) "On a server".

Amends, and does not replace, [make the host feature plan complete](2026-12-30-make-the-host-feature-plan-complete-opencode-agent-skills-git-and-the-data-features-on-a-server.md):

- Decision 6, "URLs a host accepts: `https://` only": SSH becomes a second transport. https with a token stays as it is.
- Decision 5's follow-up and addendum 1 item 4, "a deploy key stays a follow-up": this is it.
- **Supersedes "status only" for a mounted clone** in addendum 1 item 2 and addendum 2 item 6. "Private or mounted is decided once, at setup, and kept in the host's private state" stays.

Keeps [guide remote Docker setup over SSH](2026-12-26-guide-remote-docker-setup-over-ssh-and-update-in-place-what-the-desktop-set-up.md) (see decision 3) and [use gix for everything but push and LFS](2026-11-24-use-gix-for-everything-but-push-and-lfs.md).

Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`. Names marked (lane D) are on the phase 12 Git lane, commit `051d01bb`, which was still being fixed: the symbol is the reference. Nothing here was built or run.

## Context and Problem Statement

A Writer server keeps the history of its vault in a repository of its own, outside the vault, and syncs it with a remote. Today that remote must be https with a token (`check_host_url`, `ST/git/transport.rs`, lane D: "A server syncs over https only"). A user whose desktop vault uses SSH has to find an https address and make a token by hand. A user who mounts a folder that is already a clone gets no sync at all.

The maintainer, 2026-12-30:

- "SSH agent should be present in the docker image and a SSH key could be mounted by the user if they want, there should be a path for configuring this done by the desktop. Unless it's seeing as less secure than a token."
- "The repo would be the same as the one that is currently used by the desktop, it's the same repo, same remote, just different token / ssh key."
- "That is accepted, and make adr for the ssh setup with deploy key, be sure the UX / UI say to use one."
- "Need to also support github and yes approved."
- "We should focus on great UX, security matters but UX is paramount and we need to record issue that conflict, but decide on the better UX."

**Is SSH less secure than a token? No, when the key is a deploy key.** A deploy key opens one repository. It is no wider than a fine-grained token for that repository and narrower than a classic token or a personal key. Its two weaknesses are that it has no end date and, on GitHub, that a write key ranks with an administrator of the repository ([GitHub docs](https://docs.github.com/en/authentication/connecting-to-github-with-ssh/managing-deploy-keys)).

### What the code does today

| Question                                         | Answer                                                                                                                                                                                                                                                                                                                       | Where                                                                                      |
| ------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| How is a remote URL checked?                     | Twice: `check_url` (any desktop form) and `check_host_url` (https, no login, plain host name). The host of a URL is also cut out by `https_host`, `sanitize`, `display_url` and `lfs_endpoint`, each its own way                                                                                                             | `ST/git/transport.rs`                                                                      |
| How is the host's `git` hardened?                | `Exec::host_git` (lane D): empty environment, `HOME` in the private folder, no system or user config, `guard::PINS`, `GIT_ALLOW_PROTOCOL=https`; `git` found only in folders nobody else may write (`host_dirs`, `nobody_elses`). `run_host_git` then checks both effective URLs and refuses a config that runs programs     | `ST/git/transport.rs`, `ST/git/guard.rs`                                                   |
| `core.sshCommand`, `GIT_SSH`, `GIT_SSH_COMMAND`? | The two variables go with every `GIT_*` (`scrub`; on a host the environment starts empty). `core.sshCommand` is **not** in `refuses`: harmless while only https is allowed, an opening once ssh is                                                                                                                           | `ST/git/guard.rs`                                                                          |
| How does the token reach `git`?                  | The vouch: a socket and a nonce for that one child, the secret read at the moment of the question. A key has no such question: `ssh` opens a file                                                                                                                                                                            | `ST/git/vouch.rs`                                                                          |
| How does the desktop sync over SSH?              | With the user's own agent, keys and `known_hosts`, untouched ("SSH is the user's agent, untouched")                                                                                                                                                                                                                          | `ST/git/transport.rs`                                                                      |
| How is the desktop's remote known?               | `Transport::try_remote_url` gives the URL. `GitStatus.remote` is only the display form `host/owner/repo` and does not say which transport                                                                                                                                                                                    | `ST/git/transport.rs`, `F/git/rust/commands.rs`                                            |
| Does the desktop send a server any Git setup?    | No. `git.setup` exists on the host (lane D); the dialog's Git step is phase 12's lane E and is not built                                                                                                                                                                                                                     | `F/server/web/components/setup-dialog.tsx`                                                 |
| What is mounted?                                 | The data volume at `/data` and the vault at `/data/vault`. `RunShape { vault_source, bind, port, image }` is written by the setup; an update makes the container again from it                                                                                                                                               | `docker_run_args` (`F/server/rust/commands.rs`), `Recipe::run` (`F/server/rust/update.rs`) |
| Who may read what?                               | The host is uid 1001, an agent child uid 1000. `/data/writer` is 0700 and the host's                                                                                                                                                                                                                                         | `packaging/docker/entrypoint.sh`                                                           |
| Where does the host keep a secret?               | `FileBackend`: `<data dir>/secrets.json`, 0600, one JSON document, 2048 bytes a value. The token is there as the declared secret `features.git.token`. `ssh` wants a file, so a key kept there would have to be written out for every call: the key is a file of its own beside the repository, with the same owner and mode | `ST/serve/secrets.rs`, `ST/plugin_secrets.rs`                                              |
| Can anything make an SSH key or a fingerprint?   | No key maker in the tree. A fingerprint is SHA-256 in base64: `sha2` and `base64` are dependencies already. `rcgen` makes the control channel's TLS key and was not checked for OpenSSH's format                                                                                                                             | `apps/desktop/src-tauri/Cargo.toml`                                                        |
| How does the desktop reach GitHub?               | Through `gh`: `Forge.token` runs `gh auth token --hostname <host>` at the moment of use and stores nothing. `fj`'s saved login is read the same way. `github_host` knows `github.com`, `*.github.com` and `*.ghe.com`                                                                                                        | `ST/git/{forge,github,forgejo}.rs`                                                         |

## Decision Drivers

- **UX first; record the security conflict.** The host's own secrets, keys and tokens still stay unreadable by the agent: that is not up for trade.
- The same repository as the desktop, so nothing the desktop knows is asked again.
- Automatic over manual: step by step, stopped at the first failure, with the one thing to do.
- Use what the user already has, never a copy of it. No second copy of a personal secret.
- The server is unattended: nothing may wait for a person.
- One URL parser, one hardened `git`, one table of ssh's errors (DRY > SOLID > KISS).
- No new crate. The OpenSSH client in the image is approved and comes with phase 12's image lane.

## Considered Options

Where the key comes from:

1. **The server makes a deploy key; the user adds its public half (chosen, the default).**
2. **The user mounts a key file (chosen, the alternative).**
3. The desktop sends a private key over the control channel.
4. The desktop forwards its SSH agent.
5. https with a token only, as today. It stays, as a third choice, and is not enough alone.

Host keys: **scan, show, accept once (chosen)**; silent trust on first use; `StrictHostKeyChecking=no`; only hosts whose keys Writer ships.

Adding the public half: **the desktop adds it with the login the user has, with copy and paste always there (chosen)**; copy and paste only; the server adds it.

A mounted clone: **sync it through the host's private repository (chosen)**; status only; write the folder's own `.git`.

## Decision Outcome

Chosen: options 1 and 2, because the private half never travels, nothing personal is copied, and the default needs no key from the user at all.

### 1. Where the key comes from (the maintainer's decision; the details in auto mode, review)

**The default: the server makes the key.** `ssh-keygen -q -t ed25519 -N "" -C writer-server -f <file>`, run by the host as uid 1001. The private half never leaves the server and no command returns it. One key belongs to one repository (GitHub refuses a deploy key that is used elsewhere), so another repository always gets a new key.

**A mounted key.** The user names a file on the machine Docker runs on. For a server the desktop set up, the desktop adds a read-only mount to the run shape and makes the container again (decision 5). For a server set up by hand the docs give the line:

```
--mount type=bind,source=/path/to/deploy_key,target=/run/writer-mounts/git-key,readonly
```

- **A key with a passphrase is refused**: nobody is there to type it, and a stored passphrase beside the key protects nothing. `ssh-keygen -y -P "" -f <file>` tells, and gives the public half when there is none.
- **No `ssh-agent` runs.** The program is in the image with the client, as asked. Writer never starts it: an agent only helps when a person unlocks a key, and its socket would be one more way to the key.
- **A personal key cannot be told by looking at the file.** The forge can tell: GitHub greets an account key with the user's name and a deploy key with `owner/repo` ([GitHub docs](https://docs.github.com/en/authentication/troubleshooting-ssh/error-key-already-in-use)). For a mounted key on a GitHub host the check runs `ssh -T` once and, for an account key, shows the warning of decision 2. It does not refuse. For any other forge nothing is claimed.

**Https with a token** stays. For GitHub the UI asks for a fine-grained token limited to that repository, with "Contents: read and write".

Option 3 makes a second copy of a secret and sends it. Option 4 needs a desktop that is on, and lends the user's whole identity.

### 2. What the user sees

The dialog's step is **Git**, after "Start and pair". The same step opens from the server's row in Settings ("Git…"). The strings are final unless the maintainer changes them; `<site>` is the forge's name.

| Part                                   | Text                                                                                                                                                                                                                 |
| -------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Address field                          | Label "Repository". Filled with the desktop vault's remote. Hint "The same repository as this vault." Blank: "Versions stay on this server."                                                                         |
| Choice                                 | Label "Access". "Deploy key (recommended)", "Key file", "Token"                                                                                                                                                      |
| Hint, deploy key                       | "Use a deploy key: it opens this repository only."                                                                                                                                                                   |
| Hint, key file                         | "Use a deploy key, not your own key. Writer mounts it read-only."                                                                                                                                                    |
| Hint, token on GitHub                  | "Use a fine-grained token for this repository, with Contents: read and write."                                                                                                                                       |
| Hint, token elsewhere                  | "Use a token that can write to this repository."                                                                                                                                                                     |
| Button                                 | "Continue". While it works: "Making the key…", then "Reading the host key…"                                                                                                                                          |
| Key box                                | Label "Deploy key", the public half, `CopyButton` with label "Copy deploy key"                                                                                                                                       |
| Signed in on this computer             | Button "Add it on <site> for me"                                                                                                                                                                                     |
| By hand                                | Button "Open deploy keys" and one line by forge: GitHub "Add it and tick Allow write access."; GitLab "Add it and tick Grant write permissions to this key."; Forgejo, Gitea and unknown "Add it with write access." |
| Host key, known forge                  | "<host> · ED25519 SHA256:… · the key <site> publishes"                                                                                                                                                               |
| Host key, unknown                      | "<host> · ED25519 SHA256:…" and "Compare it with your forge's." Button "Trust this key"                                                                                                                              |
| Main button                            | "Check and sync"                                                                                                                                                                                                     |
| Progress rows                          | "Host key", "Read", "Write", "Sync"                                                                                                                                                                                  |
| Boundary line, under the data volume's | "This includes the deploy key: that disk opens this repository until you delete the key."                                                                                                                            |

States in the row, one line each, with the action beside it:

| State                                 | Line                                                                                                      | Action                                       |
| ------------------------------------- | --------------------------------------------------------------------------------------------------------- | -------------------------------------------- |
| no key                                | "No deploy key"                                                                                           | "Make a key"                                 |
| waiting                               | "Add the deploy key on <site>"                                                                            | "Copy", "Open deploy keys", "Check and sync" |
| verified                              | "Deploy key · Synced 12:04"                                                                               | "Make a new key"                             |
| refused                               | "<site> does not know this key"                                                                           | "Open deploy keys", "Check again"            |
| other repository                      | "This key does not open owner/repo"                                                                       | "Check again"                                |
| read-only                             | "The key cannot write" and "Add it again with write access"                                               | "Open deploy keys", "Check again"            |
| host key changed                      | "The host key of <host> changed. Nothing was sent."                                                       | "Check again"                                |
| unreachable                           | "<host> did not answer on port 22". For github.com also "Try ssh://git@ssh.github.com:443/owner/repo.git" | "Check again"                                |
| passphrase                            | "This key has a passphrase. A server cannot type it: use one without."                                    | "Check again"                                |
| mounted file empty or unreadable      | "The key file could not be read"                                                                          | "Choose again"                               |
| mounted file gone, server not running | "The key file <path> is not on that machine"                                                              | "Choose again"                               |
| account key (GitHub)                  | "This key opens your whole account. Use a deploy key."                                                    | "Make a key"                                 |
| no SSH client                         | "This server has no SSH client. Update it."                                                               | "Update"                                     |

**One check comes by itself.** After "Open deploy keys", the first time Writer's window has the focus again it runs "Check and sync" once, if the host key is one the user accepted or the forge publishes. A failure shows the waiting state, not an error.

**Links to the deploy keys page**, made from the remote:

| Forge          | Page                                                  | Checked                                                                                                                                                               |
| -------------- | ----------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| GitHub         | `https://<host>/<owner>/<repo>/settings/keys/new`     | **Not verified.** GitHub answers 404 to a visitor for this page and for one that does not exist. The docs only name the clicks: Settings, Deploy Keys, Add deploy key |
| Forgejo, Gitea | `https://<host>/<owner>/<repo>/settings/keys`         | Seen on a Forgejo: the page asks for a login, a made-up page is a 404. Gitea not checked                                                                              |
| GitLab         | `https://<host>/<owner>/<repo>/-/settings/repository` | Not verified (404 to a visitor); the docs name Settings, Repository, Deploy keys                                                                                      |
| Anything else  | no link                                               |                                                                                                                                                                       |

A forge is known by its host: `github.com`, `*.ghe.com`, `gitlab.com`, `codeberg.org`, and any host the user's `fj` or `gh` is signed in to. That makes a GitHub Enterprise Server known when `gh` is signed in to it. `gh` is asked about such a host with `GH_ENTERPRISE_TOKEN` and `GITHUB_ENTERPRISE_TOKEN` taken out of its environment, because with them it answers for every host.

The dialog follows `.agents/skills/writer-dialogs/SKILL.md`: a repeated click is the same request, Close always works, each pending state ends on every path, and what the server has begun goes on and is found again when the dialog opens.

### 3. Host keys (the maintainer's decision; the details in auto mode, review)

Checking is always on. `StrictHostKeyChecking=yes` everywhere, against a file only the host writes.

1. **Scan.** The host runs `ssh-keyscan -T 5 [-p <port>] <host>`. The answer is data: at most 64 KiB, only lines of `host algorithm base64`, at most 8 keys. The fingerprint is computed in Rust (`SHA256:` and unpadded base64 of the SHA-256 of the key), as `ssh-keygen -l` prints it.
2. **Show and accept.** The desktop shows the ED25519 key's fingerprint, or the first one's. It compares **every** scanned key with the published ones.
   - All known and equal: "the key <site> publishes". The click on "Check and sync" or "Add it on <site> for me" is the acceptance. There is no extra click.
   - No published keys for this host: "Trust this key" is a click of its own.
   - A published host with a key that is not published: for GitHub the desktop first reads the current list from `https://api.github.com/meta`. Still different: "This is not a key <site> publishes." and a native confirmation, "Trust it anyway?".
3. **Keep.** `git.setup` carries the accepted fingerprints. The host writes `known_hosts` only if they are exactly those of its last scan, else "The host key changed. Check again."
4. **A change later is a hard stop for that sync.** `ssh` refuses before it sends anything. "Check again" scans and shows the new key as in step 2. Nothing accepts it by itself. If the old key answers again, sync goes on by itself: nothing was changed.

**Published keys are data**: `ST/git/forge_hosts.json`, with the day and the source of each entry. Read on 2026-12-30:

| Host                       | ED25519                                       | ECDSA                                         | RSA                                           | Source                                                     |
| -------------------------- | --------------------------------------------- | --------------------------------------------- | --------------------------------------------- | ---------------------------------------------------------- |
| github.com, ssh.github.com | `+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU` | `p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM` | `uNiVztksCsDhcc0u9e8BujQXVUpKZIDTMczCvj3tD2s` | meta API (`ssh_key_fingerprints`) and the docs page, equal |
| gitlab.com                 | `eUXGGm1YGsMAS7vkcx6JOJdOGHPem5gQp4taiCfCLB8` | `HbW3g8zUjNSksFbqTiUWPWg2Bq1x8xdGUrliXFzSnUw` | `ROQFvPThGrW4RuWLoL9tq9I9zJ42fK4XywyRtbOz/EQ` | docs.gitlab.com                                            |
| codeberg.org               | `mIlxA9k46MmM6qdJOdMnAQpzGxF4WIVVL+fj+wZbw0g` | `T9FYDEHELhVkulEKKwge5aVhVTbqCW0MIRwAfpARs/E` | `6QQmYi4ppFS4/+zSZ5S4IU+4sa6rwvQ4PbhCtPEBekQ` | docs.codeberg.org                                          |

gitlab.com and codeberg.org also publish an `MLDSA44-ED25519` key: `GPQejtZppT30ZIAkUg/zDhPJ8CDF7Zrn7bBE0EJO+co` and `3PFfeqF2HP1uaeJWdpcWMMRLsNy4TtcU0sdOZuJVgVo`. They count for port 22, and for `ssh.github.com` on port 443, where GitHub's docs show the same ED25519 fingerprint and say to compare it with the published ones ([GitHub docs](https://docs.github.com/en/authentication/troubleshooting-ssh/using-ssh-over-the-https-port)). On any other port nothing is published. A `*.ghe.com` or self-hosted forge has no entry and takes "Trust this key".

**Kept current** by a script the release checklist runs, `scripts/check-forge-host-keys.py`: it reads the three sources and says what differs. No test contacts a forge. The keys belong to the desktop, which compares: an old server image never decides with an old list.

**Consistent with the 2026-12-26 rule** ("Writer asks for the address only, never a password, key or host key, and never disables host key checking"). That rule is about the desktop's own `ssh` to a Docker machine, where the user has a `known_hosts` that Writer must not write. Here `ssh` runs on the server, whose `known_hosts` is Writer's own and which no person can reach with a terminal. So Writer asks, once. Everything else holds: checking is never off, no key is asked for or read by the desktop (only the path of a mounted one), and no SSH config of the user's is written.

**Trust on first use, done silently, is rejected**: the first connection is the one an attacker would wait for, nobody would learn of it, and one line of text avoids it.

### 4. How `git` uses the key (decided in auto mode, review)

**One parser.** `ST/git/remote_url.rs`: every reader of a remote URL in `ST/git/` goes through it. `check_url`, `check_host_url`, `https_host`, `display_url` and `lfs_endpoint` become methods or thin callers. `sanitize` stays a text scrubber.

A host accepts:

- `https://host[:port]/path`, as today: no user, no password.
- `ssh://[user@]host[:port]/path` and `[user@]host:path`. The user is `git` when absent, else letters, digits, `.`, `_`, `-`, and never first a `-`. No password.
- For all: a host name of letters, digits, `.` and `-` that starts with a letter or digit; a port of 1 to 65535; a path with no control character, whitespace, quote or backslash, and no first `-`.

Everything else is refused: `git://`, `file://`, a path, `ext::`, an IPv6 literal. The line becomes "Use an https:// or git@ address".

**The command.** For an SSH remote `Exec::host_git` adds, beside what it sets today:

- `GIT_ALLOW_PROTOCOL=ssh`. For https it stays `https`: exactly the one the stored remote uses, never both.
- `GIT_SSH_VARIANT=ssh`, so `git` does not start `ssh -G` to find out.
- `GIT_SSH_COMMAND`, which outranks `core.sshCommand`. `git` runs it through a shell, so each path goes through the existing `shell_quote`:

```
'<absolute ssh>' -F /dev/null -i '<key>'
  -o IdentitiesOnly=yes -o IdentityAgent=none -o CertificateFile=none -o AddKeysToAgent=no
  -o UserKnownHostsFile='<known_hosts>' -o GlobalKnownHostsFile=/dev/null
  -o StrictHostKeyChecking=yes -o UpdateHostKeys=no -o VerifyHostKeyDNS=no -o CheckHostIP=no
  -o BatchMode=yes -o PreferredAuthentications=publickey -o PasswordAuthentication=no
  -o KbdInteractiveAuthentication=no -o ForwardAgent=no -o ForwardX11=no
  -o ClearAllForwardings=yes -o PermitLocalCommand=no -o ControlMaster=no -o ControlPath=none
  -o CanonicalizeHostname=no -o ConnectTimeout=15 -o ServerAliveInterval=15
  -o ServerAliveCountMax=4 -o LogLevel=ERROR
```

The options live in one constant. `ssh-keyscan` takes none of them. **To check on the image:** each option is known to its OpenSSH (`ssh -G`), and the paths have no space in them (`ssh` splits `UserKnownHostsFile` at one). `-F /dev/null` and the full paths matter for one more reason: `ssh` looks for `~/.ssh` in the home of the password file, not in `$HOME`.

`ssh`, `ssh-keygen` and `ssh-keyscan` are found like `git` is (`host_dirs`: a folder only root or the host may write) and named by their full path. They run through one function, `Exec::host_tool`, taken out of `host_git`: the same empty environment, the same bounded runner, uid 1001.

**The config can name no ssh command.** On a host `refuses` also takes `core.sshCommand`, `core.gitProxy`, `ssh.variant` and `lfs.ssh.*`, and `core.sshCommand=` is pinned. Only on a host: on a desktop these are the user's own setup, and refusing them there would break an https vault for no gain.

**Errors.** `classify` puts a failed host key check into `Offline` today, because ssh adds "could not read from remote repository". New kinds come before it: `HostKey` ("host key verification failed", "remote host identification has changed"), `ReadOnly` ("marked as read only", "not authorized to write", "does not have write access") and `NoSsh`. The two host key strings are in `MEANINGS` (`F/server/rust/remote_setup.rs`) as well: they move to one core list, `ST/ssh_text.rs`, that both read. The forges' read-only texts are from memory: the first real run of each forge captures them as fixtures.

**The check before the first sync**, through `Exec::run_git`, for both transports:

1. Read: `git ls-remote --symref origin HEAD` (`Transport::default_branch`).
2. Write: `git push --dry-run --porcelain origin <commit>:refs/heads/writer-access-check`, where the commit is an empty one made in the private repository and referenced by nothing. A dry run opens the writing side of the connection and sends no update ("Do everything except actually send the updates", git-push). So a read-only key, or a token without write access, is found before a long download. A branch rule is not: the first push finds it, as today.

**Large files work over SSH.** `git-lfs` asks the forge over ssh (`git-lfs-authenticate`) and uses the address and short-lived login it gets, and takes `GIT_SSH_COMMAND` ([git-lfs docs](https://github.com/git-lfs/git-lfs/blob/main/docs/api/server-discovery.md)). `lfs.url` and `lfs.pushurl` are pinned to the SSH remote as they are to an https one, so a `.lfsconfig` in the vault cannot send files elsewhere. A forge without it gives the line there is: "Large file transfer failed". **To check with a real forge:** that `git-lfs` takes an `ssh://` address in `lfs.url`.

### 5. Storage and permissions (decided in auto mode, review)

| File                             | Owner, mode                  | Notes                                                                                                                  |
| -------------------------------- | ---------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `<data dir>/git/<vault id>/ssh/` | 1001, 0700                   | `Location::remove_private` keeps it, as it keeps `kind`: a failed clone must not cost the user the key they just added |
| `…/ssh/key`, `key.pub`           | 1001, 0600                   | Made in `…/ssh/new-<uuid>/` and moved into place by one rename                                                         |
| `…/ssh/next/`                    | 1001, 0700                   | A new key that is not verified yet. The old one goes on working until it is                                            |
| `…/ssh/known_hosts`              | 1001, 0600                   | Only what the user accepted                                                                                            |
| `…/ssh/scan.json`                | 1001, 0600                   | The last scan: host, port, keys, time                                                                                  |
| `/run/writer-host/git-key`       | 1001, 0600, in a 0700 folder | The mounted key, see below                                                                                             |

**A mounted key needs the entrypoint.** A bind mount keeps the owner and mode of the file on the Docker machine. The host (uid 1001) cannot read a 0600 file of somebody else. Worse, on an ordinary Linux machine the user is uid 1000, which in the image is the **agent**. So:

- the mount target is in `/run/writer-mounts`, which the entrypoint makes root's, 0700, before anything else runs: the agent cannot reach the file, whoever owns it;
- the entrypoint, the one root step, copies it to `/run/writer-host/git-key`. That is in the container and not in the data volume, so it is gone with the container, and no backup of the volume holds it;
- it never changes the user's file, and an empty or unreadable one is a line in the log and a state in the row, not a server that does not start;
- **a file that is gone is Docker's to refuse**: `--mount type=bind` with no source fails at `docker run`, before the entrypoint. So "Key file", an update and a container that is made again fail with Docker's reason, and the update's own roll back applies (to the old image, with the same missing file, it fails too). The remedy is in the message: "The key file <path> is not on that machine. Put it back, or choose another access." Choosing another access takes the mount out of the run shape first. Whether Docker restarts an **existing** container whose file was deleted is not verified;
- a changed file counts after a restart.

**Never shown.** The private half is in no status, reply, log, error or settings snapshot. The public half and the fingerprints are in `git.status`.

**A new key** ("Make a new key"): the server makes `next/`, the user or the desktop adds it, the check runs with it, then it takes the place of the old one, which is deleted, and the desktop removes the old one from the forge. A failure anywhere leaves the old key at work.

**Removing the remote** deletes `ssh/`. **An update in place** keeps the made key (data volume) and the mounted one (run shape). `RunShape` gains `git_key: Option<String>`, the path on the Docker machine. The run shape is no longer written once: `server_host_git_key` writes it too, through the update's own stop, make again and roll back.

### 6. The desktop adds the key (asked for by the maintainer; in this phase for GitHub and Forgejo, decided in auto mode, review)

"Add it on <site> for me" is there when the CLI the user has is signed in to the remote's host. It is one more thing the 2026-11 sign-in does: the token is read from `gh` or `fj` at the moment of use, by the desktop, for that one host, and never stored, logged, or sent to the server.

**One client for both**, `ST/git/deploy_keys.rs`: GitHub and Forgejo have the same paths and body. `Forge` gains `api: fn(&str) -> String`: `https://api.github.com` for github.com, `https://api.<host>` for `*.ghe.com`, `https://<host>/api/v3` for another GitHub Enterprise, `https://<host>/api/v1` for Forgejo. `reqwest`, https only, no redirect followed (it would carry the token), 15 seconds, 1 MiB.

| Step   | Call                                                                                                                    | Used for                                                                                     |
| ------ | ----------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| Look   | `GET /repos/{owner}/{repo}`                                                                                             | `ssh_url` and `clone_url` (decision 7); `permissions.admin` false: the button is not offered |
| Add    | `POST /repos/{owner}/{repo}/keys` with `{"title": "Writer: <server name>", "key": "<public half>", "read_only": false}` | 201 and its `id`                                                                             |
| Find   | `GET /repos/{owner}/{repo}/keys`                                                                                        | By the public half, after a 422 and before a removal                                         |
| Remove | `DELETE /repos/{owner}/{repo}/keys/{id}`                                                                                | 204; a 404 counts as done                                                                    |

Add is safe to repeat: after a 422 the keys are listed. This key with write access is a success; read-only, it is removed and added again.

**Needed:** an administrator of the repository. On GitHub a fine-grained token needs "Administration: write" ([GitHub docs](https://docs.github.com/en/rest/deploy-keys/deploy-keys)). That the scopes `gh auth login` and `fj auth login` ask for are enough is **not verified**.

| Answer                              | Line                                                                                                       |
| ----------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| 403, 404, or not an administrator   | "Only an admin of owner/repo can add a deploy key"                                                         |
| 422, deploy keys disabled           | "This organization does not allow deploy keys. Use a token." with a button that switches Access to "Token" |
| 422, key in use, and it is not here | "This key is used on another repository" and "Make a new key"                                              |
| 401                                 | "Sign in again: gh auth login" (`Forge.login`)                                                             |
| anything else, or no answer         | "<site> did not add the key", with the forge's own message                                                 |

Each leaves the key box and "Open deploy keys" where they are. The second row is common: new GitHub organizations start with deploy keys disallowed ([GitHub docs](https://docs.github.com/en/organizations/managing-organization-settings/restricting-deploy-keys-in-your-organization)). An organization that disallows them later also disables the existing ones: the row then says "<site> does not know this key".

**A key added this way can go when the login goes.** GitHub deletes a deploy key when the personal token, or the OAuth login, that created it is deleted or revoked. The refused state covers it, and the docs page says so.

**What Writer added, Writer removes.** The host record keeps `deployKey { host, owner, repo, public, added }`. `added` is true when the desktop added it.

- "Make a new key" removes the old one after the new one is verified.
- "Remove remote", "Remove server" and "Forget this server" say it in the question they already ask: "Its deploy key on <site> is removed too." If that fails, or the user added the key by hand, the line after it is "Delete the deploy key "Writer: <server name>" on <site>", with "Open deploy keys". It is never left without a word.

**GitLab** is copy and paste in this phase: Writer has no GitLab login to use. It would need one more entry in `FORGES` for `glab`, whose `deploy-key add` exists.

### 7. The same repository as the desktop (the maintainer's decision)

Setup fills "Repository" from the remote of the vault in the window, read by the desktop's Rust from the vault's config. Name and email come with it, as phase 12 decided.

| The desktop's remote              | Access preset | Address                                                                                                                                                              |
| --------------------------------- | ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| SSH                               | Deploy key    | as it is                                                                                                                                                             |
| https, signed in or a known forge | Deploy key    | `ssh_url` from the forge's API; without a login `git@<host>:<owner>/<repo>.git` for the known hosts                                                                  |
| https, another host               | Token         | as it is. Choosing "Deploy key" empties nothing: the field shows `git@<host>:<path>` for the user to correct, because a self-hosted forge often has another SSH port |
| none                              | Deploy key    | blank                                                                                                                                                                |

Choosing "Token" when the desktop's remote is SSH does the reverse: `clone_url`, else `https://<host>/<owner>/<repo>.git` for the known hosts, else the same guess to correct. An SSH alias from the user's own `~/.ssh/config` (`git@work:owner/repo`) means nothing to the server: a host without a dot gives "The server does not know "work". Type the full address."

A different repository is allowed, since a user may start empty, but nothing suggests one.

### 8. A mounted clone syncs (the maintainer's decision; the design in auto mode, review)

A folder that has a `.git` when the server is set up is the desktop's repository in another place. It now syncs, through the host's private repository with the vault as its work tree. **The folder's own `.git` is never written.** `Decided::Clone` stays, decided once; it now means "private, and the folder has a clone of its own".

**What is read from it, as untrusted data:** `.git/config` and `.git/HEAD`, with `open_folder::read_capped` (no link followed, a pipe refused, 256 KiB and 4 KiB). The config is parsed in memory, with no include. No repository is opened with gix: `status` does that today (`remote_info`, lane D) and stops. Taken: `remote.origin.url`, the branch, and `core.autocrlf`. The URL goes through the parser without its login. A `.git` that is a file, or unreadable, gives nothing, and the user types the address.

**The desktop shows it and the user confirms**: "This folder is a clone of owner/repo, branch main." If it is not the desktop's repository: "This folder is a clone of owner/repo. This vault here uses owner/other." Nothing is contacted before "Continue".

**The first sync.** What decides whether it goes well is the version it starts from. With none, every file that differs is a conflict, and a folder that is only behind would be full of them. With a wrong one, the first version would undo what others pushed.

1. Fetch the branch into the private repository.
2. **Find the start** (one of three ways, below): the newest commit of the remote's branch that the folder's history also has. The folder's history is asked of `git`, run **as the agent's user**, not the host's: `git -c safe.directory=<vault> -c core.fsmonitor=false -c core.hooksPath=/dev/null rev-list --max-count=20000 HEAD`, with an empty environment, no protocol allowed, `GIT_NO_LAZY_FETCH=1`, 10 seconds, 1 MiB. Only 40 or 64 hex digits per line are kept. Whatever that repository makes `git` do, it does as a user who can write the folder anyway. The first of the remote's commits, in topological order, that is in this list is the start.
   The `git` feature stays `spawnsAgentChildren: false`: this one child, and no other, gets `Spawner::for_host(identity)`.
3. The private branch is put on that commit. **No file is touched.**
4. What differs in the folder is saved as one version, with Writer's rules for what is left out.
5. The ordinary sync runs: fetch, replay, push.

| Way to find the start                                                 | Good                                  | Bad                                                                                                         |
| --------------------------------------------------------------------- | ------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| **The folder's history, asked of `git` as the agent's user (chosen)** | Right for every row of the next table | Runs a program on files the agent can write, though only with the agent's own rights                        |
| The commit in `.git/HEAD`, read as data                               | No program                            | Only when the remote has it: an ahead or diverged folder has no start, and every changed note is a conflict |
| The folder's `refs/remotes/origin/<branch>`, read as data             | No program; right for an ahead folder | Wrong for a diverged one that had fetched: the first version would undo what others pushed                  |

If the first way gives nothing (no answer in time, `git` refuses), the commit in `.git/HEAD` is used when the remote has it; else there is no start. The third is never used.

| The folder is                            | Then                                                                                                                                                                        |
| ---------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| even                                     | nothing to save, nothing to write                                                                                                                                           |
| behind                                   | the remote's changes are written into files that still are as they were                                                                                                     |
| ahead (commits never pushed)             | their content becomes one version and is pushed. Their messages stay in the folder's `.git`, until the user catches up there with the reset below (then only in its reflog) |
| diverged                                 | that one version is replayed on the remote's: merged where it can be, a conflict where it cannot                                                                            |
| dirty                                    | the edits are in that one version                                                                                                                                           |
| unrelated, or its history cannot be read | no start: equal files are equal, a file on one side only is kept, a file that differs is a conflict or, when binary, a copy                                                 |

**Nothing of the user's is overwritten**: these are `follow_worktree` and `replay` as they are. A conflict keeps the folder's text on disk and is counted in the status; a binary gets a copy, `Plan (conflict …).png`; an edit wins over a delete.

- **A failure never takes files back.** `host::undo` removes the files that still equal the last version, which is right for a clone into an empty vault and would delete the user's notes here. A vault that was not empty loses only the private repository, and keeps `ssh/`.
- A merge or a rebase under way in the folder (`MERGE_HEAD`, `rebase-merge`, `rebase-apply`, `CHERRY_PICK_HEAD`) stops the setup: "Finish the merge in this folder first." Its conflict markers would become a version.
- `core.autocrlf` is copied into the private repository's config, or a folder with Windows line ends would become one version that changes every note. Whether the engine then compares as Git does was **not checked**: the first test of the lane.

**Said once**, in the step and in `git.status` until dismissed: "Git commands you run in this folder don't see the server's versions. To catch up there: git fetch, then git reset origin/main." When the folder was ahead or diverged it goes on: "Your unpushed commits become one version." The branch is the folder's own, not always `main` `git pull` would not do: the files already hold the new text, so for that `.git` they are local changes, and Git stops "when local uncommitted changes overlap with files that git pull/git merge may need to update" ([git-merge](https://git-scm.com/docs/git-merge)). The reset, without `--hard`, changes no file.

If the folder is also the vault a desktop has open, both save the same edits. The second to sync finds them on the remote, and the replay drops a version that changes nothing.

### 9. Control commands (decided in auto mode, review)

One new command. The others gain fields. All answer `HostGitStatus`, keep the 10 second call, and start what takes longer on the feature's scope, as `git.setup` does.

```rust
/// `git.ssh.prepare`: makes the key when it is the server's, checks the mounted one, scans the host.
pub struct GitSshPrepareArgs {
    pub url: String,
    pub key: GitKeySource,
    /// Make another key also when this repository has one.
    pub new_key: bool,
}
pub enum GitKeySource { Made, Mounted }             // "made" | "mounted"

pub struct GitSetupArgs {
    // url, name, email, token_for_url: as they are
    /// How the remote is reached; absent: as it is now, or by the URL's scheme.
    pub auth: Option<GitAuth>,
    /// The fingerprints the user accepted, all those of the last scan ("SHA256:…").
    pub host_keys: Vec<String>,
}
pub enum GitAuth { Token, DeployKey, MountedKey }   // "token" | "deploy-key" | "mounted-key"

pub struct HostGitStatus {
    // what is there now
    pub auth: Option<GitAuth>,
    pub ssh: Option<HostGitSsh>,
    /// The SSH client is there. Absent: a server from before this decision.
    pub ssh_ready: Option<bool>,
    /// What runs now, for the progress rows.
    pub step: Option<HostGitStep>,                  // "key" | "host-key" | "read" | "write" | "sync"
    /// The kind of `error`, a word the UI switches on (`transport::Kind::name`).
    pub error_kind: Option<String>,
    /// What the mounted folder's own `.git` says, before and after it is linked.
    pub folder: Option<HostGitFolder>,
}
pub struct HostGitSsh {
    pub host: String,
    pub port: u16,
    /// The key in use, and the one that waits to be verified.
    pub key: Option<HostGitKey>,
    pub next_key: Option<HostGitKey>,
    pub scanned: Vec<HostKey>,                      // { algorithm, fingerprint }
    /// `known_hosts` holds exactly what was scanned last.
    pub host_key_accepted: bool,
    /// Read and write were both checked with the key in use.
    pub verified: bool,
}
pub struct HostGitKey {
    pub source: GitKeySource,
    pub public: String,
    pub fingerprint: String,
    /// The forge greeted it as an account's key (a mounted key on GitHub).
    pub opens_account: bool,
}
pub struct HostGitFolder { pub url: Option<String>, pub branch: Option<String> }
```

| Command             | Repeated                                                                                          | Refuses                                                                                                       |
| ------------------- | ------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `git.ssh.prepare`   | Same key, new scan. `new_key` makes a `next` once: while one waits it is answered, not made again | A URL that is not SSH; `mounted` with nothing mounted; no SSH client; another Git job running (`unavailable`) |
| `git.setup`         | As today. Checks, then syncs                                                                      | An SSH `auth` with an https URL and the reverse; no key; `host_keys` that are not the last scan's             |
| `git.sync`          | As today                                                                                          | An SSH remote that is not `verified`: "Add the deploy key first"                                              |
| `git.remote.remove` | As today, and `ssh/` goes                                                                         | As today                                                                                                      |

Budgets, each inside the scope: `ssh-keygen` 10 s, the scan 15 s, each half of the check 30 s. Until `verified` the ticker starts no sync (`sync::ready`), so a key nobody added yet gives no error every five minutes. `git.sync-attention` gains `HostKeyChanged`; the room's lines become "Git needs a new login. Set it in Writer." and "The Git server's host key changed. Check it in Writer."

**A server older than this** refuses unknown fields (`GitSetupArgs` is `deny_unknown_fields`). So `auth` is left out when absent and `host_keys` when empty, and a plain token setup sends what it sends today. The desktop knows before it offers the choice: `git.status` of a server that has this answers `ssh_ready: bool` (the client is in the image); a status without the field is an older server. It then offers "Token" only, with "Update the server to use a deploy key."

### 10. Security analysis

| Attack                                            | Defence                                                                                                                                                                                                                                                                |
| ------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The agent (uid 1000) reads the key                | A 0700 folder of uid 1001; the mounted original behind a root 0700 folder. The key's **path** is in `ssh`'s arguments, which every user of the container can read in `/proc`; the key itself is in no argument and no environment. No `ssh-agent`, so no socket to ask |
| It makes the host run another ssh command         | The private config is the host's; `core.sshCommand` and its like are refused and outranked; the environment starts empty; `-F /dev/null`                                                                                                                               |
| It plants an `ssh`, `ssh-keygen` or `ssh-keyscan` | Found only in folders that root or the host owns and nobody else may write; run by full path                                                                                                                                                                           |
| It changes `known_hosts` or the last scan         | Same 0700 folder                                                                                                                                                                                                                                                       |
| It points the remote elsewhere                    | The remote is in the private config. From a mounted clone the URL is shown and confirmed first. A deploy key opens nothing elsewhere                                                                                                                                   |
| It forges the mounted clone's history             | It can only move the start to an older commit the remote has. The difference is one visible version. See the conflicts below                                                                                                                                           |
| It writes a `.lfsconfig`                          | `lfs.url` and `lfs.pushurl` are pinned                                                                                                                                                                                                                                 |
| Something between the server and the forge        | The host key check, from the accepted key on; the published keys for the first time                                                                                                                                                                                    |
| A hostile or compromised forge                    | It gets a public key signature that is good for this one connection, and the notes, as with any remote. What it sends is applied by the sync's own rules (no `.git`, no path through a link)                                                                           |
| A desktop that is paired and later revoked        | It never had the private key. It knew the public half. It could have set another remote while it was paired, as today                                                                                                                                                  |
| A stolen data volume                              | The deploy key: read and write to this one repository, until the key is deleted on the forge. The UI says so. A stored token gives the same, or more. A mounted key is not in the volume                                                                               |
| A log or an error that shows a key                | `LogLevel=ERROR`; `sanitize`; the log redactor; no reply type has a field for a private key                                                                                                                                                                            |
| The user's forge login reaches the server         | It never does: the desktop calls the forge                                                                                                                                                                                                                             |

## Security conflicts recorded

The maintainer's rule of 2026-12-30: the better experience, and the conflict in writing.

| #   | Chosen                                                                                         | Safer, not taken                                       | Risk accepted                                                                                                                                    | What would reduce it                                                      |
| --- | ---------------------------------------------------------------------------------------------- | ------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------- |
| 1   | A key with no passphrase, that never ends                                                      | A passphrase, or a short-lived login from a GitHub App | Who reads the server's disk has the repository until the key is deleted                                                                          | A reminder with the key's age; a GitHub App                               |
| 2   | Write access from the start                                                                    | Read-only until asked                                  | On GitHub a write key ranks with a repository administrator, so it may pass a branch rule                                                        | A branch of its own for the server, merged by a person                    |
| 3   | A published host key is accepted by the same click as the sync                                 | A confirmation of its own                              | A wrong list in the app would be accepted unseen                                                                                                 | The release script; GitHub's list read live each time                     |
| 4   | "Trust it anyway" for a key the forge does not publish                                         | A refusal                                              | A user can accept an attacker's key; it gets the notes, not the private key                                                                      | Reading GitLab's and Codeberg's lists live                                |
| 5   | "Add it for me" uses the login the user has, which may open all their repositories             | A login only for deploy keys                           | A fault in this code has that login in its hands for one call                                                                                    | A fine-grained login asked for once                                       |
| 6   | A mounted personal key works, with a warning on GitHub and none elsewhere                      | Refusing it                                            | The server can then open every repository of the user                                                                                            | The same question for the other forges, once their greetings are captured |
| 7   | A mounted clone syncs, and its URL, branch and history are read from files the agent can write | Status only                                            | An agent that prepared the folder before the setup can propose another remote, which the user sees, or an older start, which becomes one version | Comparing with the desktop's remote, which the dialog does                |
| 8   | The host starts one `git` on the mounted clone, as the agent's user, to find where to start    | Reading ids as data only                               | What the folder's config makes `git` do, it does with the agent's rights: nothing the agent could not do. Its answer can be false, as in row 7   | Reading the commits with a parser of Writer's own                         |
| 9   | Two histories for one mounted folder                                                           | One, by writing the folder's `.git`                    | Confusing for who uses Git there by hand; no data at risk                                                                                        | A "Catch up this folder" action run as the folder's owner                 |
| 10  | Large files over SSH, sent where the forge says                                                | https only                                             | A forge can name another address for them                                                                                                        | Showing that address when it is on another host                           |

Not traded: the agent cannot read the key, the token, `known_hosts` or the private repository; host key checking is never off; the private half never leaves the server.

## Non-goals

- No personal key copied or sent, no agent forwarding from the desktop, no password login, no SSH certificates.
- No `ssh-agent` started, no passphrase asked for or kept.
- No new crate. No SSH of Writer's own.
- No SSH change on the desktop: it keeps the user's own setup.
- No writing in a mounted clone's `.git`, and no command that changes what was decided at setup.
- No GitHub App. It would give short-lived logins, and needs an app Writer registers and runs.
- No automatic registration on GitLab.

## Consequences

- Good: setting up sync is one address that is already filled in and one click, for a user signed in with `gh` or `fj`.
- Good: the server's access is one repository, and is taken away on the forge without touching the desktop.
- Good: a read-only key or token is found in seconds, before a download.
- Good: one parser where there were several, and one list of ssh's words.
- Good: a mounted folder is no longer a dead end.
- Bad: a new external program, whose words Writer reads. `classify` and its fixtures need upkeep.
- Bad: published host keys are data that ages. A stale list costs a question, not a broken sync.
- Bad: a key file means the container is made again.
- Bad: a mounted clone has two histories, and catching up by hand takes a command people do not know.
- Neutral: `servers.json` gains fields. Writer versions from before them refuse the file, as with every field added so far.
- Neutral: servers with a token change nothing.

Follow-ups: GitLab through `glab`; "Catch up this folder"; live lists for GitLab and Codeberg; the greetings of the other forges.

## Implementation Plan

Its own branch and pull request, after phase 12's lanes D (Git), E (setup) and I (image) are in. No dependency added.

### Order and paths

1. **The parser.** New `ST/git/remote_url.rs`; callers in `ST/git/{transport,signin,host}.rs`, `F/git/rust/{commands,cli}.rs`. No behaviour changes: every URL in today's tests answers as before.
2. **The transport.** New `ST/git/ssh.rs`, `ST/ssh_text.rs`. `ST/git/transport.rs` (`host_git`, `run_host_git`, `host_tool`, `classify`, `check_access`, the LFS pin), `ST/git/guard.rs`, `ST/git/location.rs` (the `ssh` folder, `remove_private`), `ST/git/state.rs` (`auth`, `verified`), `F/server/rust/remote_setup.rs` (reads `ssh_text`).
3. **The host.** `ST/control/{protocol,commands}.rs`, `F/git/rust/{host,sync}.rs`, `ST/git/{host,api}.rs`, the gateway's two lines for `git.sync-attention`.
4. **The mounted clone.** New `ST/git/folder_clone.rs`; `ST/git/{host,location,repo}.rs`: `location::of` answers `Private` for `Decided::Clone`; `setup` no longer answers `ONLY_SHOWN`; `Next` gains `Join`; `undo` runs only for a vault that was empty.
5. **The image and the mount.** `packaging/docker/entrypoint.sh`, `verify-container.sh`; `F/server/rust/{commands,store,update}.rs`: `RunShape.git_key`, `HostRecord.deploy_key`, `server_host_git_key`. `docker_run_args` has eight arguments: they become one struct. `openssh-client` itself comes with lane I.
6. **The desktop.** New `ST/git/{forge_hosts.rs,forge_hosts.json,deploy_keys.rs}`; `ST/git/{forge,github,forgejo}.rs` (`api`); new `F/server/rust/git_setup.rs`; new `F/server/web/components/git-step.tsx` if lane E did not make it, `server-section.tsx`, `target-facts.tsx` (the boundary line), `ipc.ts`; `F/server/feature.json`; `scripts/check-forge-host-keys.py`.
7. **Docs.** Spec §4.3, §5.1, §5.2, §5.5 and "On a server"; `apps/website/src/docs/server-on-another-machine.md` or a page beside it; the release checklist. The lead writes `CHANGELOG.md` and the index.

### Seams

```rust
// ST/git/remote_url.rs
pub enum Scheme { Https, Ssh, Git, File }
pub struct RemoteUrl { /* scheme, user, host, port, path, and the text as written */ }
impl RemoteUrl {
    pub fn parse(text: &str) -> Result<RemoteUrl, &'static str>;   // what a desktop takes
    pub fn for_server(text: &str) -> Result<RemoteUrl, &'static str>; // https or ssh, no login
    pub fn authority(&self) -> String;                             // lower case, port kept
    pub fn owner_repo(&self) -> Option<(&str, &str)>;
    pub fn display(&self) -> String;                               // host/owner/repo
    pub fn lfs_endpoint(&self) -> Option<String>;
}

// ST/git/ssh.rs
pub struct Files { /* the folder of decision 5 */ }
pub fn command(ssh: &Path, key: &Path, known_hosts: &Path) -> String;       // GIT_SSH_COMMAND
pub fn make_key(exec: &Exec, files: &Files) -> Result<PublicKey, TransportError>;
pub fn inspect(exec: &Exec, key: &Path) -> Result<PublicKey, TransportError>; // passphrase, unreadable
pub fn scan(exec: &Exec, url: &RemoteUrl) -> Result<Vec<HostKey>, TransportError>;
pub fn accept(files: &Files, fingerprints: &[String]) -> Result<(), TransportError>;
pub fn fingerprint(blob: &[u8]) -> String;

// ST/git/transport.rs
impl Exec { fn host_tool(&self, root: &Path, name: &str, args: &[&str]) -> Result<Command, TransportError>; }
impl Transport<'_> { pub fn check_access(&self, told: &dyn Fn(Access)) -> Result<(), TransportError>; }

// ST/git/folder_clone.rs
pub struct Facts { pub url: Option<RemoteUrl>, pub branch: Option<String>, pub autocrlf: Option<String> }
pub fn facts(root: &Path) -> Facts;                             // also the id in HEAD
pub fn history(root: &Path, spawner: Spawner) -> Vec<String>;   // Spawner::for_host(identity)
pub fn start(repo: &Repo, remote: &str, history: &[String]) -> Option<String>;

// ST/git/deploy_keys.rs, desktop only
pub trait Http: Send + Sync { /* one bounded request, so tests give a fake forge */ }
pub fn look(http: &dyn Http, at: &ForgeRepo<'_>, token: &str) -> Result<RepoFacts, KeyError>;
pub fn add(http: &dyn Http, at: &ForgeRepo<'_>, token: &str, title: &str, public: &str) -> Result<(), KeyError>;
pub fn remove(http: &dyn Http, at: &ForgeRepo<'_>, token: &str, public: &str) -> Result<(), KeyError>;

// F/server/rust/git_setup.rs: Tauri commands, each `async` through `commands::blocking`
server_git_defaults(webview) -> GitDefaults;   // the vault's remote in both forms, name, email, forge, pages
server_git_prepare(id, args) -> GitPrepared;   // git.ssh.prepare, with the published keys compared
server_git_key_add(id) -> KeyAdded;            // the forge's API
server_git_key_remove(id) -> KeyRemoved;
server_host_git_key(id, path: Option<String>);  // the mount; makes the container again
```

`server_git_defaults` reads through the core engine (`crate::git`), never through the `git` feature: a feature does not name another. On a bare host (no `SpawnIdentity`) `history` runs as the host's own user, which is the agent's there.

- **Patterns to follow:** `Exec::host_git` and `run_host_git`; `git.setup`'s start and poll; `Forge` entries for what differs by forge; `Recipe` for the container; `signin.rs` for the steps; `CopyButton`; `confirmAction` with a key per server.
- **Patterns to avoid:** a second runner or parser; a shell string with a value that did not go through `shell_quote`; an `if github` outside `ST/git/{github.rs,forge_hosts.*}`; a private key in a type that is serialised; opening the folder's `.git` with gix; a test that contacts a forge.
- **Configuration:** no setting. The mount target `/run/writer-mounts/git-key` is the only new contract.
- **Migration:** none. Mounted clones in a dev server get "Continue" in their row.

### Tests

There is no `sshd` in tests. **A fake `ssh`** in a temporary folder that the test's `Exec` searches: it writes its arguments and environment to a file, checks that the last argument is `git-upload-pack '<path>'` or `git-receive-pack '<path>'`, and starts that program on a bare local repository. Git's own tests do the same. It gives real fetches and pushes over the ssh code path, and it can answer as a forge does: publickey refused, read-only, host key changed, silence. Fake `ssh-keygen` and `ssh-keyscan` stand in where the machine has none; where it has them the real `ssh-keygen` makes the key. A fake `Http` is the forge.

What a fake cannot prove is listed last.

### Verification

Parser and transport:

- [ ] One table of URLs, good and bad, for `parse` and `for_server`; a source scan finds no other cut of a remote URL in `ST/git/`.
- [ ] The recorded `ssh` arguments are exactly the constant's, with a data folder that has a space and a quote in its name either working or refused by name.
- [ ] With an SSH remote the child's environment has `GIT_ALLOW_PROTOCOL=ssh`, no `SSH_AUTH_SOCK`, no `WRITER_GIT_*`; with an https one no `GIT_SSH_COMMAND`.
- [ ] `core.sshCommand`, `core.gitProxy`, `ssh.variant` and `lfs.ssh.*` in the private config each refuse the call on a host; a desktop vault with a global `core.sshCommand` syncs over https as before.
- [ ] An `ssh` in a folder the agent may write is not run.
- [ ] `classify`: host key unknown, host key changed, read-only, publickey refused and unreachable each have their own kind and none is `offline` but the last.
- [ ] A read-only key and a read-only token fail at "Write", and the bare repository is unchanged by the check.

Key and host key:

- [ ] A key is made once for a repository and again for another; modes are 0600 in 0700; the private half is in no reply, log or error (a sentinel).
- [ ] A passphrase, a missing and an unreadable mounted key give their own lines.
- [ ] A rotation that fails at "Write" leaves the old key syncing; one that succeeds deletes it.
- [ ] A failed first clone keeps `ssh/`.
- [ ] `git.setup` with fingerprints of an older scan is refused and `known_hosts` is unchanged; a changed host key sends nothing and "Check again" shows the new one.
- [ ] Published keys: all equal, one unknown, none published. GitHub's live list is asked only when they differ.
- [ ] `git.ssh.prepare` answers within the call's time while a scan hangs.

- [ ] A mount whose file is gone: "Key file" and an update fail with the line above, and "Token" then starts the server.
- [ ] A token setup sends no `auth` when it need not and never an empty `hostKeys`; a status without `sshReady` offers "Token" only.

Mounted clone, with real repositories:

- [ ] Even, behind, ahead, diverged, dirty, unrelated, shallow, and with a merge under way: the folder's `.git` is byte for byte unchanged, and every text the user had is on disk or in a copy.
- [ ] Behind by many commits gives no conflict.
- [ ] A failure at each step leaves every file of the folder.
- [ ] A forged `HEAD`, a `.git` that is a file, a link or a pipe, and an `origin` with a login, `ext::` or `file://` are each harmless.
- [ ] `git fetch` and `git reset origin/<branch>` in the folder leave `git status` clean and every file as it was. Before that, `git pull --ff-only` exits with an error that names the files the server changed, and changes nothing.
- [ ] A clone with `core.autocrlf=true` gives no version that changes every note.

Forge and UI:

- [ ] Add, add again, read-only replaced, no admin, organization policy, key in use, 401, a redirect, silence; the token is in no log, no argument and no message to the server.
- [ ] "Make a new key", "Remove remote" and "Remove server" remove the key Writer added or say which to delete.
- [ ] The dialog: each state of decision 2, a repeated click, Close while it works, the one check on focus, a server too old.
- [ ] The preset of decision 7 for each row, and the SSH alias.
- [ ] `RunShape.git_key` survives an update and a rollback, and `null` removes the mount.

Image (`verify-container.sh`): `ssh`, `ssh-keygen` and `ssh-keyscan` run; `ssh -G` takes every option; with a mounted key owned by uid 1000 and mode 0600, uid 1001 reads its copy and uid 1000 reads neither; an empty key file does not stop the server; a restart after the file was deleted, whatever Docker does, is written down.

Only a real forge shows (the maintainer's checks):

- [ ] GitHub, Forgejo and GitLab: the deploy keys page opens at the right place for a signed-in user.
- [ ] "Add it on GitHub for me" and "… on Forgejo for me" with an ordinary `gh auth login` and `fj auth login`.
- [ ] The dry-run push is refused for a read-only key on each forge.
- [ ] The words of a read-only key and an unknown key on each forge, saved as fixtures.
- [ ] A large file over SSH on GitHub and Forgejo.
- [ ] A repository of an organization that forbids deploy keys.

## Pros and Cons of the Options

### The server makes a deploy key

- Good, because the private half never travels and nothing of the user's is copied.
- Good, because it opens one repository and is deleted in one place.
- Bad, because its public half must reach the forge, which needs an administrator.
- Bad, because an organization may forbid deploy keys.

### A mounted key

- Good, because it fits who already makes keys for their machines.
- Good, because it is not in the data volume.
- Bad, because of its owner and mode, which need the entrypoint.
- Bad, because it may be a personal key.

### The desktop sends a private key

- Good, because there is nothing to do on the forge when the key is known there.
- Bad, because it makes a second copy of a secret, most likely a personal one.

### Agent forwarding from the desktop

- Good, because no key is on the server.
- Bad, because sync ends when the desktop sleeps, and the server can sign as the user while it does not.

### https with a token only

- Good, because it is built, and works where port 22 is closed or deploy keys are forbidden.
- Bad, because a token is made by hand, ends some day, and is often wider than one repository.

### Silent trust on first use, or no check

- Good, because nothing is shown.
- Bad, because the one moment that matters passes unseen; with no check, every moment.

### Copy and paste only, or the server adding the key

- Good (copy and paste), because no login is used. Bad, because it is five clicks on another site, and "write access" is easy to miss.
- Bad (the server), because the user's forge login would have to go there.

### Mounted clone: status only, or writing its `.git`

- Good (status only), because nothing of the folder is trusted. Bad, because the server then does not sync the vault it was given.
- Good (its `.git`), because there is one history. Bad, because the agent can swap a file of it for a link, and the host would write through that link into its own secrets.

## More Information

- **2026-12-31, what one user and `pass` change.** The maintainer: "Git should be able to use ssh deployment key like we decided, record that properly." The decision stands and is lane 4 of [phase 15](../../.agents/skills/writer-server-mode-campaign/references/phase-15-server-parity.md); phase 14 is folded into it. With [one user under s6-overlay](2026-12-31-run-the-server-image-under-s6-overlay-with-one-user.md) and [secrets in `pass`](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md):
  - "Readable by the host only" becomes **never a readable file**. The private half is in the server's secret store, not in `…/ssh/key`. `key.pub`, `known_hosts` and `scan.json` stay files. The new key that waits for its check is a second entry in the store.
  - "No `ssh-agent` runs" is reversed. `writer serve` starts one for one `git` call, with its socket in a 0700 folder, gives it the key on standard input (`ssh-add -`), names it to that call only (`IdentityAgent`, with `IdentitiesOnly` and the public half), and ends it with the call. Probed: with the file gone, the key cannot be read from `/proc`, but **any process of the same user that finds the socket can sign with the key** while the agent lives. It cannot take the key away. The gate refuses `ssh-add` and `ssh-agent` to the agent.
  - **The row "The agent (uid 1000) reads the key"** of the security analysis no longer holds as written: the store answers every process of the user ([secrets in `pass`](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md), section 5), so the shell gate's refusals are what is left.
  - A mounted key stays behind a root-only folder and is no longer copied to a file of the user's. The root script of the `writer` service opens it on a descriptor; `writer serve` reads it into memory. The user still sees neither the file nor the memory.
  - One secret is at most 2,048 bytes. A made Ed25519 key fits; a mounted RSA-4096 key is in memory only and does not need to.
  - `ssh-keygen` writes a file: the key is made in a 0700 folder on a tmpfs, stored, and the file removed.
- **2027-01-01:** the bullets "No `ssh-agent` runs" and "`ssh-keygen` writes a file" of that note are superseded by [hand a server's deploy key to Git in memory, with no ssh-agent](2027-01-01-hand-a-servers-deploy-key-to-git-in-memory-with-no-ssh-agent.md).
- Code that said otherwise, for the reader of the phase ADR: `HOST_NEEDS_HTTPS`, `ONLY_SHOWN`, `Decided::Clone` as `Kind::ReadOnly`, and "Not on a host: … `ssh`" in spec §5.5 are all changed by this decision.
- Revisit when: GitHub's or Forgejo's API for deploy keys changes; gix has an SSH transport that needs no program; the first request for more than one vault per server.
- Forge pages were read on 2026-12-30.
- **2026-12-31, as built (phase 15 lane 4), decision 3.2 (decided in auto mode, review).** What is accepted is exactly what was shown. The step lists every key the host presented, and the server stores only those. When one or more are not published by the forge, a native dialog names the unpublished ones, not the genuine one. The same accepted keys are not asked about again, and a check that starts by itself never asks.
- **2026-12-31, decision 8 is not built (decided in auto mode, review).** A mounted folder that is already a clone is still only read and shown, never synced: the lane's brief left it out. Listed in `TODOS.md`.
- **2027-01-01, a replacement never touches what works before it was checked (decided in auto mode, review).** A new token waits as `features.git.token-next`, and a made or mounted key waits beside the one in use. The desktop records a deploy key when it shows it, and keeps the record after the server is removed, until the key is off the forge or dismissed. A server from before this has one place for the token: the page sees that and uses the old name. A waiting token that the remote refused stays in the store until it is replaced, deleted or the remote is removed.
- **2027-01-01, a refused token is not kept (decided in auto mode, review).** This changes the last sentence of the note before. A later setup that brought no token took the refused one by itself, and could put it in the place of a working one. A waiting token whose login the remote refused (a 401) is now deleted; after any other failure it still waits, a 403 among them, where the remote knows the login and refuses the request. Only the token that was checked is taken or deleted, not one that was entered meanwhile. The token in use is then what a repeated setup would send, so a setup for another host than its own is refused until a token is entered for that host.
