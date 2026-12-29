#!/usr/bin/env bash
# Rebuild the Writer desktop app from the current checkout. The release path is the tag-triggered
# workflow (docs/releasing.md); this is the everyday local build. Local release builds run thin LTO
# with parallel codegen units for speed; CI ships the repo's fat-LTO profile.
#
#   bash scripts/rebuild.sh              release build + macOS .app/.dmg (updater artifacts off)
#   bash scripts/rebuild.sh --debug      debug build, binary only, no bundle (fast iteration)
#   bash scripts/rebuild.sh --frontend   frontend only (tsc + vp build, no Rust)
#   bash scripts/rebuild.sh --bundles app   pass an explicit --bundles list through to tauri
#   bash scripts/rebuild.sh --updater    keep updater artifacts (needs TAURI_SIGNING_PRIVATE_KEY)
#
# After a release build that made a .deb, the pacman package is rebuilt too when makepkg is
# installed (scripts/release.mjs pacman, the one recipe in packaging/arch/PKGBUILD.in).
#
# Dependencies are synced with `pnpm install --frozen-lockfile` before the build; it is a no-op
# when node_modules is current.
#
# Artifacts land under apps/desktop/src-tauri/target/{debug,release}/bundle/; the bare binary is
# apps/desktop/src-tauri/target/{debug,release}/writer-desktop.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
DESKTOP_DIR="$ROOT_DIR/apps/desktop"

MODE=release
BUNDLES=""
UPDATER=0

usage() {
  sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --debug) MODE=debug; shift ;;
    --frontend) MODE=frontend; shift ;;
    --bundles) BUNDLES="${2:-}"; shift 2 ;;
    --bundles=*) BUNDLES="${1#*=}"; shift ;;
    --updater) UPDATER=1; shift ;;
    -h | --help) usage; exit 0 ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

# The Rust toolchain lives in ~/.cargo/bin and the workspace CLIs in node_modules/.bin; neither is
# guaranteed to be on a non-login shell's PATH.
# Every local build is a dev build, never the release workflow: no release tag ref, so the app's
# version carries its commit (`0.16.0+<sha>`) and the server image tag defaults to `:dev`.
# `unset` keeps a stray value from the caller's shell out of the build.
unset WRITER_BUILD_VERSION

export PATH="$HOME/.cargo/bin:$ROOT_DIR/node_modules/.bin:$PATH"

# A pull can add a dependency (echarts, for one), and stale node_modules would fail the frontend
# build. Sync from the lockfile first: pnpm changes nothing when node_modules is already current.
if command -v pnpm >/dev/null; then
  echo "==> pnpm install --frozen-lockfile"
  (cd "$ROOT_DIR" && pnpm install --frozen-lockfile)
  echo
fi

command -v vp >/dev/null || {
  echo "error: vp not found — run 'pnpm install' at the repo root first" >&2
  exit 1
}

cd "$DESKTOP_DIR"

if [ "$MODE" = frontend ]; then
  echo "==> vp run build (frontend only)"
  vp run build
  echo
  echo "built: $DESKTOP_DIR/dist"
  exit 0
fi

# A local build should not need the updater signing key, so turn updater artifacts off unless the
# caller asked for them (the release workflow and scripts/distribute.sh sign them).
CONFIG_ARGS=()
if [ "$UPDATER" = 0 ]; then
  CONFIG_ARGS+=(--config '{"bundle":{"createUpdaterArtifacts":false}}')
fi

if [ "$MODE" = debug ]; then
  echo "==> tauri build --debug --no-bundle"
  vp exec tauri build --debug --no-bundle "${CONFIG_ARGS[@]}"
  echo
  echo "built: $DESKTOP_DIR/src-tauri/target/debug/writer-desktop"
  exit 0
fi

# Local speed (shipped artifacts come from CI, not this script): thin LTO with parallel codegen
# units instead of the repo's fat-LTO single-unit release profile, whose final crate runs one
# single-threaded LTO pass for minutes. Thin keeps the profile's opt-level=s and strip; the cost
# is some binary size. The updater path builds what CI signs, and CI itself (the e2e's
# build:app) must reuse the fat-LTO artifacts the bundle step just made — override locally only.
if [ "$UPDATER" = 0 ] && [ -z "${CI:-}" ]; then
  export CARGO_PROFILE_RELEASE_LTO=thin
  export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
fi

# Tauri appends to the bundle folder and never clears it, so an older version's artifacts (a
# second .deb, for one) stay beside the new build and `release.mjs pacman` then refuses two. Start
# from an empty folder so a build always leaves exactly its own artifacts.
BUNDLE_DIR="${CARGO_TARGET_DIR:-$DESKTOP_DIR/src-tauri/target}/release/bundle"
echo "==> clean $BUNDLE_DIR"
rm -rf -- "$BUNDLE_DIR"

BUNDLE_ARGS=()
if [ -n "$BUNDLES" ]; then
  BUNDLE_ARGS+=(--bundles "$BUNDLES")
  echo "==> tauri build --bundles $BUNDLES"
else
  echo "==> tauri build"
fi
vp exec tauri build "${BUNDLE_ARGS[@]}" "${CONFIG_ARGS[@]}"

# The pacman package is the .deb repacked (scripts/release.mjs pacman), never a second build:
# rebuild it when this build made a .deb (the default bundle set, or an explicit list with deb in
# it). Without makepkg (Arch) it is skipped rather than pulling the archlinux image through Docker
# on an everyday local build.
DEB_BUNDLED=1
if [ -n "$BUNDLES" ] && [[ ",$BUNDLES," != *",deb,"* ]]; then
  DEB_BUNDLED=0
fi
if [ "$DEB_BUNDLED" = 1 ] && compgen -G "$BUNDLE_DIR/deb/*.deb" >/dev/null; then
  echo
  if command -v makepkg >/dev/null; then
    echo "==> pacman package (scripts/release.mjs pacman)"
    node "$ROOT_DIR/scripts/release.mjs" pacman
  else
    echo "==> pacman package skipped: makepkg not installed"
    echo "    build it with: node scripts/release.mjs pacman   (uses Docker)"
  fi
fi

echo
echo "built: $BUNDLE_DIR"
