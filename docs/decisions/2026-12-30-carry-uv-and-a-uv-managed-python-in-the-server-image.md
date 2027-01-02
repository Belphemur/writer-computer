---
status: accepted
date: 2026-12-30
decision-makers: Writer maintainers
---

# Carry uv and a uv-managed Python in the server image

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §5.1. Amends, and does not replace, the image contents of [run Writer headless as a self-hosted server with a Matrix gateway and a desktop control channel](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md). Builds on [run agent Python in a sandbox through Writer's MCP server](2026-11-30-run-agent-python-in-a-sandbox-through-writers-mcp-server.md) and settles point 5 of addendum 3 in [make the host feature plan complete](2026-12-30-make-the-host-feature-plan-complete-opencode-agent-skills-git-and-the-data-features-on-a-server.md).

## Context and Problem Statement

`ghcr.io/belphemur/writer-server` is the Docker image of `writer serve`, Writer without a window. In it the host process runs as uid 1001 (`writer-host`), and the coding agents and all they start as uid 1000 (`writer-agent`). It installs Ubuntu 26.04's `python3` (3.14.3) and no `uv`.

uv is Astral's Python package and version manager. Writer's Python sandbox (`apps/desktop/src-tauri/src/pysandbox/`) runs a script with uv when it finds it and with `python3` otherwise, and only uv installs a script's dependencies (`toolchain.rs`, `Error::NeedsUv`). So on a server a script that names a package is refused, and the Python is the distribution's until its next release.

The host feature plan now turns `agent`, `skills` and `python` on for servers, which makes both visible. The maintainer asked, on 2026-12-30:

> we need to be sure the docker image of the gateway contains UV using the UV provided docker images as source for getting the right binaries and always keeping up to date to latest version of python.

How does the image get uv and the latest Python, and keep both current, without two builds of one commit differing and without the agent being able to change them?

## Decision Drivers

- The source is uv's own published image (the maintainer's requirement).
- The newest stable Python arrives without anyone asking for it.
- The same commit gives the same uv and the same Python, whenever it is built.
- One Python in the image. With two, uv, the sandbox and the agent's shell can each choose another one.
- Nothing the agent runs can change uv or Python, and uv adds no path from uid 1000 to what uid 1001 owns.
- An update that does not work is stopped before it merges: Renovate's pull requests merge themselves on a green CI gate.

## Considered Options

Where uv comes from:

- **A1. Copy `uv` and `uvx` from `ghcr.io/astral-sh/uv` (chosen)**
- A2. Run uv's install script (`https://astral.sh/uv/install.sh`)
- A3. A distribution or PyPI package

How uv moves:

- **B1. An exact tag and digest, moved by Renovate (chosen)**
- B2. The `latest` tag

Which Python:

- **C1. The newest stable CPython the pinned uv knows, installed at image build (chosen)**
- C2. A Python version pinned beside uv's, with its own Renovate rule
- C3. Ubuntu's `python3`

## Decision Outcome

Chosen: **A1, B1 and C1**. The image has one pin, uv's, and Python follows from it.

A uv release carries its list of CPython builds, with their checksums, inside the binary. `uv python install` with no version takes the newest stable one on that list. So with uv pinned by digest the Python is fixed too, and a Renovate update of the uv line moves both. For uv 0.14.0 that is CPython 3.15.3, the newest stable release on python.org on 2026-12-30. The pin is also what keeps the Python moving: the build cache (`type=gha`) keeps the layer of an unchanged instruction, so the install runs again when the uv line above it changes (or the base image or the packages before it).

**What is in the image**

| What                | Where                                                         | Owner, mode                      |
| ------------------- | ------------------------------------------------------------- | -------------------------------- |
| `uv`, `uvx`         | `/usr/local/bin`                                              | root, 0755                       |
| CPython             | `/usr/local/share/uv/python` (`UV_PYTHON_INSTALL_DIR`)        | root, writable by root only      |
| `python3`, `python` | links in `/usr/local/bin`, first on every child's system PATH | root                             |
| uv's cache          | `/data/agents/home/.cache/uv` (uv's default from `HOME`)      | the agent's, made on first use   |
| `uv tool` programs  | `/data/agents/bin` (`UV_TOOL_BIN_DIR`)                        | the agent's, already on its PATH |

- Python is under `/usr` because both sandboxes already show `/usr` read-only to a script (`BWRAP_SYSTEM` in `policy.rs`, the read list in `landlock_sandbox.rs`), and `toolchain::prefix` accepts it.
- Ubuntu's `python3` is no longer installed, and no other package in the list depends on it. This matters: the sandbox makes its environments with `uv venv --python-preference system` (`pysandbox/run.rs`), which could choose `/usr/bin/python3`. On the built image it makes them from uv's Python.
- `UV_PYTHON_DOWNLOADS=never` at run time. Otherwise a project that asks for an older Python would download it into the agent's home, and uv prefers a managed Python to the one on PATH, so later runs would silently use the older one. A `uv run` that needs another version gets uv's own error, which names the setting; `uv python install` fails on the read-only folder.
- `UV_TLS_CA_STORE=system`: uv trusts what Git and curl trust in the image. The sandbox builds the environment of its own uv runs from nothing, so `network_vars` (`pysandbox/run.rs`) lets this variable through beside the proxy and certificate ones.
- A script finds `python3` by name wherever its interpreter is: a run's `PATH` starts with the interpreter's own folder, also when it runs on Python without uv (a skill update's script). Before, that run had `/usr/bin:/bin` only, where the image has no Python.

**How it moves.** Renovate reads the `COPY --from` line with its default `dockerfile` manager and opens an update in the repository's weekly window (Monday, 05:00 to 09:00 UTC). The new CI job `server-image` builds the Dockerfile's `runtime` stage, which needs no Writer binary, and runs the programs as both users. Green merges it, the push rebuilds `:dev`, and the next release tag carries it. A new CPython reaches the image once a uv release lists it.

**Non-goals.** Several Pythons in the image; a different order for the agent's tools (Writer still sends Python to `run_python`, and the shell rules are unchanged); Python on the desktop, where Writer installs nothing; uv updating itself.

### The OpenSSH client

The image also gets `openssh-client`. The maintainer, on 2026-12-30: "SSH agent should be present in the docker image and a SSH key could be mounted by the user if they want, there should be a path for configuring this done by the desktop." This record adds the package only. Accepting SSH remotes, the options Git runs `ssh` with and the desktop's setup step are a separate decision with its own record.

What this record fixes for it:

- OpenSSH's defaults are in force for every host: ask before trusting an unknown one, which fails when nobody can answer, and forward no agent. The image adds no setting and removes one: systemd's `/etc/ssh/ssh_config.d/20-systemd-ssh-proxy.conf`, which turns host key checking off for names like `vsock/2`. `verify-container.sh` reads the effective values, for such names too, and refuses an image that differs. No agent process is started.
- `ssh-keysign` loses its setuid bit. It serves host-based authentication, which nothing here uses. `ssh-agent` stays setgid `_ssh`, as Ubuntu ships it.

What it proposes, and does not build:

- The server's key lives at `/data/writer/ssh/id` and its known hosts at `/data/writer/ssh/known_hosts`: folder 0700, files 0600, owned by `writer-host` (1001). The agent cannot enter `/data/writer`.
- The user's file is not mounted there directly. `entrypoint.sh` runs `chown -R` on `/data/writer`, which would change the owner of the user's own key, or stop the start when the mount is read-only (both seen on the built image, with a plain file). It is not mounted anywhere the agent can reach either: on many Linux machines the user is uid 1000, which is the agent's uid, so a 0600 key would be readable by the agent. It needs a read-only mount below a folder that only root can enter, and a copy made by the entrypoint.

### Consequences

- Good, because a script on a server can use packages, and a skill with a `# /// script` block runs as it does on the desktop.
- Good, because there is one version to read and one line to update.
- Bad, because the image grows. Measured on a local amd64 build: uv 44 MB and CPython 128 MB on disk (its standard library is compiled to bytecode in the build, because no user of the image may write it later), about 62 MB of the download. Ubuntu's Python, 25 MB, goes; the SSH client adds 4 MB. The two steps add about 3 seconds to the build.
- Bad, because uv calls `--default`, which makes the `python3` and `python` links, experimental. If it changes, the `server-image` job fails.
- Bad, because the build downloads CPython from GitHub. uv checks its checksum; a failed download fails the build, and no image is pushed.
- Bad, because a new minor Python (3.16) arrives like any other update. A package without wheels for it yet then fails to install, as the sandbox builds nothing from source. If that hurts, install the earlier minor by name in the Dockerfile until the wheels exist.
- Bad, because a `uv tool` environment the agent made breaks on a new minor Python and is reinstalled with `uv tool upgrade --all --reinstall`. A patch update does not break it: uv links environments through a folder named after the minor version. The sandbox rebuilds its own environments (`envs::ready`).
- Neutral, because the agent could already run any program it downloads as uid 1000. uv adds convenience there and no permission.

## Implementation Plan

- **Affected paths**:
  - `packaging/docker/Dockerfile`: a `runtime` stage with everything but Writer's files, then the final stage. The uv `COPY`, the Python install, the four `UV_*` variables, `openssh-client` in and `python3` out.
  - `packaging/docker/verify-container.sh`: `programs_probe` (runs in the image, one line of facts), `assert_programs` (judges it), `verify_programs` (both users), the `--programs <image>` mode, and fixtures for all of it in `--self-check`.
  - `apps/desktop/src-tauri/src/pysandbox/run.rs`: the certificate variable and the run's `PATH` above, each with a test.
  - `.github/workflows/ci.yml`: the job `server-image`, in the gate's `needs`.
  - `renovate.json5`: comments only. The default managers, the weekly schedule and the automerge already apply.
  - `apps/desktop/tests/release-script.test.ts`: pins the form of the uv line, that no Python version is named, and the CI job.
  - `SPECs/server-mode-spec.md` §5.1 and `docs/releasing.md`.
- **Dependencies**: in the image only: `ghcr.io/astral-sh/uv:0.14.0` by digest, the CPython it installs (3.15.3), and Ubuntu's `openssh-client`. Each was approved by the maintainer in the words quoted above. No crate and no npm package.
- **Patterns to follow**: the `verify-container.sh` rules in `.agents/skills/writer-server-mode-campaign/references/host-writer-serve-pitfalls.md`: a check runs the program instead of reading its mode bits, and every assertion has a broken fixture. The "does this change touch it" step of the `linux-package` job.
- **Patterns to avoid**: a Python version anywhere in the Dockerfile; `uv:latest`; `curl … | sh`; a second Python from apt; an interpreter outside `/usr`; a `UV_*` variable that points the host at the agent's cache.
- **Configuration**: `UV_PYTHON_INSTALL_DIR`, `UV_TOOL_BIN_DIR`, `UV_TLS_CA_STORE`, `UV_PYTHON_DOWNLOADS`, all set in the image. No Writer setting.
- **Migration**: none. A server gets it when its image is updated. An environment the sandbox kept is built again when a new minor version left it without its Python.

### Verification

- [x] `sh packaging/docker/verify-container.sh --self-check` prints `OK: verify-container self-check`.
- [x] `docker build --target runtime --tag writer-server:runtime packaging/docker`, then `sh packaging/docker/verify-container.sh --programs writer-server:runtime`, passes. As uid 1000 and as uid 1001 it asserts that:
  - `uv --version` and `uvx --version` run;
  - `python3` is under `UV_PYTHON_INSTALL_DIR`, is 3.15 or newer, imports `ctypes`, `lzma`, `sqlite3` and `ssl`, and there is no `/usr/bin/python3`;
  - `uv run --offline --no-project python -c 'print(1)'` prints 1;
  - the sandbox's own calls work: `uv venv --python-preference system` makes an environment on that Python, and `uv pip install --no-build` puts a wheel in it;
  - a request for Python 3.12 is refused by the setting;
  - neither user can write `uv`, `uvx`, anything in the Python folder, or the folders they are in;
  - `ssh`, `ssh-keygen`, `ssh-keyscan` and `ssh-agent` run, `ssh-keysign` is not setuid, and `ssh -G` reports host key checking on and agent forwarding off, also for a `vsock%2` name.
- [ ] `verify-container.sh <image>` on the whole image passes, with those checks and with the agent's uv cache and tool folder in its own folders.
- [x] `git grep -n "python3" packaging/docker/Dockerfile` finds comments only, and the Dockerfile names no Python version.
- [x] The CI gate needs `server-image`, and `apps/desktop/tests/release-script.test.ts` passes.
- [ ] Renovate's dependency dashboard lists `ghcr.io/astral-sh/uv` under `packaging/docker/Dockerfile`.
- [ ] On a server, `run_python` with a dependency installs it and runs as uid 1000 (with the `python` lane of the host feature plan).

## Pros and Cons of the Options

### A1. Copy from uv's own image (chosen)

- Good, because it is the form uv's Docker guide documents, and the image is built and attested by uv's release workflow.
- Good, because Renovate tracks the line with no rule of ours.
- Bad, because the build depends on GHCR, which it already does for the push.

### A2. The install script

- Good, because it is the documented alternative and can name a version.
- Bad, because it runs a downloaded script as root in the build, and Renovate does not track it without a custom rule. Rejected for that.

### A3. A distribution or PyPI package

- Good, because apt or pip handles it like the other packages.
- Bad, because a distribution package follows the distribution's pace, and PyPI needs a Python before uv can install one. Neither is the source the maintainer named.

### B1. Exact tag and digest (chosen)

- Good, because a build can be repeated, and each move is a commit with a tested pull request.
- Bad, because the image is up to a week behind uv, and a new CPython waits for the uv release that lists it.

### B2. `latest`

- Good, because it needs no update pull request.
- Bad, because two builds of one commit can differ, nothing tests the new version before the build that ships it, and a bad uv release would block a Writer release. Rejected for that.

### C1. The newest CPython the pinned uv knows (chosen)

- Good, because there is one pin, and it cannot name a Python that this uv does not have.
- Good, because uv checks the download against the checksum in its own binary.
- Bad, because the Python version is not written in the Dockerfile. `verify-container.sh` holds a floor (3.15), and `python3 --version` in the image says which it is.

### C2. A pinned Python beside uv

- Good, because the version is readable in the Dockerfile.
- Bad, because it is a second pin for what uv's already decides. Renovate's Python source is python.org, so it would propose versions the pinned uv cannot install yet, and the two updates would fail each other. Rejected for that.

### C3. Ubuntu's `python3`

- Good, because it is small (about 25 MB installed) and gets Ubuntu's security updates.
- Bad, because it stays on 3.14 for the life of 26.04. It does not meet the requirement.

## More Information

- **2026-12-31.** The image has one user ([one user under s6-overlay](2026-12-31-run-the-server-image-under-s6-overlay-with-one-user.md)). uv and Python stay root's; "neither user can change them" reads "the user cannot".
- uv's guide, read on 2026-12-30: <https://docs.astral.sh/uv/guides/integration/docker/>.
- Revisit when a uv update fails `server-image` for more than two weeks, when uv makes the system certificate store its default (then `UV_TLS_CA_STORE` can go), or when servers need more than one Python.
