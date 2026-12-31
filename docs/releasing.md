# Releasing Writer

A release is a tag. Pushing `v<version>` runs `.github/workflows/release.yml`, which builds macOS arm64 and Linux x86_64 on GitHub's runners and leaves a **draft** release on `Belphemur/writer-computer`. You review the draft and publish it. Decision record: [ADR 2026-11-23](./decisions/2026-11-23-release-from-ci-on-a-version-tag-to-belphemur-writer-computer-for-macos-and-linux.md).

**Bump, changelog, tag, review the draft, publish.**

## 1. Bump the version

The version lives in four places that must agree (the workflow refuses a tag that does not match them):

1. `apps/desktop/src-tauri/tauri.conf.json` — `version`
2. `apps/desktop/src-tauri/Cargo.toml` — `[package].version`
3. `apps/desktop/package.json` — `version`
4. `apps/desktop/src-tauri/Cargo.lock` — refresh with `cargo update -p desktop --offline` from `apps/desktop/src-tauri/`

Patch bump for fixes, minor for new user-visible features, major for breaking changes or 1.0. Commit it alone (`Bump version to <version>`) so it reviews in isolation.

At build time the version a build reports (`writer --version`, the server's `host.info`, logs, telemetry, User-Agent) is the tag ref with its `v` stripped (`v0.16.0-rc.1` -> `0.16.0-rc.1`) in the release workflow, which sets `WRITER_BUILD_VERSION`; a dev build (`WRITER_BUILD_VERSION` unset: CI, `scripts/rebuild.sh`, `scripts/distribute.sh`) states `<version>+<short sha>` (e.g. `0.16.0+1a2b3c4`) and selects the `:dev` server image tag, while a release build keeps its release tag. That version is what the update check compares.

## 2. Changelog

Rename `## Unreleased` in `CHANGELOG.md` to `## <version>` (a date after it is fine: `## 0.9.0 - 2026-11-24`), and start a new empty `## Unreleased` above it. The draft's notes are that section verbatim, and the in-app update dialog shows them, so keep the bullets short and user-facing. The workflow fails before building when the section is missing or empty.

## 3. Check, push, tag

`vp check`, `vp test` and the Rust checks pass (CI runs them on Linux on every pull request and every push to `writer-computer-agents`; wait for it to be green on the commit you tag. The macOS checks run only when started by hand, Actions > CI > Run workflow, since 2026-12-15: macOS runners are kept for the release build). Then, from `writer-computer-agents`, with the commit pushed:

```sh
git tag v<version>
git push origin v<version>
```

The workflow rejects a tag that is not `v<version>` of the version files, or whose commit is not on `writer-computer-agents`. `v<version>-rc.1` style tags are allowed and produce a pre-release draft (the version files still say `<version>`).

## 4. Review the draft

The workflow's jobs: **Check the tag** (tag, version files, branch, changelog section, signing key secret), **Build** for each platform in parallel, **Build server image** (built, verified and pushed; see "Server image" below), **Draft release**, which waits for all of them: a desktop pulls the server image of its own version, so no draft appears without it. Expect roughly an hour. Open the draft URL from the run summary and confirm the assets: one file per entry of `assets` in [`apps/desktop/shared/release.json`](../apps/desktop/shared/release.json) (the updater ones with a `.sig`; the `pacman` one is the `.deb` repacked, never a second build), and `latest.json` naming `darwin-aarch64` and `linux-x86_64`. Nothing else should be there.

Edit the notes on GitHub if you want, then **Publish release**. Until you do, the in-app updater and the website's download button do not see it (the `latest` endpoint skips drafts and pre-releases).

## 5. Verify

- `https://github.com/Belphemur/writer-computer/releases/latest/download/latest.json` resolves to the new version.
- An installed older build (AppImage or macOS app) offers the update at next launch and verifies its signature. A macOS `writer` link made before 0.9.0 is broken (the binary is now `writer-desktop`): Settings > Command line says so, and Install repairs it. A `.deb`/`.rpm`/`pacman` install shows "Update available" with a download link instead of installing. Publishing the release also triggers [`aur-publish.yml`](../.github/workflows/aur-publish.yml), which pushes `writer-bin` to the AUR (see "Arch package" below); check that run is green.

## Secrets and settings

Repository secrets (Settings > Secrets and variables > Actions); no secret ever appears in the repository or a log:

| Secret                                                                                                                     | Needed             | What                                                                                                                                                                        |
| -------------------------------------------------------------------------------------------------------------------------- | ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `TAURI_SIGNING_PRIVATE_KEY`                                                                                                | yes                | The updater key (`~/.tauri/` on the maintainer's machine); its public half is `plugins.updater.pubkey` in `tauri.conf.json`.                                                |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`                                                                                       | if the key has one | Its password; leave unset for a passwordless key.                                                                                                                           |
| `WRITER_POSTHOG_KEY`                                                                                                       | no                 | Without it the build has telemetry off ([telemetry.md](./telemetry.md)).                                                                                                    |
| `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` | no                 | All six together switch macOS from ad-hoc signing to Developer ID signing and notarization. Any missing and the build is ad-hoc.                                            |
| `AUR_SSH_PRIVATE_KEY`                                                                                                      | for the AUR        | The private key whose public half is on the maintainer's aur.archlinux.org account (see "Arch package"). Without it the AUR workflow fails, after the release is published. |

**Ad-hoc macOS.** Until the Developer ID secrets exist the DMG is not notarized: the first launch needs right-click > Open (or `xattr -d com.apple.quarantine /Applications/Writer.app`). Say so in the release notes.

## Server image (Docker)

The self-hosted server image `ghcr.io/belphemur/writer-server` is built for x86_64 (amd64) only, from the Linux `writer-desktop` binary and [`packaging/docker/Dockerfile`](../packaging/docker/Dockerfile); s6-overlay starts its services, which are in [`packaging/docker/rootfs`](../packaging/docker/rootfs) (see SPECs/server-mode-spec.md §5.1). The shared action [`.github/actions/build-server-image`](../.github/actions/build-server-image/action.yml) uses the standard Docker actions (`docker/setup-buildx-action`, `docker/login-action`, `docker/metadata-action`, `docker/build-push-action`): the metadata action generates the tags and the OCI labels (including the `org.opencontainers.image.source` label pointing at this repository, plus the `created`, `revision` and `version` defaults), the first build loads the image so the action can check the `ldd` output, start it to run `writer serve health`, run `packaging/docker/verify-container.sh`, and only then the second build pushes the same tags and labels. Both builds share one GitHub Actions cache scope per image; the `Dockerfile` apt-installs the runtime libraries (no build toolchain is uploaded).

- **On a tag push** (`v0.9.0` or `v0.9.0-rc.1`), `release.yml`'s **Build server image** job pushes only the version-pinned tag, with the ref suffix verbatim (`0.9.0`, `0.9.0-rc.1`). It never pushes `latest`: the image is pullable before the draft release is published.
- **uv and Python in the image:** the one version to change is the `COPY --from=ghcr.io/astral-sh/uv` line of the Dockerfile (tag and digest). It also decides the Python. Renovate updates it weekly, and CI's **Server image programs** job builds the image without Writer's binary and runs uv, Python and `ssh` before that pull request can merge ([ADR](decisions/2026-12-30-carry-uv-and-a-uv-managed-python-in-the-server-image.md)).
- **s6-overlay and the Secret Service bridge in the image:** both are taken from their release by version and SHA-256 (the `ADD --checksum` lines). Renovate opens a pull request and never merges it: move the licence and source lines of the Dockerfile to the same version first (a test fails until they are), then read the project's release notes.
- **The seccomp profile for bubblewrap** ([`seccomp.json`](../packaging/docker/seccomp.json)) is Docker's own default and one rule. To follow a newer Docker, change the version and the checksum in [`make-seccomp.mjs`](../packaging/docker/make-seccomp.mjs) and run it.
- **An update from the last release** is checked by hand before a release: `sh packaging/docker/verify-container.sh --update-from ghcr.io/belphemur/writer-server:<last version> <new image>` starts the new image on the data of the old one, goes back, and goes forward again.
- **Dev image (`:dev`) on the default branch:** every green push to `writer-computer-agents` (after its CI run succeeds) runs [`dev-image.yml`](../.github/workflows/dev-image.yml), which builds the Linux binary and pushes `ghcr.io/belphemur/writer-server:dev` plus `:dev-<short sha>` for a pinned pull, through the same action and gates as the release image. Never `latest`; `:dev` is mutable and not a release. A dev desktop build (`0.16.0+<sha>`, `WRITER_BUILD_VERSION` unset) pulls `:dev` automatically; a release build keeps its tag (`:0.16.0-rc.1`, `:0.16.0`).
- **On `release: published`** (stable releases only; prereleases are skipped), [`image-publish.yml`](../.github/workflows/image-publish.yml) pulls the version tag, ensures it is present, and moves `latest` to it when it is the highest published stable version (a patch of an older line leaves `latest` where it is, and the run says so). It also runs from `workflow_dispatch` with a published `tag`, from `writer-computer-agents`.
- **Cleanup when a release is dropped:** delete the draft and drop the tag (`git tag -d v<version> && git push origin :refs/tags/v<version>`), then delete the GHCR version tag: the package `writer-server` → Manage versions → delete the version tagged `<version>` (or the API: `DELETE /users/Belphemur/packages/container/writer-server/versions/<id>` with `delete:packages`; the UI's "Delete version" does the same). A published release is not deleted without asking; see "When things go wrong".
- **Local development:** no image is built from an untagged commit for release; the hand-built image below uses the same `:dev` tag CI pushes (a published `:dev` is replaced by the next green default-branch push). To try the image locally, stage the release binary next to the Dockerfile and build from that folder:
  ```sh
  cp apps/desktop/src-tauri/target/release/writer-desktop packaging/docker/
  docker build -f packaging/docker/Dockerfile -t writer-server:dev packaging/docker
  docker run -d --name writer-server-dev --hostname writer-server --tmpfs /run:exec \
    -p 127.0.0.1:8443:8443 -v writer-data-dev:/data -v "$PWD/vault":/data/vault writer-server:dev
  docker exec --user writer-host:writer-agent writer-server-dev writer serve pair --data-dir /data/writer
  docker exec --user writer-host:writer-agent writer-server-dev writer serve health --data-dir /data/writer
  ```
  Delete `packaging/docker/writer-desktop` after building (it is not committed). Every `docker exec` names `--user writer-host:writer-agent`: a bare `docker exec` runs as root and leaves files in `/data/writer` owned by root.

## Linux requirements

Every Linux package (AppImage, `.deb`, `.rpm`, `pacman`) is built on Ubuntu 26.04, so the binary links that release's glibc: it runs on glibc 2.43 or newer (the Ubuntu 26.04 era) and needs WebKitGTK 2.40 or newer at run time. An older distribution cannot use any of them: the `.deb`/`.rpm`/`pacman` do not help, they carry the same binary. A build step prints the highest `GLIBC_` symbol the binary needs (`scripts/release.mjs glibc`, `objdump -T`) and fails when it is above `glibcFloor` in [`apps/desktop/shared/release.json`](../apps/desktop/shared/release.json), the one place the floor is kept; raising it is a decision, and this section and the README's Install list change with it. Supporting older distributions means building on an older base, which is not planned.

## The shared release file

[`apps/desktop/shared/release.json`](../apps/desktop/shared/release.json) holds the facts several places need: the repository, the release branch, the glibc floor and the assets of a release (id, platform, bundle folder, file suffix, which one the updater downloads). `scripts/release.mjs`, `scripts/distribute.sh`, `release.yml`, the website (`vite.config.ts`, `src/release-assets.ts`) and a test in `updater.rs` read it; `ci.yml`'s `branches:` cannot, and a test pins it to the file. Change a fact there, never in a second place.

## Package scripts

The `.deb`/`.rpm` post-install script (`src-tauri/linux/post-install.sh`) links `/usr/bin/writer` to `writer-desktop` only when that name is free or already our link; `apps/desktop/tests/linux-package-scripts.test.ts` runs it against a temporary folder. CI checks that the built packages carry it. The pacman package recreates the same link in its `package()` (no install script). Installing a real package on a real distribution (including over a foreign `writer`) is a manual check: `bash scripts/linux-container.sh bundle`, then `dpkg -i` in a container.

## Arch package (pacman and the AUR)

`writer-bin` is the Arch package: a repack of the release's `.deb`, never a second Writer build (ADR [2026-12-04](./decisions/2026-12-04-ship-a-pacman-package-and-publish-writer-bin-to-the-aur.md)). One recipe, [`packaging/arch/PKGBUILD.in`](../packaging/arch/PKGBUILD.in), is rendered by `scripts/release.mjs` for both consumers.

- **Release asset.** The Linux job runs `node scripts/release.mjs pacman` after `tauri build`. It reads the `.deb`'s `Version:` (through `ar` and `tar`), copies the `.deb` beside the recipe, runs `makepkg --noconfirm --clean --nodeps` (natively on Arch, else in `archlinux:base-devel` with Docker) and leaves `writer-bin-<version>-1-x86_64.pkg.tar.zst` in `target/release/bundle/pacman/`, which `collect` uploads. Arch users download it on the website ("Arch Linux").
- **AUR.** `aur-publish.yml` runs on `release: published` (a draft has no downloadable `.deb`) and from `workflow_dispatch` with a `tag` input — dispatch it from `writer-computer-agents`; other refs are skipped. One concurrency group serializes AUR publishes. `node scripts/release.mjs aur` checks the release's `.deb` is the tag's version, hashes it, renders `PKGBUILD` with the asset URL as `source`, writes `.SRCINFO` with `makepkg --printsrcinfo`, clones `ssh://aur@aur.archlinux.org/writer-bin.git` (host key pinned to the AUR's published ed25519 fingerprint), refuses to downgrade a newer published package, and pushes `master` only when something changed. Prereleases and forks are skipped.
- **One-time setup** (before the first automated push; the workflow fails with this guidance until it is done):
  1. Generate a dedicated, passphrase-less key (CI cannot type one): `ssh-keygen -t ed25519 -C writer-aur -f ~/.ssh/writer-aur`.
  2. Add the `.pub` to your [aur.archlinux.org](https://aur.archlinux.org) account's SSH keys.
  3. Put the private key in the `AUR_SSH_PRIVATE_KEY` repository secret.

  The first push creates the `writer-bin` package (cloning a package that does not exist yet returns an empty repository). Re-running `aur-publish.yml` is safe: an unchanged package makes no commit.

## When things go wrong

- **The check job fails.** Nothing was built. The message says what to fix (version mismatch, branch, changelog section, missing secret). Fix it, commit, then move the tag: `git tag -f v<version> && git push -f origin v<version>` (only for a tag whose release was never published).
- **A build fails.** Fix on the branch, commit, move the tag as above; the workflow reruns from the start. Re-running one job from the Actions page also works when the cause was the runner.
- **"Could not create the draft" because the release exists.** An earlier run got that far. Delete the draft on GitHub (never a published release without asking first: users may already be updating from it), then re-run the `Draft release` job.
- **You decide not to publish.** Delete the draft, then drop the tag: `git tag -d v<version> && git push origin :refs/tags/v<version>`.
- **The version was wrong after publishing.** Stop and ask; do not delete a published release.

## Appendix: local release (macOS arm64 only)

`scripts/distribute.sh` (`pnpm distribute`) is the fallback when CI cannot be used. It builds, Developer ID signs, notarizes and uploads a draft for macOS arm64 only, so its `latest.json` lacks `linux-x86_64`: prefer the workflow, and use this only knowing the Linux updater then finds nothing.

It needs a `.env` at the repo root with `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID`, `TAURI_SIGNING_PRIVATE_KEY` (a path to the key), optionally `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, and `WRITER_POSTHOG_KEY` (or `WRITER_RELEASE_WITHOUT_TELEMETRY=1`). Draft user-facing notes into a file, then:

```sh
./scripts/distribute.sh --notes-file /tmp/release-notes.md
```

Pre-flight: it refuses unless you are on `writer-computer-agents` with a clean tree that is a fast-forward of `origin/writer-computer-agents` and the tag does not exist. Then it pushes the branch, builds (`tauri build --bundles app,dmg`), signs, notarizes, staples, writes `latest.json` for `darwin-aarch64`, creates the **draft** on `Belphemur/writer-computer` with the DMG, the updater tarball and `latest.json`, and tags and pushes `v<version>`. Review and publish as in step 4. If notarization fails, report Apple's log to the maintainer; do not retry blindly.

## Not covered

Windows, aarch64 Linux (the website sends such visitors to the releases page), Flatpak, an apt/dnf repository, an official Arch repository (only the AUR), rolling back a published release (escalate to the maintainer).
