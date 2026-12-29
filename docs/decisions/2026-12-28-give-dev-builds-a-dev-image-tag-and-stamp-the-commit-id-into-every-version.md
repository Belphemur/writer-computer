---
status: accepted
date: 2026-12-28
decision-makers: Writer maintainers
---

# Give a dev build a dev tag and stamp the commit id into every build's version

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §5.1, §5.2, §5.3. Amends, and does not replace, [run Writer headless as a self-hosted server with a Matrix gateway and a desktop control channel](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md) and [guide remote Docker setup over SSH, update in place what the desktop set up](2026-12-26-guide-remote-docker-setup-over-ssh-and-update-in-place-what-the-desktop-set-up.md).

## Context and Problem Statement

The server image is built only on a `v*` tag push: `release.yml`'s `image` job pushes `ghcr.io/belphemur/writer-server:<version>` (never `latest`), and `image-publish.yml` moves `latest` when a stable release is published (`docs/releasing.md` §"Server image (Docker)"). A commit on the default branch gets no image at all. The desktop resolves its own image tag from `build_version()` (`apps/desktop/features/server/rust/commands.rs:1847`): the release workflow sets `WRITER_BUILD_VERSION` to the tag ref (`v0.16.0-rc.1` → `:0.16.0-rc.1`), while a dev build falls back to `CARGO_PKG_VERSION` (`0.16.0`) and asks for `ghcr.io/belphemur/writer-server:0.16.0` — a tag that may not exist yet (or is an older release). A local `docker build -t writer-server:dev` staged by hand (`docs/releasing.md:66-71`) is the only dev image there is.

And no build carries the commit it was built from: `writer --version` prints `env!("CARGO_PKG_VERSION")` (`src/writer_cli.rs:40`), `host.info`'s `version` is `env!("CARGO_PKG_VERSION")` (`src/serve/host.rs:230,352,521`), the logging line the same, and `app_version_of` reads `package_info().version` (`src/commands/ipc.rs:62`) — every one of them `0.16.0`, indistinguishable between two dev builds from different commits. The server update path compares those version strings (`src/version.rs`), so two dev desktop builds with the same `0.16.0` look identical to each other and to a server built from another commit.

The maintainer wants:

- a **dev image** built and pushed on every merge to the default branch, so a dev desktop has a matching server image;
- the **commit id inside every build's version** (all builds, not only dev ones);
- dev builds to use the dev image tag automatically; release builds keep using the release tag automatically (no user choice, no setting);
- `scripts/rebuild.sh`, CI and the release workflow to pass the same build version, and the new phase tracked in the campaign ledger and the skill.

This phase is a new phase of the server-mode campaign, appended as **Phase 11** (after Phase 10), not renumbering the spec's §9.2 list.

## Decision Drivers

- One value, one source: every place a build states its version must agree; the tag a build pulls and the tag the image workflow pushes must agree.
- A reproducible build identity: two builds of one commit state the same version; a server answers the commit it runs.
- A dev server must be updatable to a newer dev image, and a stable release must never prefer a dev image.
- Smallest surfaces: no new crate, no new dependency (`vergen` would be a new build-dependency; `build.rs` already exists), no setting, no user choice.

## Considered Options

1. **Dev image on default-branch pushes, version = `<cargo version>+<sha>` for every build, `:dev` tag only for dev builds** (chosen).
2. `:dev` pushed on default-branch pushes, version stays `CARGO_PKG_VERSION` (dev and release look the same in `writer --version` and `host.info`).
3. A new setting `server.dev_image` and a manual choice of image per server.
4. A separate `writer-server-dev` package name; `:dev` and `:latest` in one package.

## Decision Outcome

Chosen option 1, maintainer decisions of 2026-12-28 ("Option c", with the commit id in every build's version and dev/release resolving their tag automatically).

### The version string

- **`build_version()`** — the one source (`apps/desktop/src-tauri/src/version.rs`, new `pub fn build_version() -> &'static str` or in the existing `version.rs`):
  - a release build (the release workflow sets `WRITER_BUILD_VERSION` to the tag ref) → the tag ref verbatim with its `v` stripped (unchanged, `0.16.0-rc.1` / `0.16.0`);
  - a dev build → `<CARGO_PKG_VERSION>+<short sha>`, e.g. `0.16.0+1a2b3c4` (the shipped shape: `<cargo version>+<7-char sha>`; pinned by test; it MUST carry the commit id and MUST NOT be a prerelease suffix that the release tag grammar rejects — a `-` suffix is a prerelease to `version.rs::parse` and `:0.16.0-...` is a release tag namespace; the `+` build suffix is ignored by `parse`).
  - The commit id comes from a `build.rs` `cargo:rustc-env=WRITER_BUILD_COMMIT=<short sha>` (the common Rust pattern: `git rev-parse --short=7 HEAD` in `build.rs`, emitted as a `cargo:rustc-env` line; `vergen` does the same as a dependency, `build.rs` does it here with no crate added). The name is `WRITER_BUILD_COMMIT`, not `WRITER_GIT_SHA`: `git::vouch` reserves `WRITER_GIT_*` (its `vouch_tests` asserts a git child process's env carries no `WRITER_GIT_` at all, and cargo leaks `rustc-env` into the test process env). `build.rs` already runs for this crate (it writes plugin manifests) and re-runs on `cargo::rerun-if-changed=.git/HEAD` / `rerun-if-env-changed`. When the sha cannot be read (a tarball build, no git) the build is `0.16.0` (no suffix) — never a fabricated sha, and a test pins the no-git fallback.
- **Every version surface uses `build_version()`**, not `env!("CARGO_PKG_VERSION")`: `writer --version` (`writer_cli.rs:40`), `host.info`/control `app_version` (`serve/host.rs:230,352,521`, `commands/ipc.rs:62`), the startup log lines (`logging.rs:582`, `serve/cli.rs:408,422`), the telemetry `app_version` (`telemetry.rs:224`), the HTTP `User-Agent`s (`attachments.rs:531`, `plugin_http.rs:188`, `plugin_store.rs:104`) and `features/server`'s `build_version()` fallback (`commands.rs:1853`). The tests that assert `env!("CARGO_PKG_VERSION")` (`serve/cli.rs:750`, `control/tests.rs:1919`) are updated to the one function.
- **`version.rs` comparators** (`parse`, `compare`, `compare_release`, `is_older`, `is_later_release`, `is_same_release`): `compare` orders the `+build` suffix on a core/pre-release tie (`+aaa` before `+bbb`, a release above a dev build of the same core); only `compare_release`, `is_same_release` and `is_ahead` (`is_later_release`) ignore it (`parse` splits on `+`). The update rules: a server of the same `major.minor.patch` at an earlier dev commit is **older** (so a dev desktop offers the update) and a stable release is **newer** than a dev build of the same release (so a dev build is never preferred by a stable one). `is_same_release` already compares `compare_release` (core only), so it stays correct. Where `compare` returns `Equal` on two different shas, `is_older` must fall back to the sha ordering **only when both carry a build suffix** — a stated, tested rule, not an accident.

### The image tag

- **`server_image_for(build_version())`** (one function) returns:
  - release build → `ghcr.io/belphemur/writer-server:<release version>` (e.g. `:0.16.0-rc.1`, `:0.16.0`) — the tag the release workflow pushes, unchanged;
  - dev build (no `WRITER_BUILD_VERSION`) → `ghcr.io/belphemur/writer-server:dev` — the tag the new CI job pushes;
  - and a second tag `<release>+<sha>` or `:dev-<sha>` is pushed by the workflow for reproducibility (pinned pull), not used by the desktop default.
- **Dev/release detection is not a setting**: the build's `WRITER_BUILD_VERSION` (set by the release workflow only) is the discriminator; a dev build means "this build was not made by a release". No `cfg!(debug_assertions)` predicate (a locally built release binary is a dev build too).
- **Update logic** (`features/server/rust/update.rs`): `update_info` uses `this_version()` (now `build_version()`); with `:dev` the `release_of(image)` returns `Some("dev")`, and the update compares the _commit-stamped_ versions: a newer `0.16.0+sha2` on the same `0.16.0` is an available update (per the `version.rs` rule above), a stripped `:dev` image updates when the desktop's build is the same sha (no-op → "Up to date"). The remote's `:dev` tag is mutable: `Update::run` checks `is_same_release` (core version), which stays valid, and a re-pull of `:dev` on the same desktop build is skipped by the "no newer version" rule.

### The dev image workflow

- **`.github/workflows/dev-image.yml`** (new): `on: push: branches: [writer-computer-agents]` + `workflow_dispatch`; runs after `ci` (either `workflow_run: { workflows: [CI], types: [completed] }` with a `github.event.workflow_run.conclusion == 'success'` guard, or the same job shape inside `ci.yml` behind `github.ref == 'refs/heads/writer-computer-agents'`) so a red push never publishes a dev image. It builds the Linux `writer-desktop` binary (the same `setup-writer` action + `pnpm --filter desktop exec tauri build`, with `WRITER_BUILD_VERSION` unset so the version carries the `+sha` — `github.sha` in the build env), then builds and pushes `ghcr.io/belphemur/writer-server:dev` and `:dev-<short sha>` with the same `ldd` + `verify-container.sh` gates the release `image` job runs (share one reusable workflow definition, do not copy 40 lines of steps — DRY; extract `image` job steps to a `.github/actions/build-server-image` composite or a reusable workflow used by both `release.yml` and `dev-image.yml`).
- **`scripts/rebuild.sh`**: pass `WRITER_BUILD_VERSION` unset/`""` in the debug path and set it in the release path? No — the release path locally is a dev build (not the release workflow): keep it unset everywhere so the version is `0.16.0+<sha>` and the image tag defaults to `:dev`. The script must export the git sha / not set `WRITER_BUILD_VERSION`; verify the built binary's `writer --version`. `scripts/distribute.sh` (the macOS local fallback) keeps `WRITER_BUILD_VERSION` unset for the same reason (documented).
- **CI** (`ci.yml`): the Linux bundle job's `tauri build` also runs with `WRITER_BUILD_VERSION` unset → its `writer --version` is `0.16.0+<sha>`. Nothing else changes; the new dev image workflow reuses `ci`'s artifact or builds its own.
- **`docs/releasing.md`** §"Server image (Docker)": a `:dev` bullet (pushed on every green default-branch push, never `latest`, a dev desktop pulls it automatically, reproducible by `:dev-<sha>`, not a release). `SPECs/server-mode-spec.md` §5.1 image paragraph + §5.1 "Upgrade" rules note the dev tag and the `+sha` version.

### As built (2026-12-28)

The shipped shapes supersede the prose above where they differ:

- **The one dev/release discriminator** is `version::is_release_build()`/`release_ref` (`WRITER_BUILD_VERSION` trimmed and non-empty): never the rendered version string. `build_version()` states the release ref with its leading `v` stripped, else `<package version>+<short sha>`, else the plain package version.
- **The runtime default image** is `default_server_image()` = `server_image_for_build(build_version(), is_release_build())` (`:dev` for a dev build, the release tag otherwise). `server_image_for_release` (formerly `server_image_for`) is the explicit release-only helper; `SERVER_IMAGE_PREFIX` (`ghcr.io/belphemur/writer-server`) is the shared prefix `release_of` strips.
- **`Update::run` accepts the answered version through `answered_is_ours`**: a `:dev`/`:dev-<sha>` image accepts an answer that parses and is not older than this build (a newer core after a default-branch bump is recorded, an unparseable answer is refused), while release-tagged images keep `is_same_release`. A mutable `:dev` tag is always pulled again on update even when Docker has a cached copy (a plain start does not pull a cached image); a rollback names the updated `:dev` tag only for the tag `:dev` (not `:dev-<sha>`) and only when the old container was replaced.
- **The `dev-image.yml` `workflow_run` guard** requires `github.event.workflow_run.event == 'push'` and `github.event.workflow_run.head_repository.full_name == github.repository` beside the repository, conclusion and branch checks (pinned structurally in `apps/desktop/tests/release-script.test.ts`).

### As built (2026-12-29)

The server image publishing was ported from hand-rolled `docker login`/`docker build`/`docker push` shell steps to the standard Docker actions in the shared `.github/actions/build-server-image` composite: `docker/setup-buildx-action`, `docker/login-action`, `docker/metadata-action` and `docker/build-push-action`. The metadata action generates every tag (each input line as `type=raw,value=<tag>`) and the OCI labels, with an explicit `org.opencontainers.image.source=https://github.com/Belphemur/writer-computer` beside the `created`, `revision` and `version` defaults. A first build (`load: true`, `push: false`) puts the image in the daemon for the unchanged `ldd`, health and `verify-container.sh` gates; a second build (`push: true`) publishes it. Both builds share one GitHub Actions cache scope per image (`<image>-linux-amd64`). `image-publish.yml` logs in through `docker/login-action`; its pull/tag/push logic and the rule that the build path never pushes `latest` are unchanged.

### Consequences

- Good: a dev desktop build's default image matches the commit it was built from; a fresh `writer serve` answers the commit it runs; two dev builds are distinguishable in `writer --version`, `host.info`, the logs and telemetry.
- Good: release builds keep their exact image tag and update rules; dev builds use `:dev` with no setting to flip.
- Bad: `:dev` is a mutable tag — a running dev server can be ahead of a cached `:dev` image; the `:dev-<sha>` tag is the pinned fallback.
- Bad: every version test that asserted `CARGO_PKG_VERSION` changes; the telemetry `app_version` gains a `+sha` suffix (a dims/aggregation change, documented).
- Neutral: a build without `.git` (tarball) states the plain `CARGO_PKG_VERSION`; the `+sha` is a build stamp, not a release identifier.
- Neutral: `vergen` was not added; `build.rs` does the three `git rev-parse` lines itself.

## Implementation Plan

- **Affected paths**: `apps/desktop/src-tauri/build.rs` (emit `WRITER_BUILD_COMMIT`), `apps/desktop/src-tauri/src/version.rs` (`build_version`, the `+sha` comparator rule), `apps/desktop/src-tauri/src/writer_cli.rs`, `src/serve/host.rs`, `src/serve/cli.rs`, `src/logging.rs`, `src/telemetry.rs`, `src/commands/ipc.rs`, `src/attachments.rs`, `src/plugin_http.rs`, `src/plugin_store.rs`, `features/server/rust/commands.rs` (`server_image_for_release`/`default_server_image` dev/release branch, `SERVER_IMAGE_PREFIX`, `build_version` fallback), `features/server/rust/update.rs`, `.github/workflows/dev-image.yml` (new), `.github/workflows/ci.yml`, `.github/workflows/release.yml` (shared image build), `scripts/rebuild.sh`, `scripts/distribute.sh`, `docs/releasing.md`, `SPECs/server-mode-spec.md` §5.1/§5.3/§9.2, `apps/desktop/tests/release-script.test.ts` (workflow pins).
- **Dependencies**: none added (no `vergen`).
- **Patterns to follow**: one function for the version (`version::build_version`), one function for the image tag (`server_image_for`); tests pinned at the seam (`version.rs` unit tests, `server_image_for` tests, the workflow YAML pins in `release-script.test.ts`).
- **Patterns to avoid**: reading `env!("CARGO_PKG_VERSION")` directly at a new call site; a setting for dev vs release; duplicating the image-build steps in two workflows.

### Verification

- [ ] `writer --version` prints `0.16.0+<sha>` in a dev build and `0.16.0` (or `0.16.0-rc.1`) in a release build (unit tests in `version.rs`, `writer_cli.rs`).
- [ ] `server_image_for` returns `:dev` for a dev build and the release tag for a release build, pinned by tests (`features/server/rust/tests.rs`).
- [ ] A newer `+sha` on the same core is an available update; a stable release sorts above a dev build of the same core (`version.rs` + `update_tests.rs`).
- [ ] `dev-image.yml` pushes only on a successful `writer-computer-agents` push, runs the `ldd` + `verify-container.sh` gates before the push, and never pushes `latest` (pinned in `apps/desktop/tests/release-script.test.ts`).
- [ ] `docs/releasing.md` states the `:dev` rule and the `+sha` version.

## Pros and Cons of the Options

### 1. `:dev` image + `+sha` version + automatic tag (chosen)

- Good, because one source states the build's identity and its image tag.
- Bad, because a mutable `:dev` tag and a changed telemetry `app_version`.

### 2. `:dev` image with no `+sha` version

- Good, because no version code changes.
- Bad, because two dev builds are indistinguishable in `writer --version` / `host.info`, and the update path cannot tell which commit is newer.

### 3. A `server.dev_image` setting / manual choice

- Good, because it is explicit.
- Bad, because the maintainer asked for automatic dev/release resolution; a setting is a user decision the build can make itself.

### 4. Separate `writer-server-dev` package

- Good, because `:dev` and `:latest` cannot be confused.
- Bad, because it doubles the package metadata, the cleanup and the documentation; one package with a `:dev` tag is the maintainer's picture.

## More Information

- Decided by the maintainer on 2026-12-28: "Option c with also updating the scripts/rebuild.sh too and ci and also having the commit id inside the version for all builds but dev builds get the suffix as suggested. Dev builds use dev builds automatically and release build use release automatically also."
- The Rust convention for a commit stamp is a `build.rs` `cargo:rustc-env` line (`git rev-parse --short HEAD`); `vergen` is the crate that packages it — not added here, `build.rs` already runs.
- Not in this phase: host capability parity (ledger row 13, still pending); the two medium residuals of the review-23 `LAND` are follow-ups, not part of it.
