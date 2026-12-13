#!/usr/bin/env node
// The release workflow's logic (.github/workflows/release.yml), in one tested place. Never inline
// shell JSON in the workflow; add a subcommand here instead.
//
//   check    --tag vX.Y.Z[-pre]       the tag names the version in tauri.conf.json, Cargo.toml and
//                                     package.json (prints version= and prerelease= for $GITHUB_OUTPUT)
//   notes    --version X.Y.Z          the CHANGELOG section of that version, to stdout
//   collect  --platform P --out DIR   copy the platform's release assets out of the bundle folder and
//                                     write DIR/P.platform.json (updater asset + signature)
//   manifest --dir DIR --tag T --repo OWNER/NAME --notes FILE
//                                     DIR/latest.json from every *.platform.json in DIR (which it
//                                     then deletes, so DIR holds only release assets); fails when
//                                     a required platform is missing
//   glibc    --binary FILE            fails when FILE needs a newer glibc than the floor
//   pacman   [--deb FILE] [--out DIR]  repack the built .deb into writer-bin's .pkg.tar.zst
//   aur      --tag T --repo OWNER/NAME [--token T]
//                                     render writer-bin from the published release's .deb and push
//                                     it to the AUR (the key is AUR_SSH_PRIVATE_KEY)
//
// The repository, the branch, the asset names and the glibc floor are facts of
// apps/desktop/shared/release.json, read here and by the website, the updater test and distribute.sh.
// The Arch package's one recipe is packaging/arch/PKGBUILD.in, rendered here for both consumers.
//
// Every function throws an Error whose message says what to fix; the CLI prints it and exits 1.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const TAURI_DIR = join(ROOT, "apps/desktop/src-tauri");
const BUNDLE_DIR = join(
  process.env.CARGO_TARGET_DIR ?? join(TAURI_DIR, "target"),
  "release/bundle",
);

/** The Arch package's one recipe; `renderPkgbuild` fills it for a release asset and for the AUR. */
const PKGBUILD_TEMPLATE = readFileSync(join(ROOT, "packaging/arch/PKGBUILD.in"), "utf8");

/** The image makepkg runs in when the host has none (CI is Ubuntu, not Arch). */
const MAKEPKG_IMAGE = "archlinux:base-devel";

/** The release facts every consumer reads (repository, branch, assets, glibc floor). */
export const RELEASE = JSON.parse(
  readFileSync(join(ROOT, "apps/desktop/shared/release.json"), "utf8"),
);

/** Platforms a release must carry, by the key `latest.json` uses. */
export const REQUIRED_PLATFORMS = [...new Set(RELEASE.assets.map((a) => a.platform))];

/** The shared file's assets by id (the `deb` one is the pacman package's source). */
export const RELEASE_ASSETS = Object.fromEntries(RELEASE.assets.map((a) => [a.id, a]));

/**
 * Per platform: the files that become release assets, as [bundle folder, suffix] and which of them
 * the updater downloads (it has a `.sig` next to it). Each pair must match exactly one file.
 */
export const PLATFORM_ASSETS = Object.fromEntries(
  REQUIRED_PLATFORMS.map((platform) => {
    const mine = RELEASE.assets.filter((a) => a.platform === platform);
    const updater = mine.find((a) => a.updater);
    return [
      platform,
      {
        files: mine.map((a) => [a.folder, a.suffix, a.id]),
        updater: [updater.folder, updater.suffix],
      },
    ];
  }),
);

const TAG = /^v(\d+\.\d+\.\d+)(-[0-9A-Za-z.-]+)?$/;

/** `v0.9.0` -> { version: "0.9.0", prerelease: false }; `v0.9.0-rc.1` -> prerelease. */
export function parseTag(tag) {
  const m = TAG.exec(tag ?? "");
  if (!m) {
    throw new Error(
      `Tag "${tag}" is not v<major>.<minor>.<patch> (an -rc.N style suffix is allowed).`,
    );
  }
  return { version: m[1], prerelease: m[2] !== undefined };
}

/** -1, 0 or 1: two dotted versions compared part by part, as numbers and not text. */
export function compareVersions(a, b) {
  const [x, y] = [a, b].map((v) => v.split(".").map(Number));
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const d = (x[i] ?? 0) - (y[i] ?? 0);
    if (d) return Math.sign(d);
  }
  return 0;
}

/** A version's `-rc.1` style suffix, or null. makepkg forbids a hyphen in pkgver, so a version
 *  with one is a prerelease the pacman package skips — the AUR gets stable releases only. */
export function prereleaseSuffix(version) {
  const m = /-(.+)/.exec(version);
  return m ? m[1] : null;
}

/** The `[package] version` of a Cargo.toml text. */
export function cargoVersion(toml) {
  const pkg = /^\[package\]\s*$([\s\S]*?)(?=^\[|(?![\s\S]))/m.exec(toml);
  const v = pkg && /^version\s*=\s*"([^"]+)"/m.exec(pkg[1]);
  if (!v) throw new Error("No [package] version found in Cargo.toml.");
  return v[1];
}

/** Every version file must equal the tag's version; one error names all the mismatches. */
export function checkVersions(tag, { tauriConf, cargoToml, packageJson }) {
  const { version, prerelease } = parseTag(tag);
  const found = {
    "apps/desktop/src-tauri/tauri.conf.json": JSON.parse(tauriConf).version,
    "apps/desktop/src-tauri/Cargo.toml": cargoVersion(cargoToml),
    "apps/desktop/package.json": JSON.parse(packageJson).version,
  };
  const wrong = Object.entries(found).filter(([, v]) => v !== version);
  if (wrong.length) {
    const lines = wrong.map(([file, v]) => `  ${file} is ${v}`).join("\n");
    throw new Error(
      `Tag ${tag} needs version ${version} in every version file, but:\n${lines}\n` +
        "Bump them in one commit (docs/releasing.md), then move the tag.",
    );
  }
  return { version, prerelease };
}

/** GitHub refuses a release body longer than this many characters. */
export const GITHUB_RELEASE_BODY_LIMIT = 125000;

/** The body of the `## <version>` section of a changelog (heading may carry a v, brackets, a date). */
export function changelogNotes(changelog, version) {
  const lines = changelog.split("\n");
  const heading = new RegExp(`^##\\s+\\[?v?${version.replace(/\./g, "\\.")}\\]?(\\s|$|-)`);
  const start = lines.findIndex((l) => heading.test(l));
  if (start < 0) {
    throw new Error(
      `CHANGELOG.md has no "## ${version}" section. Rename "## Unreleased" (or add the section) ` +
        "before tagging.",
    );
  }
  let end = lines.findIndex((l, i) => i > start && /^##\s/.test(l));
  if (end < 0) end = lines.length;
  const body = lines
    .slice(start + 1, end)
    .join("\n")
    .trim();
  if (!body) throw new Error(`The CHANGELOG.md section for ${version} is empty.`);
  const notes = `${body}\n`;
  if (notes.length > GITHUB_RELEASE_BODY_LIMIT) {
    throw new Error(
      `The CHANGELOG.md section for ${version} is ${notes.length} characters, over GitHub's ` +
        `release body limit of ${GITHUB_RELEASE_BODY_LIMIT}. Shorten the section.`,
    );
  }
  return notes;
}

/** Fill the one PKGBUILD template. `source` is a URL (the AUR) or the local .deb's name. */
export function renderPkgbuild({ version, deb, source, sha256 }) {
  const values = { "@VERSION@": version, "@DEB@": deb, "@SOURCE@": source, "@SHA256@": sha256 };
  let text = PKGBUILD_TEMPLATE;
  for (const [placeholder, value] of Object.entries(values)) {
    text = text.replaceAll(placeholder, () => value);
  }
  const left = /@[A-Z]+@/.exec(text);
  if (left) throw new Error(`The PKGBUILD template still has ${left[0]} after rendering.`);
  return text;
}

/** The SHA-256 of a file's bytes or a Buffer, hex: what the PKGBUILD's sha256sums carries. */
export function sha256(data) {
  return createHash("sha256").update(data).digest("hex");
}

/** The `Version:` line of a .deb control file. */
export function parseControlVersion(control) {
  const m = /^Version:\s*(\S+)\s*$/m.exec(control);
  if (!m) throw new Error("The .deb's control file has no Version.");
  return m[1];
}

/** The `Version:` of a .deb, read through ar and tar (on Ubuntu and Arch alike). */
export function debVersion(debPath) {
  const members = execFileSync("ar", ["t", debPath], { encoding: "utf8" }).trim().split("\n");
  const control = members.find((m) => m.startsWith("control.tar."));
  if (!control) throw new Error(`${debPath} has no control.tar.*: is it a .deb?`);
  const flag = { ".gz": "-z", ".xz": "-J", ".bz2": "-j", ".zst": "--zstd" }[
    control.slice(control.lastIndexOf("."))
  ];
  if (!flag) throw new Error(`Unsupported control compression in ${debPath}: ${control}`);
  const tar = execFileSync("ar", ["p", debPath, control]);
  return parseControlVersion(
    execFileSync("tar", [flag, "-xO", "control"], { input: tar, encoding: "utf8" }),
  );
}

/** The one release asset whose name ends in `suffix`; zero or several is an error. */
export function pickReleaseAsset(assets, suffix) {
  const found = (Array.isArray(assets) ? assets : []).filter(
    (a) => typeof a?.name === "string" && a.name.endsWith(suffix),
  );
  if (found.length !== 1) {
    throw new Error(`Expected exactly one *${suffix} release asset, found ${found.length}.`);
  }
  const asset = found[0];
  if (typeof asset.browser_download_url !== "string" || !asset.browser_download_url) {
    throw new Error(`The *${suffix} release asset has no download URL.`);
  }
  return asset;
}

/** Whether `name` is on PATH. */
function hasCommand(name) {
  try {
    execFileSync("sh", ["-c", `command -v ${name}`], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
}

/**
 * Run makepkg in `dir`: natively where it exists (Arch), else in archlinux:base-devel with the
 * caller's uid so the mounted folder stays writable. makepkg refuses root, so neither do we.
 */
function makepkg(dir, args, { capture = false } = {}) {
  if (typeof process.getuid !== "function") {
    throw new Error("Building the Arch package needs Linux (makepkg) or Docker on Linux.");
  }
  if (process.getuid() === 0) {
    throw new Error("makepkg refuses to run as root: run this as your user.");
  }
  const opts = capture ? { encoding: "utf8" } : { stdio: "inherit" };
  if (hasCommand("makepkg")) {
    return execFileSync("makepkg", args, { cwd: dir, ...opts });
  }
  if (!hasCommand("docker")) {
    throw new Error(
      "makepkg is not installed and Docker is not available: run this on Arch or install Docker.",
    );
  }
  const docker = [
    "run",
    "--rm",
    "-v",
    `${dir}:/work`,
    "-w",
    "/work",
    "--user",
    `${process.getuid()}:${process.getgid()}`,
    "-e",
    "HOME=/tmp",
    MAKEPKG_IMAGE,
    "makepkg",
    ...args,
  ];
  return execFileSync("docker", docker, opts);
}

/** Repack `debPath` (version `version`) into `outDir`; returns the .pkg.tar.zst's name. */
function buildPacman(debPath, version, outDir) {
  const deb = basename(debPath);
  const work = mkdtempSync(join(tmpdir(), "writer-pacman-"));
  try {
    writeFileSync(
      join(work, "PKGBUILD"),
      renderPkgbuild({ version, deb, source: deb, sha256: sha256(readFileSync(debPath)) }),
    );
    copyFileSync(debPath, join(work, deb));
    makepkg(work, ["--noconfirm", "--clean", "--nodeps"]);
    const built = only(work, ".pkg.tar.zst");
    rmSync(outDir, { recursive: true, force: true });
    mkdirSync(outDir, { recursive: true });
    copyFileSync(built, join(outDir, basename(built)));
    return basename(built);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

/** A published release's JSON, with the workflow token when there is one. */
async function githubRelease(repo, tag, token) {
  const url = `https://api.github.com/repos/${repo}/releases/tags/${encodeURIComponent(tag)}`;
  const response = await fetch(url, {
    headers: {
      Accept: "application/vnd.github+json",
      ...(token ? { Authorization: `Bearer ${token}` } : {}),
    },
  });
  if (!response.ok) throw new Error(`GitHub answered ${response.status} for ${url}.`);
  return response.json();
}

/** An asset's bytes. */
async function downloadAsset(url) {
  const response = await fetch(url, { redirect: "follow" });
  if (!response.ok) throw new Error(`GitHub answered ${response.status} downloading ${url}.`);
  return Buffer.from(await response.arrayBuffer());
}

/** aur.archlinux.org's ed25519 host key, pinned rather than trusted on first contact. Its
 *  fingerprint (SHA256:RFzBCUItH9LZS0cKB5UE6ceAYhBD5C8GeOBip8Z11+4) is published on the AUR home
 *  page and archlinux.org/news/aur-migration-new-ssh-hostkeys; a rotated or substituted key fails
 *  the run, and the constant changes only on purpose. */
const AUR_HOST_KEY =
  "aur.archlinux.org ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEuBKrPzbawxA/k2g6NcyV5jmqwJ2s+zpgZGZ7tpLIcN";

/** The ssh command for the AUR: the workflow's key, and only the pinned AUR host key trusted. */
function aurSsh(work, key) {
  const keyFile = join(work, "aur-key");
  writeFileSync(keyFile, key.endsWith("\n") ? key : `${key}\n`, { mode: 0o600 });
  const knownHosts = join(work, "known_hosts");
  writeFileSync(knownHosts, `${AUR_HOST_KEY}\n`);
  return {
    ...process.env,
    GIT_SSH_COMMAND:
      `ssh -i "${keyFile}" -o IdentitiesOnly=yes -o BatchMode=yes ` +
      `-o UserKnownHostsFile="${knownHosts}" -o StrictHostKeyChecking=yes`,
  };
}

/** Throws when the AUR's current pkgver is newer than `version`: a rerun of an older tag must
 *  not downgrade the package. An empty PKGBUILD (first publish) has nothing to compare. */
export function noDowngrade(pkgbuild, version) {
  const published = /^pkgver=(\S+)/m.exec(pkgbuild ?? "")?.[1];
  if (published && compareVersions(published, version) > 0) {
    throw new Error(
      `The AUR already has writer-bin ${published}; refusing to downgrade it to ${version}.`,
    );
  }
}

/** Render writer-bin from the published release's .deb and push it to the AUR. */
async function publishAur({ tag, repo, token, key }) {
  const { version, prerelease } = parseTag(tag);
  if (repo !== RELEASE.repo) {
    throw new Error(`writer-bin belongs to ${RELEASE.repo}; refusing to publish from ${repo}.`);
  }
  if (prerelease) throw new Error(`The AUR gets stable releases only: ${tag} is a prerelease.`);
  if (!key) throw new Error("AUR_SSH_PRIVATE_KEY is not set (docs/releasing.md).");
  const release = await githubRelease(repo, tag, token);
  if (release.draft) throw new Error(`${tag} is still a draft: publish it on GitHub first.`);
  if (release.prerelease)
    throw new Error(`The AUR gets stable releases only: ${tag} is a prerelease.`);
  const debSuffix = RELEASE_ASSETS.deb?.suffix;
  if (!debSuffix) throw new Error("apps/desktop/shared/release.json has no 'deb' asset.");
  const deb = pickReleaseAsset(release.assets, debSuffix);
  const work = mkdtempSync(join(tmpdir(), "writer-aur-"));
  try {
    // The published .deb is the payload: hash it and pin the recipe to the version inside it, so a
    // replaced or misplaced asset cannot advertise the tag's version.
    const debBytes = await downloadAsset(deb.browser_download_url);
    const debFile = join(work, deb.name);
    writeFileSync(debFile, debBytes);
    const payloadVersion = debVersion(debFile);
    if (payloadVersion !== version) {
      throw new Error(
        `The release's ${deb.name} is version ${payloadVersion}, not ${version}: ${tag} has the wrong .deb attached.`,
      );
    }
    const recipe = renderPkgbuild({
      version,
      deb: deb.name,
      source: deb.browser_download_url,
      sha256: sha256(debBytes),
    });
    const PKGBUILD = join(work, "PKGBUILD");
    writeFileSync(PKGBUILD, recipe);
    writeFileSync(join(work, ".SRCINFO"), makepkg(work, ["--printsrcinfo"], { capture: true }));
    const aur = join(work, "aur");
    const env = aurSsh(work, key);
    try {
      execFileSync(
        "git",
        [
          "-c",
          "init.defaultBranch=master",
          "clone",
          "ssh://aur@aur.archlinux.org/writer-bin.git",
          aur,
        ],
        { stdio: "inherit", env },
      );
    } catch {
      throw new Error(
        "Could not clone ssh://aur@aur.archlinux.org/writer-bin.git: check that the AUR_SSH_PRIVATE_KEY " +
          "public half is on the aur.archlinux.org account that owns writer-bin (docs/releasing.md).",
      );
    }
    // the downgrade check reads the AUR's recipe as cloned, before ours overwrites it
    // (after the copy it would compare the new version with itself and never refuse)
    const cloned = join(aur, "PKGBUILD");
    noDowngrade(existsSync(cloned) ? readFileSync(cloned, "utf8") : "", version);
    copyFileSync(PKGBUILD, join(aur, "PKGBUILD"));
    copyFileSync(join(work, ".SRCINFO"), join(aur, ".SRCINFO"));
    if (!execFileSync("git", ["status", "--porcelain"], { cwd: aur, encoding: "utf8" }).trim()) {
      console.log(`writer-bin ${version}-1 is already on the AUR.`);
      return;
    }
    const git = (...args) => execFileSync("git", args, { cwd: aur, stdio: "inherit", env });
    git("add", "PKGBUILD", ".SRCINFO");
    git(
      "-c",
      "user.name=Writer Release",
      "-c",
      "user.email=writer@writer.computer",
      "commit",
      "-m",
      `writer-bin ${version}-1`,
    );
    git("push", "origin", "master");
    console.log(`published writer-bin ${version}-1 to the AUR.`);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

/** The one file in `dir` ending in `suffix`; zero or several is an error naming the folder. */
function only(dir, suffix) {
  let names = [];
  try {
    names = readdirSync(dir).filter((n) => n.endsWith(suffix));
  } catch {
    // reported below
  }
  if (names.length !== 1) {
    throw new Error(`Expected exactly one *${suffix} in ${dir}, found ${names.length}.`);
  }
  return join(dir, names[0]);
}

/** Copy `platform`'s assets from `bundleDir` into `outDir`; returns the platform descriptor.
 *  A prerelease skips the assets marked `skipPrerelease` (the pacman package: makepkg allows no
 *  hyphen in pkgver, and the AUR gets stable releases only). */
export function collect(platform, bundleDir, outDir, { prerelease = false } = {}) {
  const spec = PLATFORM_ASSETS[platform];
  if (!spec)
    throw new Error(`Unknown platform "${platform}" (${Object.keys(PLATFORM_ASSETS).join(", ")}).`);
  mkdirSync(outDir, { recursive: true });
  for (const [folder, suffix, id] of spec.files) {
    if (prerelease && RELEASE_ASSETS[id]?.skipPrerelease) continue;
    const file = only(join(bundleDir, folder), suffix);
    copyFileSync(file, join(outDir, basename(file)));
  }
  const updater = only(join(bundleDir, spec.updater[0]), spec.updater[1]);
  const sigFile = `${updater}.sig`;
  const signature = readFileSync(sigFile, "utf8").trim();
  if (!signature) throw new Error(`${sigFile} is empty: is TAURI_SIGNING_PRIVATE_KEY valid?`);
  copyFileSync(sigFile, join(outDir, basename(sigFile)));
  const descriptor = { platform, asset: basename(updater), signature };
  writeFileSync(
    join(outDir, `${platform}.platform.json`),
    `${JSON.stringify(descriptor, null, 2)}\n`,
  );
  return descriptor;
}

/** The highest `GLIBC_x.y` version `objdump -T` lists, as a string, or null when it lists none. */
export function maxGlibc(objdump) {
  const versions = [...objdump.matchAll(/GLIBC_(\d+(?:\.\d+)*)/g)].map((m) => m[1]);
  if (!versions.length) return null;
  return versions.reduce((hi, v) => (compareVersions(v, hi) > 0 ? v : hi));
}

/** Throws when the binary's `objdump -T` text needs a glibc newer than `floor`. */
export function checkGlibc(objdump, floor = RELEASE.glibcFloor) {
  const top = maxGlibc(objdump);
  if (top === null) throw new Error("objdump -T listed no GLIBC_ symbol: is this a Linux binary?");
  if (compareVersions(top, floor) > 0) {
    throw new Error(
      `The binary needs glibc ${top}, above the floor ${floor} (apps/desktop/shared/release.json). ` +
        "Raise the floor and the docs that quote it (docs/releasing.md, README) on purpose, or build on an older base.",
    );
  }
  return top;
}

/** The Tauri updater manifest. Throws when a required platform is missing or twice present. */
export function mergeLatest({
  version,
  notes,
  pubDate,
  tag,
  repo,
  platforms,
  required = REQUIRED_PLATFORMS,
}) {
  const seen = new Set();
  const out = {};
  for (const p of platforms) {
    if (seen.has(p.platform)) throw new Error(`Platform ${p.platform} appears twice.`);
    seen.add(p.platform);
    if (!p.signature) throw new Error(`Platform ${p.platform} has no signature.`);
    out[p.platform] = {
      signature: p.signature,
      url: `https://github.com/${repo}/releases/download/${tag}/${encodeURIComponent(p.asset)}`,
    };
  }
  const missing = required.filter((r) => !seen.has(r));
  if (missing.length) {
    throw new Error(
      `latest.json would lack ${missing.join(", ")}: a platform build did not produce its assets.`,
    );
  }
  return { version, notes, pub_date: pubDate, platforms: out };
}

/** Write `dir/latest.json` from the `*.platform.json` descriptors in `dir`, then remove those
 *  descriptors: they are build plumbing, not release assets. */
export function writeManifest(dir, { tag, repo, notes, pubDate }) {
  const names = readdirSync(dir)
    .filter((n) => n.endsWith(".platform.json"))
    .sort();
  const manifest = mergeLatest({
    version: parseTag(tag).version,
    notes,
    pubDate,
    tag,
    repo,
    platforms: names.map((n) => JSON.parse(readFileSync(join(dir, n), "utf8"))),
  });
  writeFileSync(join(dir, "latest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  for (const n of names) rmSync(join(dir, n));
  return manifest;
}

function args(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i += 2) {
    if (!argv[i].startsWith("--") || argv[i + 1] === undefined)
      throw new Error(`Bad argument: ${argv[i]}`);
    out[argv[i].slice(2)] = argv[i + 1];
  }
  return out;
}

function need(a, ...names) {
  for (const n of names) if (!a[n]) throw new Error(`Missing --${n}`);
}

async function main(argv) {
  const [cmd, ...rest] = argv;
  const a = args(rest);
  const read = (p) => readFileSync(join(ROOT, p), "utf8");
  if (cmd === "check") {
    need(a, "tag");
    const { version, prerelease } = checkVersions(a.tag, {
      tauriConf: read("apps/desktop/src-tauri/tauri.conf.json"),
      cargoToml: read("apps/desktop/src-tauri/Cargo.toml"),
      packageJson: read("apps/desktop/package.json"),
    });
    console.log(`version=${version}`);
    console.log(`prerelease=${prerelease}`);
  } else if (cmd === "notes") {
    need(a, "version");
    process.stdout.write(changelogNotes(read("CHANGELOG.md"), a.version));
  } else if (cmd === "collect") {
    need(a, "platform", "out");
    const d = collect(a.platform, BUNDLE_DIR, resolve(a.out), {
      prerelease: a.tag ? parseTag(a.tag).prerelease : false,
    });
    console.log(`collected ${a.platform}: updater asset ${d.asset}`);
  } else if (cmd === "manifest") {
    need(a, "dir", "tag", "repo", "notes");
    const manifest = writeManifest(a.dir, {
      tag: a.tag,
      repo: a.repo,
      notes: readFileSync(a.notes, "utf8").trim(),
      pubDate: new Date().toISOString(),
    });
    console.log(`latest.json: ${Object.keys(manifest.platforms).join(", ")}`);
  } else if (cmd === "glibc") {
    need(a, "binary");
    const top = checkGlibc(execFileSync("objdump", ["-T", a.binary], { encoding: "utf8" }));
    console.log(`glibc: the binary needs ${top}, floor ${RELEASE.glibcFloor}`);
  } else if (cmd === "pacman") {
    const deb = a.deb ? resolve(a.deb) : only(join(BUNDLE_DIR, "deb"), ".deb");
    const version = debVersion(deb);
    if (prereleaseSuffix(version)) {
      console.log(
        `pacman: skipped, ${version} is a prerelease (makepkg allows no hyphen in pkgver; ` +
          "the AUR gets stable releases only)",
      );
    } else {
      console.log(
        `pacman: ${buildPacman(deb, version, resolve(a.out ?? join(BUNDLE_DIR, "pacman")))}`,
      );
    }
  } else if (cmd === "aur") {
    need(a, "tag", "repo");
    await publishAur({
      tag: a.tag,
      repo: a.repo,
      token: a.token ?? process.env.GITHUB_TOKEN,
      key: process.env.AUR_SSH_PRIVATE_KEY,
    });
  } else {
    throw new Error(
      "Usage: release.mjs check|notes|collect|manifest|glibc|pacman|aur (see the header of this file)",
    );
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch((err) => {
    console.error(`error: ${err.message}`);
    process.exitCode = 1;
  });
}
