---
status: accepted
date: 2026-12-04
decision-makers: Writer maintainers
---

# Ship an Arch Linux package from the release .deb and publish writer-bin to the AUR

## Context and Problem Statement

Writer ships Linux builds as an AppImage, a `.deb` and a `.rpm`, all built from one `tauri build` on Ubuntu 26.04 (`docs/releasing.md`, ADR 2026-11-20). Arch Linux users install with `pacman`, and the AUR is where they look for a package that is not in the official repositories. On 2026-12-04 the user asked for a pacman package and, at the ADR intent gate, chose to automate publishing it to the AUR as well.

The constraint is that the Arch package must not become a second Linux build. A native `PKGBUILD` that compiles Writer would need the whole Rust/Tauri toolchain on Arch, would take as long as the existing Linux job, and could produce a binary that differs from the tested `.deb` (WebKitGTK, glibc, bundled resources). The in-app updater must also keep behaving as it does for the `.deb`/`.rpm`: the packaged binary carries Tauri's `DEB` bundle marker, so it shows "Update Available" with a **Download** button and leaves the install to the package manager (`src/updater.rs`).

## Decision Drivers

- One tested binary per release; the Arch package is a repack of the release `.deb`, never a second build.
- Arch users get a real pacman package on the download page and on the AUR, kept in step with the release automatically.
- One package recipe, so the release asset and the AUR cannot drift.
- Nothing published before the maintainer publishes the GitHub release (the asset URL does not exist while it is a draft).
- A failed AUR push is recoverable and never blocks the release itself.
- No secret in the repository; the AUR key lives only in GitHub Actions secrets.

## Considered Options

- **A. Repack the release `.deb` with `makepkg`** in an `archlinux:base-devel` container, attach the `.pkg.tar.zst` to the release, and push `writer-bin` to the AUR from a workflow that runs when the release is published.
- **B. A native `PKGBUILD` that builds Writer from source.** Rejected: a second Rust/Tauri build per release, a second dependency set and a binary that can diverge from the `.deb` the release verifies.
- **C. AUR only, no release asset.** Rejected: no direct pacman download on the website, and the AUR still needs the same recipe and hash; the release asset is the same work with one extra copy.
- **D. An official Arch repository (or Flatpak).** Out of scope: a repository needs hosting and signing infrastructure; Flatpak's sandbox conflicts with vault access, system `git` and the `claude` CLI (ADR 2026-11-20).

## Decision Outcome

Chosen: **A**, with the user's answer that AUR publishing is automated too.

1. **The package.** `writer-bin`, `pkgver` from the `.deb`'s `Version:`, `pkgrel=1`, `arch=('x86_64')`, `license=('GPL-3.0-only')` (the repository's `LICENSE`), `url="https://writer.computer"`. Runtime dependencies are `gtk3`, `webkit2gtk-4.1` and `libsoup3`, the direct `DT_NEEDED` libraries the binary names; there is no tray, libayatana or librsvg dependency. It `provides=('writer')` and `conflicts=('writer')`. `options=('!strip' '!debug')`: the Tauri binary is already stripped, and makepkg must not split a debug package.
2. **One recipe.** `packaging/arch/PKGBUILD.in` is the only package recipe. `package()` extracts the inner `data.tar.*` of the `.deb` with `bsdtar` into `$pkgdir` and creates `/usr/bin/writer` as a symlink to `writer-desktop`, the same link the `.deb` post-install script makes. The template carries `@VERSION@`, `@DEB@` (the file name makepkg keeps), `@SOURCE@` (a URL or the local file) and `@SHA256@`; `scripts/release.mjs` fills it for both consumers.
3. **The release asset.** The Linux build job runs `node scripts/release.mjs pacman` after `tauri build`; it finds the one `.deb` in the bundle, renders the recipe, copies the `.deb` beside it, computes its SHA-256 and runs `makepkg --noconfirm --clean --nodeps` in `archlinux:base-devel` (native `makepkg` is used when present, so an Arch machine works the same way). The `.pkg.tar.zst` lands in `target/release/bundle/pacman/`. It is a new asset in `apps/desktop/shared/release.json` (`id: "pacman"`, platform `linux-x86_64`, folder `pacman`, suffix `.pkg.tar.zst`), so `release.mjs collect` copies and uploads it, and the website links it as "Arch Linux" (a link, never a primary button: no OS detection distinguishes Arch from Ubuntu). A prerelease is skipped (makepkg allows no hyphen in `pkgver`, and the AUR gets stable releases only): the script prints a notice and the run continues. Building the pacman asset is no second Linux build: the same job and the same `.deb` payload.
4. **The AUR.** `.github/workflows/aur-publish.yml` runs on `release: types: [published]` (not while the draft is unpublished) and on `workflow_dispatch` with a `tag` input. It is skipped on forks and on prereleases, and a `workflow_dispatch` runs only from the release branch (`writer-computer-agents`), so the code that handles the key is always the repository's own release path. One concurrency group serializes all AUR publishes: two releases racing the same clone would push over each other. `node scripts/release.mjs aur --tag ... --repo ... --token ...` reads the published release, picks its `.deb`, checks that the asset's internal `Version:` is the tag's version, downloads it to compute the hash, renders the recipe with the asset's download URL as `source`, runs `makepkg --printsrcinfo` for `.SRCINFO`, clones `ssh://aur@aur.archlinux.org/writer-bin.git` (host key pinned to the ed25519 key whose fingerprint is published on the AUR home page), refuses to downgrade a newer published `pkgver`, commits only when `PKGBUILD`/`.SRCINFO` changed, and pushes `master`. The SSH key is the secret `AUR_SSH_PRIVATE_KEY`; its public half is registered on the maintainer's aur.archlinux.org account. Cloning `writer-bin` before the package exists succeeds with an empty repository (the AUR creates a package on its first push), so the first publish creates it and the workflow keeps it current afterwards.
5. **Updater.** No change. The packaged binary is the `.deb`'s `writer-desktop` with Tauri's `DEB` marker, so it takes the Package path (Download) instead of self-updating, exactly like the `.deb`/`.rpm`.
6. **Linux floor.** The Arch package carries the same binary, so it has the same glibc 2.43 floor as the other packages. Arch is rolling and satisfies it; this is not a new support claim for older distributions.

### Non-goals

- Building Writer from source on Arch, or a second Linux build lane.
- An official Arch repository (only the AUR), Flatpak, aarch64 Linux, or Windows.
- Publishing prereleases to the AUR (a stable release only).
- Changing how the app updates itself under pacman.

### Consequences

- Good: Arch users get a pacman package and `yay -S writer-bin` without a second build, and it is byte-for-byte the release `.deb`'s payload.
- Good: the release asset and the AUR are rendered from one recipe, so their version, dependencies and file layout cannot drift.
- Good: the AUR publish happens only after the maintainer publishes the release, and a failed push is a re-run of the workflow, not a failed release.
- Bad: the release grows by a second ~38 MB compressed package, and the release job pulls the `archlinux:base-devel` image (a minute or two).
- Bad: a one-time manual AUR setup (register the SSH public key on the AUR account, add the secret) is required before the first automated push; the workflow fails with that guidance when it has not been done. The first push creates the `writer-bin` package.
- Neutral: the package version is `<deb version>-1`, so a rebuild of the same release would need `pkgrel=2` by hand; the workflow does not bump it.
- Neutral: the package owns `/usr/bin/writer` (the `.deb` creates that link outside its payload), so pacman refuses the install when an unowned file is already at that path. The refusal is deliberate — the package never replaces a file it does not own — and removing the stray link (or `pacman -U --overwrite`) resolves it.

## Implementation Plan

- **Affected paths:**
  - `packaging/arch/PKGBUILD.in` (new): the one recipe.
  - `scripts/release.mjs`: `RELEASE_ASSETS`, `renderPkgbuild`, `parseControlVersion`, `debVersion`, `sha256`, `pickReleaseAsset`, the `makepkg` runner, `pacman` and `aur` subcommands.
  - `.github/workflows/release.yml`: the `Pacman package` step in the Linux build job, before `Collect the assets`.
  - `.github/workflows/aur-publish.yml` (new): `release: published` plus `workflow_dispatch`, secret `AUR_SSH_PRIVATE_KEY`.
  - `apps/desktop/shared/release.json`: the `pacman` asset.
  - `apps/website/src/release-assets.ts`, `apps/website/src/components/DownloadButton.tsx`: the `pacman` id, suffix, `allAt` and the "Arch Linux" link.
  - `apps/website/tests/latest-release.test.ts`, `apps/website/tests/download.test.ts`, `apps/desktop/tests/release-script.test.ts`: the asset, the link and the new helpers.
  - `README.md`, `docs/releasing.md`, `apps/website/src/llms.txt`, `apps/website/src/docs/open-a-folder.md`, `apps/website/src/routes/docs/index.tsx`, `CHANGELOG.md`, `TODOS.md`.
- **Dependencies:** none in the app. The build uses `archlinux:base-devel` (`makepkg`, `fakeroot`, `bsdtar`, `zstd`) in Docker; CI runners already have `ar`, `tar`, `git` and Node 22; the AUR's ed25519 host key is pinned in `scripts/release.mjs`, not scanned at run time. No new npm or Cargo package.
- **Patterns to follow:** `scripts/release.mjs` as the one tested place for release logic (it is already the `collect`/`manifest` implementation); `apps/desktop/shared/release.json` as the one source of asset facts; the Linux post-install link rule in `apps/desktop/src-tauri/linux/post-install.sh`; the `.deb`/`.rpm` updater behaviour in `src/updater.rs`.
- **Patterns to avoid:** a second `PKGBUILD` or a copy of the file layout in a script; hard-coded release URLs or versions outside `release.json`; publishing to the AUR on a draft or a prerelease; a source build; a secret in the repository or a log.
- **Configuration:** the secret `AUR_SSH_PRIVATE_KEY`, with its public key on the AUR account; the first push creates the `writer-bin` package. The image tag is `archlinux:base-devel` in `scripts/release.mjs`.
- **Tests:** unit tests for the template rendering, the SHA-256, control parsing, asset picking and the workflow/asset facts; the existing `collect`/`manifest` fixtures gain the pacman file; a local Docker run builds a real `.deb` into a `.pkg.tar.zst` and inspects it with `pacman -Qip`/`-Ql`.

### Verification

- [ ] `node scripts/release.mjs pacman` turns the release `.deb` into `writer-bin-<version>-1-x86_64.pkg.tar.zst` that `pacman -Qip` shows with `gtk3 webkit2gtk-4.1 libsoup3`, and `pacman -Ql` shows `/usr/bin/writer-desktop` and `/usr/bin/writer`.
- [ ] `release.mjs collect --platform linux-x86_64` copies the pacman file and `latest.json` still names only `darwin-aarch64` and `linux-x86_64`.
- [ ] The website's Arch Linux link points at the release's `.pkg.tar.zst`, and a release without one leaves the link on the release page without hiding the other packages.
- [ ] The published-release run pushes a `writer-bin` commit whose `PKGBUILD` source is the release `.deb` URL and whose `.SRCINFO` matches; a second run makes no commit.
- [ ] A draft, a prerelease, a fork or a missing secret fails with a message that names the fix, and no publish happens; a first publish creates `writer-bin`, a `pkgver` older than the published one is refused, and a `.deb` whose internal version is not the tag's is refused.
- [ ] `vp check`, `vp test`, `cargo test`, `cargo clippy`, `cargo fmt --check` and `node scripts/check-adr.cjs --dir docs/decisions` pass.

## More Information

- Related: ADR 2026-11-20 (Linux support: AppImage, `.deb`, `.rpm`, CI on Ubuntu 26.04) and ADR 2026-11-23 (release from CI on a version tag). `docs/releasing.md` holds the operational steps and the secrets table; the AUR package is `writer-bin`, not `writer`.
- The user's answer at the intent gate (2026-12-04): keep the package name `writer-bin` and also automate AUR publishing.
- The `.deb` payload was inspected on 2026-12-04: `debian-binary`, `control.tar.gz`, `data.tar.gz`; `data.tar.gz` holds `usr/bin/writer-desktop`, the desktop entry and the icons, and the `writer` link comes from the post-install script.
