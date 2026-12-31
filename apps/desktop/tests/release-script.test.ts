import { createHash } from "node:crypto";
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { execFileSync } from "node:child_process";
import { afterEach, describe, expect, test } from "vite-plus/test";
import { parse as parseYaml } from "yaml";

// scripts/release.mjs is the release workflow's logic (ADR 2026-11-23): the tag/version check,
// the changelog notes, the asset collection and the latest.json merge.
const ROOT = join(import.meta.dirname, "../../..");
const release = await import(join(ROOT, "scripts/release.mjs"));

// A tag list as a workflow/action input carries it: one tag per line.
const parsedTags = (value: string) =>
  value
    .split("\n")
    .map((tag) => tag.trim())
    .filter(Boolean);
const latestTagLine = /(^|\n)\s*latest\s*($|\n)/;
const carriesLatestTag = (value: unknown): boolean => {
  if (typeof value === "string")
    return value === "latest" || value.includes(":latest") || latestTagLine.test(value);
  if (Array.isArray(value)) return value.some(carriesLatestTag);
  if (value && typeof value === "object") return Object.values(value).some(carriesLatestTag);
  return false;
};

const normalizedCondition = (expr: string) => expr.replace(/\s+/g, " ").trim();

/** Whether the first `(` of `s` matches its last `)`, so the pair wraps the whole expression. */
const hasEnclosingParens = (s: string): boolean => {
  if (!s.startsWith("(") || !s.endsWith(")")) return false;
  let depth = 0;
  for (let i = 0; i < s.length; i += 1) {
    if (s[i] === "(") depth += 1;
    else if (s[i] === ")") {
      depth -= 1;
      if (depth === 0 && i < s.length - 1) return false;
    }
  }
  return depth === 0;
};

const stripOuterParens = (expr: string): string => {
  let s = normalizedCondition(expr);
  while (hasEnclosingParens(s)) s = s.slice(1, -1).trim();
  return s;
};

/** Splits a boolean condition at `operator` where parenthesis depth is zero. */
const splitTopLevel = (expr: string, operator: "&&" | "||"): string[] => {
  const s = normalizedCondition(expr);
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < s.length; i += 1) {
    const ch = s[i];
    if (ch === "(") depth += 1;
    else if (ch === ")") depth -= 1;
    else if (depth === 0 && s.startsWith(operator, i)) {
      parts.push(stripOuterParens(s.slice(start, i)));
      start = i + operator.length;
      i += operator.length - 1;
    }
  }
  parts.push(stripOuterParens(s.slice(start)));
  return parts;
};

/**
 * Structural check of `dev-image.yml`'s job guard: two top-level `||` arms; the workflow_run arm is
 * the exact `&&` conjunction of its required terms (no `||`, no negation or extra term); the
 * dispatch arm is the guarded dispatch condition. Returns a reason on mismatch, `null` when valid.
 */
const devImageGuardProblem = (expr: string, branch: string): string | null => {
  const arms = splitTopLevel(expr, "||");
  if (arms.length !== 2) return `expected two top-level || arms, got ${arms.length}: ${expr}`;
  const [workflowRunArm, dispatchArm] = arms;
  if (workflowRunArm.includes("||")) return `workflow_run arm has a ||: ${workflowRunArm}`;
  const terms = splitTopLevel(workflowRunArm, "&&");
  const expected = [
    "github.repository == 'Belphemur/writer-computer'",
    "github.event_name == 'workflow_run'",
    "github.event.workflow_run.event == 'push'",
    "github.event.workflow_run.head_repository.full_name == github.repository",
    "github.event.workflow_run.conclusion == 'success'",
    `github.event.workflow_run.head_branch == '${branch}'`,
  ];
  const sameTerms =
    terms.length === expected.length &&
    new Set(terms).size === expected.length &&
    expected.every((term) => terms.includes(term));
  if (!sameTerms) return `workflow_run terms differ: ${JSON.stringify(terms)}`;
  const dispatch = `github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/${branch}'`;
  if (dispatchArm !== dispatch) return `dispatch arm differs: ${dispatchArm}`;
  return null;
};

const files = (version: string) => ({
  tauriConf: JSON.stringify({ version }),
  cargoToml: `[package]\nname = "desktop"\nversion = "${version}"\nedition = "2021"\n\n[dependencies]\nserde = { version = "1" }\n`,
  packageJson: JSON.stringify({ version }),
});

describe("tag and version check", () => {
  test("a tag equal to every version file passes", () => {
    expect(release.checkVersions("v0.9.0", files("0.9.0"))).toEqual({
      version: "0.9.0",
      prerelease: false,
    });
  });

  test("a -rc tag is a prerelease of the file version", () => {
    expect(release.checkVersions("v0.9.0-rc.1", files("0.9.0"))).toEqual({
      version: "0.9.0",
      prerelease: true,
    });
  });

  test("a mismatch names every file that disagrees", () => {
    const f = { ...files("0.9.0"), packageJson: JSON.stringify({ version: "0.8.0" }) };
    expect(() => release.checkVersions("v0.9.0", f)).toThrow(
      /apps\/desktop\/package\.json is 0\.8\.0/,
    );
    expect(() => release.checkVersions("v0.9.1", files("0.9.0"))).toThrow(
      /tauri\.conf\.json is 0\.9\.0/,
    );
  });

  test("a tag that is not a version is refused", () => {
    expect(() => release.checkVersions("0.9.0", files("0.9.0"))).toThrow(/not v<major>/);
    expect(() => release.checkVersions("v1.2", files("1.2.0"))).toThrow(/not v<major>/);
  });

  test("the repository's own version files agree with each other", () => {
    const read = (p: string) => readFileSync(join(ROOT, p), "utf8");
    const version = JSON.parse(read("apps/desktop/src-tauri/tauri.conf.json")).version;
    expect(
      release.checkVersions(`v${version}`, {
        tauriConf: read("apps/desktop/src-tauri/tauri.conf.json"),
        cargoToml: read("apps/desktop/src-tauri/Cargo.toml"),
        packageJson: read("apps/desktop/package.json"),
      }),
    ).toMatchObject({ version });
  });
});

describe("changelog notes", () => {
  const log =
    "# Changelog\n\n## Unreleased\n\n- next\n\n## 0.9.0 - 2026-11-24\n\n- one\n- two\n\n## 0.8.0\n\n- old\n";

  test("returns the body of the version's section only", () => {
    expect(release.changelogNotes(log, "0.9.0")).toBe("- one\n- two\n");
    expect(release.changelogNotes(log, "0.8.0")).toBe("- old\n");
  });

  test("accepts [v0.9.0] headings", () => {
    expect(release.changelogNotes("## [v0.9.0] (today)\n\n- x\n", "0.9.0")).toBe("- x\n");
  });

  test("a missing or empty section fails", () => {
    expect(() => release.changelogNotes(log, "0.10.0")).toThrow(/no "## 0\.10\.0" section/);
    expect(() => release.changelogNotes("## 0.9.0\n\n## 0.8.0\n- a\n", "0.9.0")).toThrow(/empty/);
  });

  // The notes carry a trailing newline, so the body is limit - 1 characters at the edge.
  const section = (chars: number) => `## 0.9.0\n\n${"x".repeat(chars)}\n\n## 0.8.0\n- a\n`;

  test("a section over GitHub's body limit fails, naming size and limit", () => {
    const limit = release.GITHUB_RELEASE_BODY_LIMIT;
    expect(limit).toBe(125000);
    expect(() => release.changelogNotes(section(limit), "0.9.0")).toThrow(
      new RegExp(`is ${limit + 1} characters.*limit of ${limit}.*Shorten the section`),
    );
  });

  test("a section just under the limit passes", () => {
    const limit = release.GITHUB_RELEASE_BODY_LIMIT;
    expect(release.changelogNotes(section(limit - 1), "0.9.0")).toHaveLength(limit);
  });
});

describe("latest.json merge", () => {
  const platforms = [
    { platform: "darwin-aarch64", asset: "Writer.app.tar.gz", signature: "SIG-MAC" },
    { platform: "linux-x86_64", asset: "Writer_0.9.0_amd64.AppImage", signature: "SIG-LINUX" },
  ];
  const base = {
    version: "0.9.0",
    notes: "n",
    pubDate: "2026-11-24T00:00:00Z",
    tag: "v0.9.0",
    repo: "Belphemur/writer-computer",
  };

  test("names both platforms with the release download URLs and signatures", () => {
    expect(release.mergeLatest({ ...base, platforms })).toEqual({
      version: "0.9.0",
      notes: "n",
      pub_date: "2026-11-24T00:00:00Z",
      platforms: {
        "darwin-aarch64": {
          signature: "SIG-MAC",
          url: "https://github.com/Belphemur/writer-computer/releases/download/v0.9.0/Writer.app.tar.gz",
        },
        "linux-x86_64": {
          signature: "SIG-LINUX",
          url: "https://github.com/Belphemur/writer-computer/releases/download/v0.9.0/Writer_0.9.0_amd64.AppImage",
        },
      },
    });
  });

  test("a missing platform fails", () => {
    expect(() => release.mergeLatest({ ...base, platforms: platforms.slice(0, 1) })).toThrow(
      /lack linux-x86_64/,
    );
    expect(() => release.mergeLatest({ ...base, platforms: platforms.slice(1) })).toThrow(
      /lack darwin-aarch64/,
    );
  });

  test("an unsigned or duplicated platform fails", () => {
    expect(() =>
      release.mergeLatest({
        ...base,
        platforms: [{ ...platforms[0], signature: "" }, platforms[1]],
      }),
    ).toThrow(/no signature/);
    expect(() => release.mergeLatest({ ...base, platforms: [...platforms, platforms[0]] })).toThrow(
      /twice/,
    );
  });
});

describe("collect", () => {
  const dirs: string[] = [];
  afterEach(() => {
    for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
  });

  function bundle(layout: Record<string, string>) {
    const dir = mkdtempSync(join(tmpdir(), "writer-release-"));
    dirs.push(dir);
    for (const [path, body] of Object.entries(layout)) {
      mkdirSync(join(dir, "bundle", path, ".."), { recursive: true });
      writeFileSync(join(dir, "bundle", path), body);
    }
    return { bundle: join(dir, "bundle"), out: join(dir, "out") };
  }

  const linux = {
    "appimage/Writer_0.9.0_amd64.AppImage": "img",
    "appimage/Writer_0.9.0_amd64.AppImage.sig": "SIG\n",
    "deb/Writer_0.9.0_amd64.deb": "deb",
    "rpm/Writer-0.9.0-1.x86_64.rpm": "rpm",
    "pacman/writer-bin-0.9.0-1-x86_64.pkg.tar.zst": "zst",
  };

  test("copies the linux assets and describes the updater one", () => {
    const { bundle: b, out } = bundle(linux);
    expect(release.collect("linux-x86_64", b, out)).toEqual({
      platform: "linux-x86_64",
      asset: "Writer_0.9.0_amd64.AppImage",
      signature: "SIG",
    });
    expect(readdirSync(out).sort()).toEqual([
      "Writer-0.9.0-1.x86_64.rpm",
      "Writer_0.9.0_amd64.AppImage",
      "Writer_0.9.0_amd64.AppImage.sig",
      "Writer_0.9.0_amd64.deb",
      "linux-x86_64.platform.json",
      "writer-bin-0.9.0-1-x86_64.pkg.tar.zst",
    ]);
  });

  test("copies the macOS dmg and the updater tarball", () => {
    const { bundle: b, out } = bundle({
      "dmg/Writer_0.9.0_aarch64.dmg": "dmg",
      "macos/Writer.app.tar.gz": "tar",
      "macos/Writer.app.tar.gz.sig": "SIG-MAC",
    });
    expect(release.collect("darwin-aarch64", b, out).asset).toBe("Writer.app.tar.gz");
    expect(readdirSync(out)).toContain("Writer_0.9.0_aarch64.dmg");
  });

  test("a prerelease skips the pacman asset (makepkg allows no hyphen in pkgver)", () => {
    const { bundle: b, out } = bundle(linux);
    expect(release.collect("linux-x86_64", b, out, { prerelease: true })).toEqual({
      platform: "linux-x86_64",
      asset: "Writer_0.9.0_amd64.AppImage",
      signature: "SIG",
    });
    expect(readdirSync(out).sort()).toEqual([
      "Writer-0.9.0-1.x86_64.rpm",
      "Writer_0.9.0_amd64.AppImage",
      "Writer_0.9.0_amd64.AppImage.sig",
      "Writer_0.9.0_amd64.deb",
      "linux-x86_64.platform.json",
    ]);
  });

  test("a missing bundle, a missing or empty signature all fail", () => {
    const { "deb/Writer_0.9.0_amd64.deb": _deb, ...noDeb } = linux;
    const a = bundle(noDeb);
    expect(() => release.collect("linux-x86_64", a.bundle, a.out)).toThrow(/exactly one \*\.deb/);
    const { "appimage/Writer_0.9.0_amd64.AppImage.sig": _sig, ...noSig } = linux;
    const b = bundle(noSig);
    expect(() => release.collect("linux-x86_64", b.bundle, b.out)).toThrow();
    const c = bundle({ ...linux, "appimage/Writer_0.9.0_amd64.AppImage.sig": "\n" });
    expect(() => release.collect("linux-x86_64", c.bundle, c.out)).toThrow(/is empty/);
    expect(() => release.collect("windows", c.bundle, c.out)).toThrow(/Unknown platform/);
  });
});

describe("the Arch package recipe", () => {
  test("renders the one template, for a release asset and for the AUR alike", () => {
    const recipe = release.renderPkgbuild({
      version: "0.9.0",
      deb: "Writer_0.9.0_amd64.deb",
      source: "https://example.invalid/Writer_0.9.0_amd64.deb",
      sha256: "abc123",
    });
    expect(recipe).toContain("pkgname=writer-bin");
    expect(recipe).toContain("pkgver=0.9.0");
    expect(recipe).toContain(
      'source=("Writer_0.9.0_amd64.deb::https://example.invalid/Writer_0.9.0_amd64.deb")',
    );
    expect(recipe).toContain("sha256sums=('abc123')");
    expect(recipe).toContain('ln -sf writer-desktop "$pkgdir/usr/bin/writer"');
    expect(recipe).not.toMatch(/@[A-Z]+@/);
  });

  test("the shared file names the .deb the pacman package repacks", () => {
    expect(release.RELEASE_ASSETS.deb).toMatchObject({ folder: "deb", suffix: ".deb" });
    expect(release.RELEASE_ASSETS.pacman).toMatchObject({
      folder: "pacman",
      suffix: ".pkg.tar.zst",
      skipPrerelease: true,
    });
  });

  test("hashes bytes and parses a control file's Version", () => {
    expect(release.sha256(new TextEncoder().encode("abc"))).toBe(
      "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    );
    expect(release.parseControlVersion("Package: writer\nVersion: 0.9.0-1\n")).toBe("0.9.0-1");
    expect(() => release.parseControlVersion("Package: writer\n")).toThrow(/no Version/);
  });

  test("compares versions as numbers and reads a prerelease suffix", () => {
    expect(release.compareVersions("2.9", "2.34")).toBe(-1);
    expect(release.compareVersions("2.34", "2.34")).toBe(0);
    expect(release.compareVersions("2.35", "2.34")).toBe(1);
    expect(release.prereleaseSuffix("0.9.0")).toBeNull();
    expect(release.prereleaseSuffix("0.9.0-rc.1")).toBe("rc.1");
  });

  test("refuses to downgrade the AUR, and accepts the same or older pkgver", () => {
    expect(() => release.noDowngrade("pkgver=0.13.0\npkgrel=1\n", "0.12.0")).toThrow(
      /already has writer-bin 0\.13\.0.*downgrade.*0\.12\.0/,
    );
    expect(() => release.noDowngrade("pkgver=0.12.0\n", "0.13.0")).not.toThrow();
    expect(() => release.noDowngrade("pkgver=0.13.0\n", "0.13.0")).not.toThrow();
    expect(() => release.noDowngrade("", "0.13.0")).not.toThrow();
  });

  test("picks the one release asset by suffix", () => {
    const deb = { name: "Writer_0.9.0_amd64.deb", browser_download_url: "https://x/deb" };
    const assets = [
      deb,
      { name: "Writer_0.9.0_amd64.AppImage", browser_download_url: "https://x/a" },
    ];
    expect(release.pickReleaseAsset(assets, ".deb")).toEqual(deb);
    expect(() => release.pickReleaseAsset(assets, ".rpm")).toThrow(/found 0/);
    expect(() =>
      release.pickReleaseAsset([...assets, { ...deb, name: "other.deb" }], ".deb"),
    ).toThrow(/found 2/);
    expect(() => release.pickReleaseAsset([{ name: "x.deb" }], ".deb")).toThrow(/no download URL/);
  });
});

describe("manifest", () => {
  test("writes latest.json and leaves only release assets beside it", () => {
    const dir = mkdtempSync(join(tmpdir(), "writer-manifest-"));
    try {
      const b = join(dir, "bundle");
      const layout: Record<string, string> = {
        "appimage/Writer_0.9.0_amd64.AppImage": "img",
        "appimage/Writer_0.9.0_amd64.AppImage.sig": "SIG-L",
        "deb/Writer_0.9.0_amd64.deb": "deb",
        "rpm/Writer-0.9.0-1.x86_64.rpm": "rpm",
        "pacman/writer-bin-0.9.0-1-x86_64.pkg.tar.zst": "zst",
        "dmg/Writer_0.9.0_aarch64.dmg": "dmg",
        "macos/Writer.app.tar.gz": "tar",
        "macos/Writer.app.tar.gz.sig": "SIG-M",
      };
      for (const [path, body] of Object.entries(layout)) {
        mkdirSync(join(b, path, ".."), { recursive: true });
        writeFileSync(join(b, path), body);
      }
      const out = join(dir, "assets");
      release.collect("linux-x86_64", b, out);
      release.collect("darwin-aarch64", b, out);
      expect(readdirSync(out).filter((n: string) => n.endsWith(".platform.json"))).toHaveLength(2);

      release.writeManifest(out, {
        tag: "v0.9.0",
        repo: "Belphemur/writer-computer",
        notes: "n",
        pubDate: "2026-11-24T00:00:00Z",
      });
      expect(readdirSync(out).sort()).toEqual([
        "Writer-0.9.0-1.x86_64.rpm",
        "Writer.app.tar.gz",
        "Writer.app.tar.gz.sig",
        "Writer_0.9.0_aarch64.dmg",
        "Writer_0.9.0_amd64.AppImage",
        "Writer_0.9.0_amd64.AppImage.sig",
        "Writer_0.9.0_amd64.deb",
        "latest.json",
        "writer-bin-0.9.0-1-x86_64.pkg.tar.zst",
      ]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("glibc floor", () => {
  const dump = (...v: string[]) =>
    v.map((x) => `0000 g DF .text 0000 (GLIBC_${x}) memcpy`).join("\n");

  test("names the highest version, comparing numbers and not text", () => {
    expect(release.maxGlibc(dump("2.2.5", "2.9", "2.34"))).toBe("2.34");
    expect(release.maxGlibc("no versions")).toBeNull();
  });

  test("passes at or under the floor, fails above it or without symbols", () => {
    expect(release.checkGlibc(dump("2.9", "2.34"), "2.34")).toBe("2.34");
    expect(() => release.checkGlibc(dump("2.35"), "2.34")).toThrow(
      /needs glibc 2\.35.*floor 2\.34/,
    );
    expect(() => release.checkGlibc("", "2.34")).toThrow(/no GLIBC_ symbol/);
  });
});

describe("the one source of release facts", () => {
  const read = (p: string) => readFileSync(join(ROOT, p), "utf8");

  test("the shared file names a platform's updater asset, and the CI trigger the release branch", () => {
    expect(release.REQUIRED_PLATFORMS).toEqual(["darwin-aarch64", "linux-x86_64"]);
    expect(release.PLATFORM_ASSETS["linux-x86_64"].updater).toEqual(["appimage", ".AppImage"]);
    expect(read(".github/workflows/ci.yml")).toContain(`branches: [${release.RELEASE.branch}]`);
    const devImage = parseYaml(read(".github/workflows/dev-image.yml")) as {
      on: { workflow_run: { branches: string[] } };
      jobs: { image: { if: string } };
    };
    expect(devImage.on.workflow_run.branches).toEqual([release.RELEASE.branch]);
    expect(devImage.jobs.image.if).toContain(`head_branch == '${release.RELEASE.branch}'`);
    expect(devImage.jobs.image.if).toContain(`refs/heads/${release.RELEASE.branch}`);
    expect(read(".github/workflows/release.yml")).not.toContain(release.RELEASE.branch);
    expect(read("scripts/distribute.sh")).not.toContain(release.RELEASE.branch);
    expect(read("scripts/distribute.sh")).not.toContain(release.RELEASE.repo);
  });

  test("the workflows collect with the tag and keep the AUR publishes serialized", () => {
    expect(read(".github/workflows/release.yml")).toMatch(/collect --platform .*--tag /);
    expect(read(".github/workflows/aur-publish.yml")).toContain("group: aur");
    expect(read(".github/workflows/aur-publish.yml")).toMatch(
      /github\.ref_name == 'writer-computer-agents'/,
    );
  });
});

describe("CI: which pull requests build the Linux bundles", () => {
  // The `linux-package` job of ci.yml builds the bundles on a pull request only when a changed
  // path matches its `pattern`; this pins what that pattern covers.
  const ci = readFileSync(join(ROOT, ".github/workflows/ci.yml"), "utf8");
  const raw = /pattern='([^']+)'/.exec(ci)?.[1];
  const pattern = new RegExp(raw ?? "(?!)");
  const builds = (path: string) => pattern.test(path);

  test("the pattern is in the workflow", () => {
    expect(raw).toBeDefined();
  });

  test.each([
    "Cargo.lock",
    "apps/desktop/src-tauri/Cargo.toml",
    "apps/desktop/src-tauri/Cargo.lock",
    "apps/desktop/src-tauri/tauri.conf.json",
    "apps/desktop/src-tauri/tauri.linux.conf.json",
    "apps/desktop/src-tauri/build.rs",
    "apps/desktop/src-tauri/icons/128x128.png",
    "apps/desktop/src-tauri/linux/post-install.sh",
    "apps/desktop/src-tauri/linux/deb-pre-remove.sh",
    "apps/desktop/shared/release.json",
    "apps/desktop/package.json",
    "pnpm-lock.yaml",
    "scripts/linux-build-deps.txt",
    "scripts/release.mjs",
    ".github/actions/setup-writer/action.yml",
    ".github/actions/build-server-image/action.yml",
    ".github/workflows/ci.yml",
    ".github/workflows/release.yml",
  ])("%s builds them", (path) => {
    expect(builds(path)).toBe(true);
  });

  test.each([
    "apps/desktop/src/App.tsx",
    "apps/desktop/src-tauri/src/lib.rs",
    "apps/desktop/features/tables/web/table-cells.ts",
    "docs/ci.md",
    "CHANGELOG.md",
    ".github/workflows/aur-publish.yml",
    ".github/workflows/dev-image.yml",
    "apps/website/package.json",
  ])("%s does not", (path) => {
    expect(builds(path)).toBe(false);
  });

  test("a moved file is seen at its old path", () => {
    expect(ci).toContain("git diff --no-renames --name-only");
  });
});

describe("server image container verification", () => {
  const read = (p: string) => readFileSync(join(ROOT, p), "utf8");

  const pinnedAction = (raw: string, repo: string): string | null =>
    new RegExp(`uses: ${repo}@[0-9a-f]{40} # v\\d`).exec(raw)?.[0] ?? null;

  test("the shared server image action runs the container verification script before pushing", () => {
    const action = read(".github/actions/build-server-image/action.yml");
    const verify = action.indexOf("packaging/docker/verify-container.sh");
    const push = action.indexOf("name: Push the server image tags");
    expect(verify).toBeGreaterThan(-1);
    expect(push).toBeGreaterThan(verify);
    const release = read(".github/workflows/release.yml");
    expect(release).toContain("uses: ./.github/actions/build-server-image");
    expect(release).not.toContain("docker push");
  });

  test("every docker exec names a non-root --user", () => {
    const files = [
      ".github/actions/build-server-image/action.yml",
      "packaging/docker/verify-container.sh",
      "packaging/docker/verify-vault-owner.sh",
    ];
    for (const file of files) {
      const lines: string[] = read(file).split("\n");
      const offenders = lines
        .filter((line: string) => !line.trimStart().startsWith("#"))
        .filter((line: string) => /docker exec\b/.test(line) && !/--user\b/.test(line));
      expect(offenders, file).toEqual([]);
    }
  });

  test("the ldd check captures its output so a failed docker run or ldd fails the step", () => {
    const action = read(".github/actions/build-server-image/action.yml");
    expect(action).toContain(
      'ldd_out=$(docker run --rm --entrypoint ldd "${image_ref}" /usr/local/bin/writer-desktop)',
    );
    expect(action).not.toMatch(/missing=\$\(docker run[^\n]*\|\| true/);
    expect(action).toMatch(
      /missing=\$\(printf '%s\\n' "\$ldd_out" \| grep 'not found' \|\| true\)/,
    );
  });

  test("uv is copied from its own image by exact version and digest, and brings the one Python", () => {
    const docker = read("packaging/docker/Dockerfile")
      .split("\n")
      .filter((line: string) => !line.trimStart().startsWith("#"))
      .join("\n");
    // the form Renovate's dockerfile manager reads: tag and digest
    expect(docker.match(/astral-sh\/uv\S*/g)).toHaveLength(1);
    expect(docker).toMatch(
      /^COPY --from=ghcr\.io\/astral-sh\/uv:\d+\.\d+\.\d+@sha256:[0-9a-f]{64} \/uv \/uvx \/usr\/local\/bin\/$/m,
    );
    // no distribution Python beside it, no Python version of its own to fall behind uv's
    expect(docker).not.toMatch(/^\s+python3\S* \\$/m);
    const install = /uv python install([^\\\n]*)/.exec(docker)?.[1] ?? "";
    expect(install).toContain("--default");
    expect(install).not.toMatch(/\d/);
    expect(docker.indexOf("UV_PYTHON_DOWNLOADS=never")).toBeGreaterThan(
      docker.indexOf("uv python install"),
    );
  });

  test("each file taken from a release has a checksum, one version, and Renovate's eye on it", () => {
    const docker = read("packaging/docker/Dockerfile");
    const fetched = docker.split("\n").filter((line: string) => /^ADD .*https?:/.test(line));
    expect(fetched.length).toBeGreaterThan(0);
    for (const line of fetched) expect(line).toMatch(/^ADD --checksum=sha256:[0-9a-f]{64} https:/);

    const pattern =
      /matchStrings: \[\s*("(?:[^"\\]|\\.)*")/.exec(read("renovate.json5"))?.[1] ?? '""';
    const watched = [...docker.matchAll(new RegExp(JSON.parse(pattern) as string, "g"))];
    expect(watched).toHaveLength(
      fetched.filter((line: string) => line.includes("/releases/download/")).length,
    );
    // a release file moved by Renovate leaves its licence and its source behind: that is seen here
    for (const project of new Set(watched.map((found) => found.groups?.depName ?? ""))) {
      expect(project).toMatch(/.\/./);
      const named = docker.matchAll(
        new RegExp(`${project}/(?:releases/download/|tree/)?(v[\\d.]+)`, "g"),
      );
      const versions = [...named].map((found) => found[1]);
      expect(versions.length, project).toBeGreaterThan(2);
      expect(new Set(versions).size, `${project}: ${versions.join(", ")}`).toBe(1);
    }
  });

  test("the sandbox's seccomp profile is Docker's own and one rule", () => {
    type Rule = { names: string[]; action: string; comment?: string; args?: unknown };
    const profile = JSON.parse(read("packaging/docker/seccomp.json")) as {
      defaultAction: string;
      syscalls: Rule[];
    };
    // everything Docker does not name stays refused
    expect(profile.defaultAction).toBe("SCMP_ACT_ERRNO");
    const ours = profile.syscalls.filter((rule) => rule.comment?.startsWith("Writer:"));
    expect(ours).toHaveLength(1);
    expect(profile.syscalls.at(-1)).toBe(ours[0]);
    const calls = /SANDBOX_CALLS = (\[[^\]]*\])/.exec(
      read("packaging/docker/make-seccomp.mjs"),
    )?.[1];
    expect(ours[0]?.names).toEqual(JSON.parse(calls ?? "[]"));
    expect(ours[0]?.action).toBe("SCMP_ACT_ALLOW");
    expect(ours[0]?.args).toBeUndefined();
    // and Docker's part is what Docker published: the sum is of what the generator made
    const sum = (made: unknown) => createHash("sha256").update(JSON.stringify(made)).digest("hex");
    const recorded = read("packaging/docker/seccomp.json.sha256").trim();
    expect(sum(profile)).toBe(recorded);
    profile.syscalls[0]?.names.pop();
    expect(sum(profile)).not.toBe(recorded);
  });

  test("no program of the server's user is started with the variables of docker run", () => {
    const rootfs = join(ROOT, "packaging/docker/rootfs");
    const code = (path: string) =>
      readFileSync(path, "utf8")
        .split("\n")
        .filter((line: string) => !/^\s*(#|$)/.test(line));
    const scripts = (readdirSync(rootfs, { recursive: true }) as string[])
      .map((path) => join(rootfs, path))
      .filter((path) => statSync(path).isFile())
      .filter((path) => readFileSync(path, "utf8").startsWith("#!/bin/sh"));
    expect(scripts.length).toBeGreaterThan(8);
    for (const path of scripts) {
      const lines = code(path);
      if (!lines.some((line: string) => /\$AS_|setpriv/.test(line))) continue;
      // the one file that forgets the passphrase comes before everything else
      expect(lines[0], path).toBe(". /usr/local/lib/writer-server/common.sh");
    }
    const common = code(join(rootfs, "usr/local/lib/writer-server/common.sh"));
    const forgets = common.indexOf("unset WRITER_PASS_PASSPHRASE");
    expect(forgets).toBeGreaterThan(-1);
    expect(forgets).toBeLessThan(common.findIndex((line: string) => /setpriv|\$\(/.test(line)));
    // the two that Docker or s6 start with a full environment clear it before they become the user
    for (const name of [
      "usr/local/lib/writer-server/health",
      "etc/s6-overlay/s6-rc.d/writer/run",
    ]) {
      const text = code(join(rootfs, name)).join("\n");
      expect(text, name).toMatch(/^exec env -i [\s\S]*\$AS_USER/m);
      expect(text.slice(0, text.indexOf("exec env -i")), name).not.toContain("$AS_USER");
    }
  });

  test("a pull request cannot merge an image change whose programs do not run", () => {
    const ci = parseYaml(read(".github/workflows/ci.yml")) as {
      jobs: Record<string, { needs?: string[]; steps: { run?: string }[] }>;
    };
    expect(ci.jobs.gate?.needs).toContain("server-image");
    const runs = (ci.jobs["server-image"]?.steps ?? []).map((step) => step.run ?? "").join("\n");
    expect(runs).toContain("docker build --target runtime");
    expect(runs).toContain("verify-container.sh --programs");
    expect(runs).toMatch(/git diff [^\n]*-- packaging\/docker /);
    expect(read("packaging/docker/Dockerfile")).toMatch(/^FROM \S+ AS runtime$/m);
  });

  test("release.yml parses as YAML with the version-pinned image job and its handoff", () => {
    const workflow = parseYaml(read(".github/workflows/release.yml")) as {
      on: { push: { tags: string[] } };
      jobs: Record<
        string,
        {
          needs: string[];
          permissions: Record<string, string>;
          steps: {
            id?: string;
            name?: string;
            run?: string;
            uses?: string;
            with?: Record<string, string>;
          }[];
        }
      >;
    };
    expect(workflow.on.push.tags).toEqual(["v*"]);
    const image = workflow.jobs.image;
    expect(image.needs).toEqual(["prepare", "build"]);
    // no draft without the image a desktop of that version pulls
    expect(workflow.jobs.draft.needs).toContain("image");
    expect(image.permissions).toEqual({ contents: "read", packages: "write" });
    const tag = image.steps.find((step) => step.id === "tag");
    expect(tag?.run).toContain("version=${GITHUB_REF_NAME#v}");
    const buildImage = image.steps.find(
      (step) => step.uses === "./.github/actions/build-server-image",
    );
    expect(parsedTags(buildImage?.with?.tags ?? "")).toEqual(["${{ steps.tag.outputs.version }}"]);
    expect(latestTagLine.test(buildImage?.with?.tags ?? "")).toBe(false);
    expect(carriesLatestTag(image)).toBe(false);
    expect(JSON.stringify(image)).not.toContain("docker push");
  });

  test("the shared server image action builds every tag, verifies, then pushes", () => {
    const raw = read(".github/actions/build-server-image/action.yml");
    const action = parseYaml(raw) as {
      inputs: Record<string, { required?: boolean }>;
      runs: {
        steps: {
          id?: string;
          name?: string;
          uses?: string;
          run?: string;
          with?: Record<string, string | boolean>;
        }[];
      };
    };
    expect(action.inputs.tags.required).toBe(true);
    const steps = action.runs.steps;
    const download = steps.find((step) =>
      Boolean(step.uses?.startsWith("actions/download-artifact")),
    );
    expect(download?.with?.name).toBe("linux-binary");
    expect(download?.with?.path).toBe("packaging/docker");

    const stepIndex = (predicate: (step: (typeof steps)[number]) => boolean) =>
      steps.findIndex(predicate);
    const setupIndex = stepIndex((step) =>
      Boolean(step.uses?.startsWith("docker/setup-buildx-action@")),
    );
    const loginIndex = stepIndex((step) => Boolean(step.uses?.startsWith("docker/login-action@")));
    const tagsIndex = stepIndex((step) => step.id === "tags");
    const metaIndex = stepIndex((step) => step.id === "meta");
    const buildIndex = stepIndex((step) => step.name === "Build the server image");
    const healthIndex = stepIndex(
      (step) => step.name === "Verify the image's runtime libraries and writer serve health",
    );
    const verifyIndex = stepIndex(
      (step) => step.name === "Verify the server's user, its secrets and the vault contract",
    );
    const pushIndex = stepIndex((step) => step.name === "Push the server image tags");

    expect(setupIndex).toBeGreaterThan(-1);
    expect(loginIndex).toBeGreaterThan(setupIndex);
    expect(tagsIndex).toBeGreaterThan(loginIndex);
    expect(metaIndex).toBeGreaterThan(tagsIndex);
    expect(buildIndex).toBeGreaterThan(metaIndex);
    expect(healthIndex).toBeGreaterThan(buildIndex);
    expect(verifyIndex).toBeGreaterThan(healthIndex);
    expect(pushIndex).toBeGreaterThan(verifyIndex);

    const login = steps[loginIndex];
    expect(login.uses).toMatch(/^docker\/login-action@[0-9a-f]{40}$/);
    expect(login.with).toMatchObject({
      registry: "ghcr.io",
      username: "${{ github.actor }}",
      password: "${{ github.token }}",
    });
    expect(raw).not.toContain("docker login");

    const build = steps[buildIndex];
    expect(build.uses).toMatch(/^docker\/build-push-action@[0-9a-f]{40}$/);
    expect(build.with).toMatchObject({
      context: "packaging/docker",
      file: "packaging/docker/Dockerfile",
      platforms: "linux/amd64",
      load: true,
      push: false,
      tags: "${{ steps.meta.outputs.tags }}",
      labels: "${{ steps.revision.outputs.labels }}",
    });
    expect(build.with?.["cache-from"]).toBe("type=gha,scope=${{ inputs.image }}-linux-amd64");
    expect(build.with?.["cache-to"]).toBe(
      "type=gha,mode=max,scope=${{ inputs.image }}-linux-amd64,ignore-error=true",
    );

    const push = steps[pushIndex];
    // The push publishes the daemon image the gates verified (a second buildx build could
    // rebuild the unpinned apt layer), so it is a plain `docker push` loop that also writes
    // the step summary; no separate summarize step.
    expect(push.run).toContain('docker push "$ref"');
    expect(push.run).toContain("$GITHUB_STEP_SUMMARY");
    expect(raw).not.toContain("docker buildx");
    // no `docker push` outside the push step
    const rawWithoutPushStep = raw.slice(raw.indexOf("name: Push the server image tags"));
    expect(rawWithoutPushStep.split("docker push")).toHaveLength(2);
    expect(carriesLatestTag(action)).toBe(false);
  });

  test("the metadata action carries the source label and raw tag conversion", () => {
    const raw = read(".github/actions/build-server-image/action.yml");
    const action = parseYaml(raw) as {
      runs: {
        steps: {
          id?: string;
          uses?: string;
          run?: string;
          with?: Record<string, string | boolean>;
        }[];
      };
    };
    const steps = action.runs.steps;
    const tagsStep = steps.find((step) => step.id === "tags");
    const meta = steps.find((step) => step.id === "meta");
    expect(tagsStep?.run).toContain("type=raw,value=${tag}");
    expect(meta?.uses).toMatch(/^docker\/metadata-action@[0-9a-f]{40}$/);
    expect(meta?.with).toMatchObject({
      images: "${{ inputs.image }}",
      tags: "${{ steps.tags.outputs.tags }}",
    });
    // no `context: git`: a workflow_run checkout is detached and metadata-action cannot
    // infer a ref from it; the revision label is set explicitly to the checked-out sha
    expect(meta?.with?.context).toBeUndefined();
    expect(raw).not.toContain("context: git");
    const revision = steps.find((step) => step.id === "revision");
    expect(revision?.run).toContain("git rev-parse HEAD");
    expect(revision?.run).toContain("org.opencontainers.image.revision=");
    expect(revision?.run).toContain("$LABELS");
    expect(String(meta?.with?.labels)).toContain(
      "org.opencontainers.image.source=https://github.com/Belphemur/writer-computer",
    );
    for (const repo of [
      "docker/setup-buildx-action",
      "docker/login-action",
      "docker/metadata-action",
      "docker/build-push-action",
    ]) {
      expect(pinnedAction(raw, repo), repo).not.toBeNull();
    }
    expect(raw).not.toMatch(/cache-(from|to):[^\n]*latest/);
  });

  test("the tag conversion emits one raw metadata spec per non-empty line", () => {
    const action = parseYaml(read(".github/actions/build-server-image/action.yml")) as {
      runs: { steps: { id?: string; run?: string }[] };
    };
    const step = action.runs.steps.find((s) => s.id === "tags");
    const dir = mkdtempSync(join(tmpdir(), "writer-image-tags-"));
    const output = join(dir, "github_output");
    writeFileSync(output, "");
    try {
      execFileSync("bash", ["-e", "-o", "pipefail", "-c", step?.run ?? "exit 1"], {
        env: { ...process.env, TAGS: "dev\ndev-abc1234\n\n", GITHUB_OUTPUT: output },
      });
      const lines = readFileSync(output, "utf8").trimEnd().split("\n");
      expect(lines[0]).toBe("tags<<META_TAGS_EOF");
      expect(lines.slice(1, -1)).toEqual(["type=raw,value=dev", "type=raw,value=dev-abc1234"]);
      expect(lines.at(-1)).toBe("META_TAGS_EOF");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("the latest tag guard rejects bare and image latest tags", () => {
    expect(carriesLatestTag("dev\nlatest")).toBe(true);
    expect(carriesLatestTag("ghcr.io/belphemur/writer-server:latest")).toBe(true);
    expect(carriesLatestTag(["dev", "latest"])).toBe(true);
    expect(carriesLatestTag("dev\nlatest-dev")).toBe(false);
  });

  test("a latest in the tags input is rejected on the shared action and both image workflows", () => {
    const withLatestTags = (value: unknown): unknown => {
      if (Array.isArray(value)) return value.map(withLatestTags);
      if (value && typeof value === "object") {
        return Object.fromEntries(
          Object.entries(value as Record<string, unknown>).map(([key, v]) => [
            key,
            key === "tags" && typeof v === "string" ? `${v}\nlatest` : withLatestTags(v),
          ]),
        );
      }
      return value;
    };
    for (const file of [
      ".github/actions/build-server-image/action.yml",
      ".github/workflows/dev-image.yml",
      ".github/workflows/release.yml",
    ]) {
      const doc = parseYaml(read(file));
      expect(carriesLatestTag(withLatestTags(doc)), file).toBe(true);
    }
  });

  test("dev-image.yml runs only after a green default-branch CI push and pushes the dev tags", () => {
    const workflow = parseYaml(read(".github/workflows/dev-image.yml")) as {
      on: {
        workflow_run: { workflows: string[]; types: string[]; branches: string[] };
      };
      jobs: Record<
        string,
        {
          if: string;
          permissions: Record<string, string>;
          steps: {
            id?: string;
            name?: string;
            uses?: string;
            run?: string;
            env?: Record<string, string>;
            with?: Record<string, string>;
          }[];
        }
      >;
    };
    expect(workflow.on.workflow_run.workflows).toEqual(["CI"]);
    expect(workflow.on.workflow_run.types).toEqual(["completed"]);
    expect(workflow.on.workflow_run.branches).toEqual([release.RELEASE.branch]);
    expect(workflow.on).toHaveProperty("workflow_dispatch");
    const job = workflow.jobs.image;
    expect(devImageGuardProblem(job.if, release.RELEASE.branch)).toBeNull();
    expect(job.permissions).toEqual({ contents: "read", packages: "write" });
    const checkout = job.steps.find((step) => step.uses?.startsWith("actions/checkout"));
    expect(checkout?.with?.ref).toContain("github.event.workflow_run.head_sha");
    const build = job.steps.find((step) => step.name === "Build the Linux binary");
    expect(build?.run).toContain("tauri build --no-bundle");
    expect(build?.env?.WRITER_BUILD_VERSION).toBeUndefined();
    const sha = job.steps.find((step) => step.id === "sha");
    expect(sha?.run).toContain("git rev-parse --short=7 HEAD");
    const action = job.steps.find((step) => step.uses === "./.github/actions/build-server-image");
    const tags = action?.with?.tags ?? "";
    expect(parsedTags(tags)).toEqual(["dev", "dev-${{ steps.sha.outputs.short }}"]);
    expect(latestTagLine.test(tags)).toBe(false);
    expect(carriesLatestTag(job)).toBe(false);
  });

  test("the dev-image guard pins reject a weakened or negated term", () => {
    const branch = release.RELEASE.branch;
    const good = `(github.repository == 'Belphemur/writer-computer'
      && github.event_name == 'workflow_run'
      && github.event.workflow_run.event == 'push'
      && github.event.workflow_run.head_repository.full_name == github.repository
      && github.event.workflow_run.conclusion == 'success'
      && github.event.workflow_run.head_branch == '${branch}')
      || (github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/${branch}')`;
    expect(devImageGuardProblem(good, branch)).toBeNull();
    // a weakened && -> || in the workflow_run arm fails even when every term is still present
    const weakened = good.replace(
      "&& github.event.workflow_run.event == 'push'",
      "|| github.event.workflow_run.event == 'push'",
    );
    expect(devImageGuardProblem(weakened, branch)).not.toBeNull();
    const negated = good.replace(
      "github.event.workflow_run.conclusion == 'success'",
      "!(github.event.workflow_run.conclusion == 'success')",
    );
    expect(devImageGuardProblem(negated, branch)).not.toBeNull();
    const missing = good.replace(
      " && github.event.workflow_run.head_repository.full_name == github.repository",
      "",
    );
    expect(devImageGuardProblem(missing, branch)).not.toBeNull();
  });

  test("only the release build sets the build version ref; dev builds leave it unset", () => {
    expect(read(".github/workflows/ci.yml")).not.toContain("WRITER_BUILD_VERSION");
    const dev = parseYaml(read(".github/workflows/dev-image.yml")) as {
      jobs: { image: { steps: { env?: Record<string, string> }[] } };
    };
    for (const step of dev.jobs.image.steps) {
      expect(step.env?.WRITER_BUILD_VERSION).toBeUndefined();
    }
    const release = parseYaml(read(".github/workflows/release.yml")) as {
      jobs: { build: { steps: { env?: Record<string, string> }[] } };
    };
    const builds = release.jobs.build.steps.filter((step) => step.env?.WRITER_BUILD_VERSION);
    expect(builds).toHaveLength(1);
    expect(builds[0].env?.WRITER_BUILD_VERSION).toContain("github.ref_name");
    for (const script of ["scripts/rebuild.sh", "scripts/distribute.sh"]) {
      expect(read(script)).toContain("unset WRITER_BUILD_VERSION");
    }
  });

  test("image-publish.yml only moves latest for a published stable release or a guarded dispatch", () => {
    const workflow = parseYaml(read(".github/workflows/image-publish.yml")) as {
      on: { release: { types: string[] }; workflow_dispatch: { inputs: Record<string, unknown> } };
      jobs: Record<
        string,
        {
          if: string;
          steps: {
            name?: string;
            if?: string;
            run?: string;
            uses?: string;
            with?: Record<string, string>;
          }[];
        }
      >;
    };
    expect(workflow.on.release.types).toEqual(["published"]);
    expect(workflow.on.workflow_dispatch.inputs.tag).toBeTruthy();
    const job = workflow.jobs.publish;
    expect(job.if).toContain("github.repository == 'Belphemur/writer-computer'");
    expect(job.if).toContain("!github.event.release.prerelease");
    expect(job.if).toContain("github.event_name == 'release'");
    const guard = job.steps.find(
      (step) => step.name === "Manual dispatch must name a stable published release",
    );
    expect(guard?.if).toContain("github.event_name == 'workflow_dispatch'");
    expect(guard?.run).toContain("^v[0-9]+\\.[0-9]+\\.[0-9]+$");
    expect(guard?.run).toContain("gh api");
    expect(guard?.run).toContain("releases/tags/$TAG");
    expect(guard?.run).toContain(".prerelease");
    expect(guard?.run).toContain("prerelease");
    const login = job.steps.find((step) => Boolean(step.uses?.startsWith("docker/login-action@")));
    expect(login?.uses).toMatch(/^docker\/login-action@[0-9a-f]{40}$/);
    expect(login?.with).toMatchObject({
      registry: "ghcr.io",
      username: "${{ github.actor }}",
      password: "${{ github.token }}",
    });
    expect(read(".github/workflows/image-publish.yml")).not.toContain("docker login");
    expect(
      pinnedAction(read(".github/workflows/image-publish.yml"), "docker/login-action"),
    ).not.toBeNull();
    const push = job.steps.find((step) => step.name === "Push latest for the published version");
    expect(push?.run).toContain("docker pull");
    expect(push?.run).toContain("docker tag");
    expect(push?.run).toContain("docker push");
    expect(push?.run).toContain(":latest");
  });

  test("latest never moves back when a patch of an older line is published", () => {
    const workflow = parseYaml(read(".github/workflows/image-publish.yml")) as {
      jobs: { publish: { steps: { name?: string; run?: string }[] } };
    };
    const step = workflow.jobs.publish.steps.find(
      (s) => s.name === "Push latest for the published version",
    );
    const bin = mkdtempSync(join(tmpdir(), "writer-image-publish-"));
    const fake = (name: string, body: string) =>
      writeFileSync(join(bin, name), `#!/bin/sh\n${body}\n`, { mode: 0o755 });
    // the published stable releases as the API lists them, newest first; `-rc` is a stray tag
    fake("gh", "printf 'v0.16.3\\nv0.17.0\\nv0.9.0\\nv0.17.0-rc.1\\n'");
    fake("docker", 'echo "docker $*"');
    const publish = (tag: string) =>
      execFileSync("bash", ["-e", "-o", "pipefail", "-c", step?.run ?? "exit 1"], {
        encoding: "utf8",
        env: {
          ...process.env,
          PATH: `${bin}:${process.env.PATH}`,
          TAG: tag,
          GITHUB_REPOSITORY: "o/r",
          GITHUB_STEP_SUMMARY: "/dev/null",
        },
      });
    try {
      const patch = publish("v0.16.3");
      expect(patch).toContain("docker push ghcr.io/belphemur/writer-server:0.16.3");
      expect(patch).toContain("stays on 0.17.0");
      expect(patch).not.toContain("docker push ghcr.io/belphemur/writer-server:latest");
      expect(publish("v0.17.0")).toContain("docker push ghcr.io/belphemur/writer-server:latest");
    } finally {
      rmSync(bin, { recursive: true, force: true });
    }
  }, 30_000);

  // It starts some hundreds of short programs: seconds on Linux, minutes on a Mac (about 250 ms a
  // start, 252 s measured with other builds running).
  test("the container script self-check passes (and fails on broken fixtures)", () => {
    const script = join(ROOT, "packaging/docker/verify-container.sh");
    expect(execFileSync("sh", [script, "--self-check"], { encoding: "utf8" })).toContain(
      "verify-container self-check",
    );
  }, 600_000);
});
