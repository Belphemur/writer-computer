#!/usr/bin/env node
// Builds packaging/docker/seccomp.json: Docker's published default profile (Apache-2.0), and one rule
// more, the seven calls bubblewrap makes to put a script or an agent in a sandbox of its own. With it
// and `--security-opt systempaths=unconfined` bubblewrap runs in the server's container.
//
//   node packaging/docker/make-seccomp.mjs
//
// The profile is taken by version and SHA-256. A newer one is a new pair here, and a run. The SHA-256
// of what this makes is in seccomp.json.sha256 (of the JSON without spaces, so a formatter changes
// nothing), and a test compares the two: an edit by hand of any system call is seen.
import { createHash } from "node:crypto";
import { writeFile } from "node:fs/promises";

const VERSION = "seccomp/v0.3.0";
const SHA256 = "6416b47770785a41ac59073cdc77d9fe98517df2799dc83ef207e622de3053f6";
const SANDBOX_CALLS = ["clone", "clone3", "unshare", "setns", "mount", "umount2", "pivot_root"];

const res = await fetch(
  `https://raw.githubusercontent.com/moby/profiles/${VERSION}/seccomp/default.json`,
);
if (!res.ok) throw new Error(`could not fetch Docker's profile: HTTP ${res.status}`);
const text = await res.text();
const sum = createHash("sha256").update(text).digest("hex");
if (sum !== SHA256) throw new Error(`Docker's profile is ${sum}, expected ${SHA256}`);

const profile = JSON.parse(text);
profile.syscalls.push({
  names: SANDBOX_CALLS,
  action: "SCMP_ACT_ALLOW",
  comment: "Writer: bubblewrap, for a sandbox of its own around each script and agent",
});
await writeFile(new URL("seccomp.json", import.meta.url), JSON.stringify(profile, null, 2) + "\n");
const made = createHash("sha256").update(JSON.stringify(profile)).digest("hex");
await writeFile(new URL("seccomp.json.sha256", import.meta.url), `${made}\n`);
