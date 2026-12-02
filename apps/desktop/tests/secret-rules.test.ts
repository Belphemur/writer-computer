// The rules for a secret's name and value are one shared file read by Rust and TypeScript; these
// are the same cases `secret_consumers.rs` and `pysandbox/secrets.rs` run.
import { describe, expect, it } from "vite-plus/test";
import rules from "@shared/secret-rules.json";
import {
  agentSecretProblem,
  isEnvSecretName,
  isReservedSecretName,
  isValidSecretId,
  isValidSettingsSecretName,
} from "@/lib/secrets-client";

describe("the shared secret rules", () => {
  it("name cases hold", () => {
    for (const c of rules.cases.envNames) expect(isEnvSecretName(c.name), c.name).toBe(c.ok);
  });

  it("agent cases hold, and a problem never quotes the value", () => {
    for (const c of rules.cases.agent) {
      const problem = agentSecretProblem(c.name, c.value);
      expect(problem === null, `${c.name}`).toBe(c.ok);
      if (problem) expect(problem).not.toContain(c.value);
    }
  });

  it("Settings accepts Obsidian ids and env names, one length rule each", () => {
    expect(isValidSettingsSecretName("my-key")).toBe(true);
    expect(isValidSettingsSecretName("JIRA_TOKEN")).toBe(true);
    expect(isValidSettingsSecretName("Mixed_case")).toBe(false);
    expect(isValidSecretId("a".repeat(rules.idMaxLength))).toBe(true);
    expect(isValidSecretId("a".repeat(rules.idMaxLength + 1))).toBe(false);
    expect(isEnvSecretName("A".repeat(rules.envNameMaxLength + 1))).toBe(false);
  });

  it("the variables the sandbox sets are reserved", () => {
    for (const n of ["HOME", "PATH", "LC_ALL", "UV_X", "PYTHONPATH"])
      expect(isReservedSecretName(n), n).toBe(true);
    expect(isReservedSecretName("JIRA_TOKEN")).toBe(false);
  });
});
